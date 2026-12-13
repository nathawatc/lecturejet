use std::fs::File;

use gstreamer as gst;
use gstreamer::prelude::*;
use lecturejet_core::{EditPlan, SampleIndex48k, SampleSpan};

use super::pipeline::bus_error;
use super::profile::resolve_va_factory;
use super::timing::{
    map_video_interval_timing, sample_ceil, sample_floor, signed_delta, signed_nanos,
};
use super::{RenderProfile, SoftwareOutput};
use crate::{AudioMode, CancelToken, Runtime, discover_vaapi_devices};

#[test]
fn va_factory_resolution_rejects_mismatched_render_node() {
    gst::init().unwrap();
    assert_eq!(
        resolve_va_factory("h264enc", Some(std::path::Path::new("/dev/dri/renderD999"))),
        None
    );
    if gst::ElementFactory::find("vah264enc").is_some()
        && let Some(first_node) = discover_vaapi_devices().first()
    {
        assert!(resolve_va_factory("h264enc", Some(first_node)).is_some());
    }
}

#[test]
fn bus_error_drains_preceding_messages_and_returns_error() {
    gst::init().unwrap();
    let pipeline = gst::Pipeline::new();
    let bus = pipeline.bus().unwrap();
    let tag = gst::TagList::new();
    bus.post(gst::message::Tag::new(tag)).unwrap();
    bus.post(gst::message::Error::new(
        gst::CoreError::Failed,
        "simulated pipeline failure",
    ))
    .unwrap();
    let err = bus_error(&pipeline).expect("error behind tag message must be found");
    assert!(err.contains("simulated pipeline failure"), "got: {err}");
    assert!(bus_error(&pipeline).is_none());
}

#[test]
fn mux_factory_matches_container_for_va_and_software_outputs() {
    assert_eq!(SoftwareOutput::WebmVp8Opus.mux_factory(), "webmmux");
    assert_eq!(SoftwareOutput::WebmVp9Opus.mux_factory(), "webmmux");
    assert_eq!(SoftwareOutput::Mp4H264Aac.mux_factory(), "mp4mux");
    assert_eq!(SoftwareOutput::MkvH264Aac.mux_factory(), "matroskamux");
    assert_eq!(SoftwareOutput::VaH264Aac.mux_factory(), "mp4mux");
    assert_eq!(SoftwareOutput::VaMkvH264Aac.mux_factory(), "matroskamux");
    assert_eq!(SoftwareOutput::VaHevcAac.mux_factory(), "mp4mux");
    assert_eq!(SoftwareOutput::VaMkvHevcAac.mux_factory(), "matroskamux");
}

fn generate_webm_fixture(
    path: &std::path::Path,
    video_buffers: u32,
    fps: u32,
    audio_buffers: u32,
    audio_rate: u32,
    audio_channels: u32,
) {
    let status = std::process::Command::new("gst-launch-1.0")
        .args(["-q", "-e", "webmmux", "name=mux", "!", "filesink"])
        .arg(format!("location={}", path.display()))
        .args([
            "videotestsrc",
            &format!("num-buffers={video_buffers}"),
            "!",
            &format!("video/x-raw,framerate={fps}/1,width=160,height=120"),
            "!",
            "videoconvert",
            "!",
            "vp8enc",
            "deadline=1",
            "!",
            "queue",
            "!",
            "mux.",
        ])
        .args([
            "audiotestsrc",
            &format!("num-buffers={audio_buffers}"),
            "!",
            &format!("audio/x-raw,rate={audio_rate},channels={audio_channels}"),
            "!",
            "audioconvert",
            "!",
            "audioresample",
            "!",
            "opusenc",
            "!",
            "queue",
            "!",
            "mux.",
        ])
        .status()
        .unwrap();
    assert!(status.success());
}

