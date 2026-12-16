mod audio;
#[allow(unsafe_code)]
mod native;

use ffmpeg_next as ff;
use lecturejet_core::{Analysis, AnalysisError, Detector};
use rustix::fs::{Mode, OFlags, open};
use std::{
    fs::File,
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
    pub decoder: String,
    pub probe: Duration,
    pub decode: Duration,
    pub detector: Duration,
}

pub fn analyze(path: &Path, cancel: Arc<AtomicBool>) -> Result<Report, Error> {
    let start = Instant::now();
    ff::init()?;
    let fd = open(
        path,
        OFlags::RDONLY | OFlags::NONBLOCK | OFlags::CLOEXEC | OFlags::NOCTTY,
        Mode::empty(),
    )
    .map_err(std::io::Error::from)?;
    let file = File::from(fd);
    if !file.metadata()?.is_file() {
        return Err(Error::Invalid("expected a regular file"));
    }
    let io = ff::format::context::StreamIo::from_read_seek(file)?;
    let mut options = ff::Dictionary::new();
    options.set(
        "format_whitelist",
        "mov,mp4,m4a,3gp,3g2,mj2,matroska,webm,mpegts,wav",
    );
    options.set("protocol_whitelist", "");
    let interrupted = cancel.clone();
    let mut input =
        ff::format::input_from_stream_with_interrupt(io, None, Some(options), move || {
            interrupted.load(Ordering::Relaxed)
        })
        .map_err(|e| {
            if cancel.load(Ordering::Relaxed) {
                Error::Cancelled
            } else {
                e.into()
            }
        })?;
    let track = input
        .streams()
        .best(ff::media::Type::Audio)
        .ok_or(Error::Invalid("no audio stream"))?;
    let stream = track.index();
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
    let mut detector = Detector::default();
    let mut cost = Duration::ZERO;
    let result = audio::decode(
        &mut input,
        stream,
        time_base,
        &mut audio,
        &cancel,
        |samples| {
            let t = Instant::now();
            detector.consume(samples)?;
            cost += t.elapsed();
            Ok(())
        },
    );
    if cancel.load(Ordering::Relaxed) {
        return Err(Error::Cancelled);
    }
    result?;
    let decode = start.elapsed() - probe - cost;
    let analysis = detector.finish()?;
    Ok(Report {
        analysis,
        stream,
        decoder,
        probe,
        decode,
        detector: cost,
    })
}
