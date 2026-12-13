//! Opt-in real-media qualification for the supported audio/container tuple.
//!
//! Run with `LECTUREJET_REAL_MEDIA=1` and a qualified GStreamer registry. FFmpeg is
//! used only as a fixture generator; it is not a production dependency.

use lecturejet_media::{AudioChunk, AudioMode, CancelToken, MediaError, PcmConsumer, Runtime};
use std::path::{Path, PathBuf};
use std::process::Command;

#[derive(Default)]
struct Collector {
    starts: Vec<u64>,
    max_abs: f32,
}

impl PcmConsumer for Collector {
    fn consume(&mut self, chunk: AudioChunk<'_>) -> Result<(), MediaError> {
        self.starts.push(chunk.start().as_u64());
        self.max_abs = self.max_abs.max(
            chunk
                .samples()
                .iter()
                .map(|sample| sample.abs())
                .fold(0.0, f32::max),
        );
        Ok(())
    }
}

fn fixture(dir: &Path, extension: &str, codec: &str) -> PathBuf {
    let path = dir.join(format!("fixture.{extension}"));
    let status = Command::new("ffmpeg")
        .args([
            "-hide_banner",
            "-loglevel",
            "error",
            "-f",
            "lavfi",
            "-i",
            "anullsrc=channel_layout=mono:sample_rate=48000:duration=1.2",
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=880:sample_rate=48000:duration=1.2",
            "-map",
            "0:a",
            "-map",
            "1:a",
            "-c:a",
            codec,
            "-ar",
            "48000",
            "-y",
        ])
        .arg(&path)
        .status()
        .expect("ffmpeg must be installed for opt-in qualification");
    assert!(
        status.success(),
        "fixture generation failed for {extension}"
    );
    path
}

fn h264_aac_fixture(dir: &Path) -> PathBuf {
    let path = dir.join("fixture-h264-aac.mp4");
    let status = Command::new("ffmpeg")
        .args([
            "-hide_banner",
            "-loglevel",
            "error",
            "-f",
            "lavfi",
            "-i",
            "testsrc2=size=64x64:rate=30:duration=1.2",
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=440:sample_rate=48000:duration=1.2",
            "-map",
            "0:v",
            "-map",
            "1:a",
            "-c:v",
            "libx264",
            "-pix_fmt",
            "yuv420p",
            "-c:a",
            "aac",
            "-ar",
            "48000",
            "-shortest",
            "-y",
        ])
        .arg(&path)
        .status()
        .expect("ffmpeg must be installed for opt-in qualification");
    assert!(status.success(), "H.264/AAC fixture generation failed");
    path
}

#[test]
fn h264_aac_audio_analysis_does_not_initialize_video_output() {
    if std::env::var_os("LECTUREJET_REAL_MEDIA").is_none() {
        eprintln!("skipping opt-in real-media qualification; set LECTUREJET_REAL_MEDIA=1");
        return;
    }
    let dir =
        std::env::temp_dir().join(format!("lecturejet-media-h264-aac-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = h264_aac_fixture(&dir);
    let runtime = Runtime::initialize().unwrap();
    let discovery = runtime.discover(&path).unwrap();
    let repeat = runtime.discover(&path).unwrap();
    assert_eq!(discovery.video_stream_count(), 1);
    assert_eq!(discovery.audio_streams().len(), 1);
    assert_eq!(
        discovery.selected_audio_identity().stream_id(),
        repeat.selected_audio_identity().stream_id()
    );

    let mut collector = Collector::default();
    let receipt = runtime
        .scan_audio(
            &discovery,
            AudioMode::Mono,
            &CancelToken::new(),
            &mut collector,
        )
        .unwrap();
    assert!(receipt.samples > 48_000);
    assert!(receipt.buffers > 0);
    assert!(!collector.starts.is_empty());
    assert_eq!(*collector.starts.first().unwrap(), 0);
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn cancellation_before_audio_pad_linking_returns_without_waiting() {
    if std::env::var_os("LECTUREJET_REAL_MEDIA").is_none() {
        eprintln!("skipping opt-in real-media qualification; set LECTUREJET_REAL_MEDIA=1");
        return;
    }
    let dir = std::env::temp_dir().join(format!("lecturejet-media-cancel-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = fixture(&dir, "cancel.mp4", "aac");
    let runtime = Runtime::initialize().unwrap();
    let discovery = runtime.discover(&path).unwrap();
    let token = CancelToken::new();
    token.cancel();
    let mut collector = Collector::default();
    assert_eq!(
        runtime.scan_audio(&discovery, AudioMode::Mono, &token, &mut collector),
        Err(MediaError::Cancelled)
    );
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn qualified_audio_containers_bind_and_scan_selected_stream() {
    if std::env::var_os("LECTUREJET_REAL_MEDIA").is_none() {
        eprintln!("skipping opt-in real-media qualification; set LECTUREJET_REAL_MEDIA=1");
        return;
    }
    let dir = std::env::temp_dir().join(format!("lecturejet-media-qual-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let cases = [
        ("mp4", "aac"),
        ("mkv", "aac"),
        ("mkv", "libopus"),
        ("webm", "libopus"),
        ("ts", "aac"),
    ];
    let runtime = Runtime::initialize().unwrap();
    for (index, (extension, codec)) in cases.into_iter().enumerate() {
        let path = fixture(&dir, &format!("{index}.{extension}"), codec);
        let discovery = runtime.discover(&path).unwrap();
        let repeat = runtime.discover(&path).unwrap();
        assert_eq!(
            discovery.audio_streams().len(),
            2,
            "{extension} stream count"
        );
        assert_eq!(discovery.selected_audio().ordinal, 0);
        assert_eq!(
            discovery.selected_audio().stream_id,
            repeat.selected_audio().stream_id
        );
        assert_eq!(
            discovery.selected_audio().stream_id.as_deref(),
            Some(discovery.selected_audio_identity().stream_id())
        );
        assert!(
            discovery.selected_audio().stream_id.is_some(),
            "{extension} stream ID"
        );
        let mut collector = Collector::default();
        let receipt = runtime
            .scan_audio(
                &discovery,
                AudioMode::Mono,
                &CancelToken::new(),
                &mut collector,
            )
            .unwrap();
        assert!(receipt.samples > 48_000, "{extension} decoded samples");
        assert!(receipt.buffers > 0, "{extension} decoded buffers");
        assert_eq!(*collector.starts.first().unwrap(), 0);
        assert!(
            collector.max_abs < 0.01,
            "selected stream was not the silent track"
        );
        assert!(collector.starts.windows(2).all(|pair| pair[1] >= pair[0]));
    }
    let _ = std::fs::remove_dir_all(dir);
}