#[test]
fn rnnoise_render_handles_stereo_44k_and_missing_intermediate_pts() {
    if std::env::var_os("LECTUREJET_RENDER").is_none() {
        eprintln!("skipping RNNoise render qualification; set LECTUREJET_RENDER=1");
        return;
    }
    let runtime = Runtime::initialize().unwrap();
    if !runtime.factory_available("audiornnoise") {
        eprintln!("skipping RNNoise render qualification; audiornnoise unavailable");
        return;
    }
    let root = std::env::temp_dir().join(format!("lecturejet-rnnoise-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    let input = root.join("stereo44k.webm");
    let output = root.join("denoised.webm");
    generate_webm_fixture(&input, 24, 24, 44, 44_100, 2);
    let discovery = runtime.discover(&input).unwrap();
    let plan = EditPlan::from_detected_cuts(SampleIndex48k::new(48_000), &[]).unwrap();
    let file = File::create(&output).unwrap();
    let finalized = runtime
        .render(
            &discovery,
            &plan,
            RenderProfile {
                output: SoftwareOutput::WebmVp8Opus,
                audio: AudioMode::DenoisedMono,
                vaapi_device: None,
            },
            file,
            &CancelToken::new(),
        )
        .unwrap_or_else(|error| panic!("RNNoise render failed: {error:?}"));
    assert!(finalized.audio_samples > 0);
    assert!(finalized.video_frames > 0);
    let _file = finalized.into_file();
    assert!(std::fs::metadata(&output).unwrap().len() > 0);
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn signed_track_offsets_preserve_early_video_and_late_audio() {
    let audio = gst::ClockTime::from_nseconds(2_000_000_000);
    let common = gst::ClockTime::from_nseconds(1_000_000_000);
    assert_eq!(signed_delta(audio, common).unwrap(), 1_000_000_000);
    assert_eq!(signed_nanos(500_000_000, audio).unwrap(), -1_500_000_000);
    assert_eq!(sample_floor(-1), Ok(0));
    assert_eq!(sample_ceil(1_000_000_000).unwrap(), 48_000);
}

#[test]
fn no_cut_vfr_intervals_keep_exact_decoded_duration() {
    let plan = EditPlan::from_detected_cuts(SampleIndex48k::new(48_000), &[]).unwrap();
    let result = map_video_interval_timing(
        1,
        1_000_001,
        &plan,
        gst::ClockTime::ZERO,
        gst::ClockTime::ZERO,
    );
    assert_eq!(result, Ok(Some((1, 1_000_000))));
}

#[test]
fn video_frame_straddling_audio_origin_keeps_pre_audio_duration() {
    let audio_origin = gst::ClockTime::from_nseconds(100_000_000);
    let common_origin = gst::ClockTime::ZERO;
    // No cuts: [80ms, 120ms) spans 20ms before audio_origin + 20ms after.
    let plan_no_cut = EditPlan::from_detected_cuts(SampleIndex48k::new(48_000), &[]).unwrap();
    assert_eq!(
        map_video_interval_timing(
            80_000_000,
            120_000_000,
            &plan_no_cut,
            audio_origin,
            common_origin
        ),
        Ok(Some((80_000_000, 40_000_000)))
    );
    // Leading audio cut [0ms, 50ms): pre-audio 20ms must still be emitted, not dropped.
    let cut = SampleSpan::new(SampleIndex48k::new(0), SampleIndex48k::new(2_400)).unwrap();
    let plan_cut = EditPlan::from_detected_cuts(SampleIndex48k::new(48_000), &[cut]).unwrap();
    assert_eq!(
        map_video_interval_timing(
            80_000_000,
            120_000_000,
            &plan_cut,
            audio_origin,
            common_origin
        ),
        Ok(Some((80_000_000, 20_000_000)))
    );
    // Following frame [120ms, 160ms) lands seamlessly at 100ms for the kept [50ms, 60ms) tail.
    assert_eq!(
        map_video_interval_timing(
            120_000_000,
            160_000_000,
            &plan_cut,
            audio_origin,
            common_origin
        ),
        Ok(Some((100_000_000, 10_000_000)))
    );
}

#[test]
fn software_webm_render_finishes_with_real_eos() {
    if std::env::var_os("LECTUREJET_RENDER").is_none() {
        eprintln!("skipping software render qualification; set LECTUREJET_RENDER=1");
        return;
    }
    let root = std::env::temp_dir().join(format!("lecturejet-render-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    let input = root.join("input.webm");
    let output = root.join("output.webm");
    generate_webm_fixture(&input, 30, 30, 48, 48_000, 1);
    let runtime = Runtime::initialize().unwrap();
    let discovery = runtime.discover(&input).unwrap();
    let cut = SampleSpan::new(SampleIndex48k::new(16_000), SampleIndex48k::new(24_000)).unwrap();
    let plan = EditPlan::from_detected_cuts(SampleIndex48k::new(48_000), &[cut]).unwrap();
    let file = File::create(&output).unwrap();
    let result = runtime.render(
        &discovery,
        &plan,
        RenderProfile {
            output: SoftwareOutput::WebmVp8Opus,
            audio: AudioMode::Mono,
            vaapi_device: None,
        },
        file,
        &CancelToken::new(),
    );
    let finalized = result.unwrap_or_else(|error| panic!("render failed: {error:?}"));
    assert_eq!(finalized.audio_samples, 40_000);
    assert!(finalized.video_frames > 0);
    let _file = finalized.into_file();
    assert!(std::fs::metadata(&output).unwrap().len() > 0);

    let mp4_plugins = ["openh264enc", "h264parse", "faac", "aacparse", "mp4mux"];
    if mp4_plugins
        .iter()
        .all(|factory| gst::ElementFactory::find(factory).is_some())
    {
        let mp4 = root.join("output.mp4");
        let mp4_file = File::create(&mp4).unwrap();
        let finalized = runtime
            .render(
                &discovery,
                &plan,
                RenderProfile {
                    output: SoftwareOutput::Mp4H264Aac,
                    audio: AudioMode::Mono,
                    vaapi_device: None,
                },
                mp4_file,
                &CancelToken::new(),
            )
            .unwrap_or_else(|error| panic!("MP4 render failed: {error:?}"));
        assert!(finalized.audio_samples > 0);
        assert!(finalized.video_frames > 0);
        let _file = finalized.into_file();
        assert!(std::fs::metadata(&mp4).unwrap().len() > 0);
    }
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn render_input_uses_the_discovered_audio_track_pcm() {
    if std::env::var_os("LECTUREJET_REAL_MEDIA").is_none() {
        eprintln!(
            "skipping opt-in real-media render audio qualification; set LECTUREJET_REAL_MEDIA=1"
        );
        return;
    }
    let root = std::env::temp_dir().join(format!(
        "lecturejet-render-audio-track-{}",
        std::process::id()
    ));
    std::fs::create_dir_all(&root).unwrap();
    let input = root.join("input.mp4");
    let status = std::process::Command::new("ffmpeg")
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
            "anullsrc=channel_layout=mono:sample_rate=48000:duration=1.2",
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=880:sample_rate=48000:duration=1.2",
            "-map",
            "0:v",
            "-map",
            "1:a",
            "-map",
            "2:a",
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
        .arg(&input)
        .status()
        .unwrap();
    assert!(status.success());
    let runtime = Runtime::initialize().unwrap();
    let discovery = runtime.discover(&input).unwrap();
    let (pipeline, audio, _video) =
        super::pipeline::build_input(&discovery, AudioMode::Mono).unwrap();
    pipeline.set_state(gst::State::Playing).unwrap();
    let sample = audio
        .try_pull_sample(gst::ClockTime::from_seconds(5))
        .expect("render audio did not produce PCM");
    let buffer = sample.buffer().unwrap();
    let map = buffer.map_readable().unwrap();
    let (words, remainder) = map.as_slice().as_chunks::<4>();
    assert!(remainder.is_empty());
    let max_abs = words
        .iter()
        .map(|word| f32::from_le_bytes(*word).abs())
        .fold(0.0, f32::max);
    let _ = pipeline.set_state(gst::State::Null);
    assert!(max_abs < 0.01, "render selected the non-silent audio track");
    let _ = std::fs::remove_dir_all(root);
}
