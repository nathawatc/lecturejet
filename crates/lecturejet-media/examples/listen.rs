//! Development only: stream the pre-cut RNNoise signal as mono 48 kHz f32le.
use std::{
    env,
    io::{self, Write},
    path::PathBuf,
};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let path = PathBuf::from(env::args_os().nth(1).ok_or("expected an input path")?);
    let mut stdout = io::BufWriter::new(io::stdout().lock());
    let report =
        lecturejet_media::analyze_with_pcm(&path, None, true, Default::default(), |pcm| {
            for x in pcm {
                stdout.write_all(&x.to_le_bytes())?;
            }
            Ok(())
        })?;
    if report.analysis.extent() != report.analysis.samples() {
        return Err("listening comparison requires contiguous audio".into());
    }
    stdout.flush()?;
    Ok(())
}
