mod audio;
mod denoise;
mod encode;
mod hw;
mod input;
mod profile;
pub use hw::devices;
pub use profile::{Codec, Container, Hardware, HevcTag, Profile, ResolvedProfile};
mod mux;
#[allow(unsafe_code)]
mod native;
mod probe;
pub use native::ffmpeg_version;
pub use probe::{Info, inspect};

pub fn available_encoders() -> Vec<&'static str> {
    [
        "h264_vaapi",
        "hevc_vaapi",
        "libx264",
        "libvpx",
        "libvpx-vp9",
        "aac",
        "libopus",
    ]
    .into_iter()
    .filter(|name| ff::encoder::find_by_name(name).is_some())
    .collect()
}
mod render;
mod video;
pub use render::{Receipt, RenderProgress, render};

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

#[derive(Clone, Copy, Default)]
pub struct AnalyzeOptions {
    pub stream: Option<usize>,
    pub rnnoise: bool,
    pub policy: lecturejet_core::SilencePolicy,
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
    analyze_options(
        path,
        AnalyzeOptions {
            stream: audio_index,
            rnnoise,
            ..Default::default()
        },
        cancel,
        observe,
        |_, _, _, _| {},
    )
}

pub fn analyze_options(
    path: &Path,
    options: AnalyzeOptions,
    cancel: Arc<AtomicBool>,
    observe: impl FnMut(&[f32]) -> std::io::Result<()>,
    progress: impl FnMut(bool, u64, Option<u64>, usize),
) -> Result<Report, Error> {
    let start = Instant::now();
    if cancel.load(Ordering::Relaxed) {
        return Err(Error::Cancelled);
    }
    let source = Input::open(path)?;
    Ok(scan(&source, None, options, &cancel, start, observe, progress)?.0)
}

fn scan(
    source: &Input,
    preserve: Option<Container>,
    options: AnalyzeOptions,
    cancel: &Arc<AtomicBool>,
    start: Instant,
    mut observe: impl FnMut(&[f32]) -> std::io::Result<()>,
    mut progress: impl FnMut(bool, u64, Option<u64>, usize),
) -> Result<(Report, Selection), Error> {
    let AnalyzeOptions {
        stream: audio_index,
        rnnoise,
        policy,
    } = options;
    let mut input = source.demux(cancel.clone())?;
    if let Some(container) = preserve {
        source.check_container(&input, container)?;
    }
    let selection = Selection::probe(&input, audio_index)?;
    // An advisory progress hint only. Decoding and the edit plan use observed samples.
    let estimate = input.stream(selection.audio_index()).and_then(|audio| {
        let ff::Rational(num, den) = audio.time_base();
        let ticks = lecturejet_core::TimeBase::new(num as u32, den as u32)?;
        let clock = lecturejet_core::TimeBase::new(1, lecturejet_core::RATE)?;
        let samples = u64::try_from(ticks.rescale_floor(audio.duration(), clock)?).ok()?;
        (1..=lecturejet_core::MAX_SOURCE_SAMPLES)
            .contains(&samples)
            .then_some(samples)
    });
    let mut detector = Detector::new(policy);
    let mut next_update = 0;
    let mut cost = Duration::ZERO;
    let (origin_pts, time_base, decoder, probe) = stream_pcm(
        Some(source),
        &mut input,
        &selection,
        rnnoise,
        cancel,
        start,
        |chunk| {
            let t = Instant::now();
            match chunk {
                audio::Chunk::Samples(samples) => {
                    detector.consume(samples)?;
                    observe(samples)?;
                }
                audio::Chunk::Boundary(next) => detector.discontinuity(next)?,
            }
            cost += t.elapsed();
            let (samples, cuts) = detector.progress();
            if samples >= next_update {
                progress(false, samples, estimate, cuts);
                next_update = samples + 4800;
            }
            Ok(())
        },
    )?;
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
    source: Option<&Input>,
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
    let edit = match source {
        Some(source) => source.audio_edit(input, &track, cancel)?,
        None => None,
    };
    let time_base = track.time_base();
    let params = track.parameters();
    let codec = probe::audio_codec(params.id())?;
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
    let result = audio::decode(
        input,
        stream,
        time_base,
        &mut audio,
        edit,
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
