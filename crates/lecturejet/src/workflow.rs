use crate::publication::{self, Mode, Outcome, Stage};
use lecturejet_media::Profile;
use std::{
    path::PathBuf,
    process::ExitCode,
    sync::{Arc, atomic::AtomicBool},
};

#[derive(clap::Args)]
pub struct Render {
    input: PathBuf,
    #[arg(conflicts_with = "in_place")]
    output: Option<PathBuf>,
    #[arg(long, conflicts_with = "in_place")]
    force: bool,
    #[arg(long)]
    in_place: bool,
    #[arg(long)]
    audio_stream: Option<usize>,
    #[arg(long)]
    rnnoise: bool,
    #[arg(long)]
    video_codec: Option<Codec>,
}

#[derive(clap::ValueEnum, Clone, Copy)]
enum Codec {
    H264,
    Vp8,
    Vp9,
}

#[derive(thiserror::Error, Debug)]
enum Failure {
    #[error(transparent)]
    Publication(#[from] publication::Error),
    #[error(transparent)]
    Media(#[from] lecturejet_media::Error),
    #[error("incompatible output suffix or video codec")]
    Usage,
}

fn run(args: Render, cancel: Arc<AtomicBool>) -> Result<Outcome, Failure> {
    let mode = if args.in_place {
        Mode::InPlace
    } else if args.force {
        Mode::Force
    } else {
        Mode::NoReplace
    };
    let output = if args.in_place {
        args.input.clone()
    } else if let Some(path) = args.output {
        path
    } else {
        let mut name = args.input.file_stem().ok_or(Failure::Usage)?.to_os_string();
        name.push(
            if matches!(args.video_codec, Some(Codec::Vp8 | Codec::Vp9)) {
                ".out.webm"
            } else {
                ".out.mp4"
            },
        );
        args.input.with_file_name(name)
    };
    let extension = output
        .extension()
        .and_then(|s| s.to_str())
        .ok_or(Failure::Usage)?
        .to_ascii_lowercase();
    let profile = match (extension.as_str(), args.video_codec) {
        ("mp4", None | Some(Codec::H264)) => Profile::Mp4,
        ("mkv", None | Some(Codec::H264)) => Profile::Matroska,
        ("webm", None | Some(Codec::Vp8)) => Profile::Vp8,
        ("webm", Some(Codec::Vp9)) => Profile::Vp9,
        _ => return Err(Failure::Usage),
    };
    let stage = Stage::prepare(&args.input, &output, mode)?;
    let receipt = lecturejet_media::render(
        &args.input,
        stage.input(),
        stage.writer()?,
        profile,
        args.audio_stream,
        args.rnnoise,
        cancel.clone(),
    )?;
    let outcome = stage.seal(receipt.identity)?.publish(&cancel)?;
    let (_, video, audio) = profile.names();
    println!(
        "output={} video={video} audio={audio} frames={} samples={} cuts={}",
        output.display(),
        receipt.frames,
        receipt.samples,
        receipt.report.analysis.cuts().len()
    );
    Ok(outcome)
}

pub fn render(args: Render, cancel: Arc<AtomicBool>) -> ExitCode {
    match run(args, cancel) {
        Ok(Outcome::Durable) => ExitCode::SUCCESS,
        Ok(Outcome::VisibleWarning(message)) => {
            eprintln!("{message}");
            ExitCode::from(3)
        }
        Err(e) => {
            eprintln!("{e}");
            match e {
                Failure::Publication(publication::Error::Cancelled)
                | Failure::Media(lecturejet_media::Error::Cancelled) => ExitCode::from(130),
                Failure::Usage => ExitCode::from(2),
                _ => ExitCode::FAILURE,
            }
        }
    }
}
