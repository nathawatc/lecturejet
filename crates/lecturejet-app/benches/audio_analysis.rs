use std::time::Instant;

use lecturejet_app::AnalysisJob;
use lecturejet_core::SilencePolicy;
use lecturejet_media::{AudioMode, CancelToken};

fn write_fixture(path: &std::path::Path, frames: usize) {
    let data_bytes = frames * 2;
    let mut bytes = Vec::with_capacity(44 + data_bytes);
    bytes.extend_from_slice(b"RIFF");
    bytes.extend_from_slice(&(36u32 + data_bytes as u32).to_le_bytes());
    bytes.extend_from_slice(b"WAVEfmt ");
    bytes.extend_from_slice(&16u32.to_le_bytes());
    bytes.extend_from_slice(&1u16.to_le_bytes());
    bytes.extend_from_slice(&1u16.to_le_bytes());
    bytes.extend_from_slice(&48_000u32.to_le_bytes());
    bytes.extend_from_slice(&96_000u32.to_le_bytes());
    bytes.extend_from_slice(&2u16.to_le_bytes());
    bytes.extend_from_slice(&16u16.to_le_bytes());
    bytes.extend_from_slice(b"data");
    bytes.extend_from_slice(&(data_bytes as u32).to_le_bytes());
    for frame in 0..frames {
        let sample = if (frame / 48_000) % 2 == 0 {
            0i16
        } else {
            3200i16
        };
        bytes.extend_from_slice(&sample.to_le_bytes());
    }
    std::fs::write(path, bytes).unwrap();
}

fn main() {
    let path = std::env::temp_dir().join(format!(
        "lecturejet-rust-audio-bench-{}.wav",
        std::process::id()
    ));
    let frames = 48_000 * 5;
    write_fixture(&path, frames);
    let policy = SilencePolicy::new(-38.0, 450, 150).unwrap();
    let warmup = AnalysisJob::new(policy)
        .analyze(&path, AudioMode::Mono, &CancelToken::new())
        .unwrap();
    std::hint::black_box(warmup.plan.kept_samples());
    let iterations = 5;
    let started = Instant::now();
    let mut kept = 0;
    for _ in 0..iterations {
        let output = AnalysisJob::new(policy)
            .analyze(&path, AudioMode::Mono, &CancelToken::new())
            .unwrap();
        kept = output.plan.kept_samples();
        std::hint::black_box(kept);
    }
    let elapsed = started.elapsed();
    let processed = frames as f64 * iterations as f64;
    println!(
        "rust_audio_analysis frames={} iterations={} elapsed_ms={} samples_per_second={:.0} kept_samples={}",
        frames * iterations,
        iterations,
        elapsed.as_secs_f64() * 1000.0,
        processed / elapsed.as_secs_f64(),
        kept
    );
    let _ = std::fs::remove_file(path);
}
