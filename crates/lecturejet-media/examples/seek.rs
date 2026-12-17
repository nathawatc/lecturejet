//! Render to a fresh private benchmark file, never a user destination.
use lecturejet_media::{Codec, Container, Hardware, Profile, Receipt, render};
use std::{env, fs::File, path::PathBuf};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = env::args_os().skip(1);
    let mode = args.next().ok_or("expected linear or seek")?;
    let input = PathBuf::from(args.next().ok_or("expected input")?);
    let output = PathBuf::from(args.next().ok_or("expected private output")?);
    let profile = Profile {
        preserve_container: false,
        container: Container::Mp4,
        codec: Codec::H264,
        hardware: Hardware::Off,
        device: None,
        tag: None,
    };
    let source = File::open(&input)?;
    let mut stage = tempfile::NamedTempFile::new_in(output.parent().ok_or("missing directory")?)?;
    let progress = |_: bool, _: u64, _: Option<u64>, _: usize| {};
    let run = match mode.to_str() {
        Some("linear") => render,
        Some("seek") => Receipt::render_with_video_seeking,
        _ => return Err("expected linear or seek".into()),
    };
    let result = run(
        &input,
        &source,
        stage.as_file_mut().try_clone()?,
        profile,
        Default::default(),
        Default::default(),
        progress,
    )?;
    stage.as_file().sync_all()?;
    stage.persist_noclobber(output)?;
    println!(
        "seeks={} frames={} samples={} cuts={}",
        result.video_seeks,
        result.frames,
        result.samples,
        result.report.analysis.cuts().len()
    );
    Ok(())
}
