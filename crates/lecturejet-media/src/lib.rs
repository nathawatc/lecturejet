mod audio;
mod denoise;
mod encode;
mod input;
mod mux;
#[allow(unsafe_code)]
mod native;
mod probe;
mod render;
mod video;
pub use render::{Profile, Receipt, render};

use ffmpeg_next as ff;
use input::Input;
use lecturejet_core::{Analysis, AnalysisError, Detector};
use probe::Selection;
use std::{
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};
use thiserror::Error;

#[derive(Debug, Error)]
pub enum Error {
    #[error("input: {0}")]
    Io(#[from] std::io::Error),
    #[error("FFmpeg: {0}")]
    Native(#[from] ff::Error),
    #[error("{0}")]
    Invalid(&'static str),
    #[error(transparent)]
    Analysis(#[from] AnalysisError),
    #[error("cancelled")]
    Cancelled,
}

pub struct Report {
    pub analysis: Analysis,
    pub stream: usize,
    pub video: Option<usize>,
    pub decoder: String,
    pub rnnoise: bool,
    pub origin_pts: i64,
    pub time_base: (i32, i32),
    pub probe: Duration,
    pub decode: Duration,
    pub detector: Duration,
}

pub fn analyze(
    path: &Path,
    audio_index: Option<usize>,
    cancel: Arc<AtomicBool>,
) -> Result<Report, Error> {
    analyze_with_pcm(path, audio_index, false, cancel, |_| Ok(()))
}

/// Observe the normalized source before cuts. Gap positions belong to the
/// returned plan, not fabricated PCM. The slice is valid only in the callback.
pub fn analyze_with_pcm(
    path: &Path,
    audio_index: Option<usize>,
    rnnoise: bool,
    cancel: Arc<AtomicBool>,
    observe: impl FnMut(&[f32]) -> std::io::Result<()>,
) -> Result<Report, Error> {
    let start = Instant::now();
    if cancel.load(Ordering::Relaxed) {
        return Err(Error::Cancelled);
    }
    let source = Input::open(path)?;
    Ok(scan(&source, audio_index, rnnoise, &cancel, start, observe)?.0)
}

fn scan(
    source: &Input,
    audio_index: Option<usize>,
    rnnoise: bool,
    cancel: &Arc<AtomicBool>,
    start: Instant,
    mut observe: impl FnMut(&[f32]) -> std::io::Result<()>,
) -> Result<(Report, Selection), Error> {
    let mut input = source.demux(cancel.clone())?;
    let selection = Selection::probe(&input, audio_index)?;
    let mut detector = Detector::default();
    let mut cost = Duration::ZERO;
    let (origin_pts, time_base, decoder, probe) =
        stream_pcm(&mut input, &selection, rnnoise, cancel, start, |chunk| {
            let t = Instant::now();
            match chunk {
                audio::Chunk::Samples(samples) => {
                    detector.consume(samples)?;
                    observe(samples)?;
                }
                audio::Chunk::Boundary(next) => detector.discontinuity(next)?,
            }
            cost += t.elapsed();
            Ok(())
        })?;
    let decode = start.elapsed() - probe - cost;
    let analysis = detector.finish()?;
    source.verify()?;
    Ok((
        Report {
            analysis,
            stream: selection.audio_index(),
            video: selection.video_index(),
            decoder,
            rnnoise,
            origin_pts,
            time_base: (time_base.0, time_base.1),
            probe,
            decode,
            detector: cost,
        },
        selection,
    ))
}

fn stream_pcm(
    input: &mut ff::format::context::Input,
    selection: &Selection,
    rnnoise: bool,
    cancel: &AtomicBool,
    start: Instant,
    mut consume: impl FnMut(audio::Chunk<'_>) -> Result<(), Error>,
) -> Result<(i64, ff::Rational, String, Duration), Error> {
    let stream = selection.audio_index();
    let track = input
        .stream(stream)
        .ok_or(Error::Invalid("missing audio track"))?;
    let time_base = track.time_base();
    let params = track.parameters();
    let codec = match params.id() {
        ff::codec::Id::AAC => ff::decoder::find_by_name("aac"),
        id => ff::decoder::find(id),
    }
    .ok_or(ff::Error::DecoderNotFound)?;
    let decoder = codec.name().to_owned();
    let mut context = native::context(codec)?;
    context.set_parameters(params)?;
    context.set_threading(ff::threading::Config::count(1));
    let mut pending = context.decoder();
    pending.set_packet_time_base(time_base);
    let mut audio = pending.open_as(codec)?.audio()?;
    let probe = start.elapsed();
    let mut filter = rnnoise.then(denoise::Denoiser::new);
    let mut emit = |chunk: audio::Chunk<'_>| -> Result<(), Error> {
        if cancel.load(Ordering::Relaxed) {
            return Err(Error::Cancelled);
        }
        consume(chunk)
    };
    let result =
        audio::decode(
            input,
            stream,
            time_base,
            &mut audio,
            cancel,
            |chunk| match &mut filter {
                Some(filter) => filter.push(chunk, &mut emit),
                None => emit(chunk),
            },
        );
    if cancel.load(Ordering::Relaxed) {
        return Err(Error::Cancelled);
    }
    let origin_pts = result?;
    if let Some(mut filter) = filter {
        filter.drain(&mut emit)?;
    }
    Ok((origin_pts, time_base, decoder, probe))
}
