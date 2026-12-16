//! Observe the actual synchronous render, not a second approximation of it.
use super::{Frame, Pixel, seek};
use crate::{Codec, Container, Hardware, Profile, Receipt, render};
use std::{cell::RefCell, fs::File, path::Path, process::Command};

#[derive(Default)]
struct Trace {
    seeks: usize,
    images: Vec<(i64, i64, i64, Vec<u8>)>,
    samples: Vec<u32>,
}

thread_local! {
    static TRACE: RefCell<Option<Trace>> = const { RefCell::new(None) };
}

pub(super) fn observe_seek() {
    TRACE.with_borrow_mut(|trace| {
        if let Some(t) = trace {
            t.seeks += 1;
        }
    });
}

pub(crate) fn observe_pcm(pcm: &[f32]) {
    TRACE.with_borrow_mut(|trace| {
        if let Some(t) = trace {
            t.samples.extend(pcm.iter().map(|s| s.to_bits()));
        }
    });
}

pub(super) fn observe_video(frame: &Frame, pts: i64, duration: i64) {
    TRACE.with_borrow_mut(|trace| {
        let Some(t) = trace else { return };
        assert_eq!(frame.format(), Pixel::YUV420P);
        let mut pixels = Vec::new();
        for plane in 0..3 {
            for row in frame
                .data(plane)
                .chunks_exact(frame.stride(plane))
                .take(frame.plane_height(plane) as usize)
            {
                pixels.extend_from_slice(&row[..frame.plane_width(plane) as usize]);
            }
        }
        t.images
            .push((frame.timestamp().unwrap(), pts, duration, pixels));
    });
}

fn run(command: &mut Command) -> Vec<u8> {
    let out = command.output().unwrap();
    assert!(
        out.status.success(),
        "{command:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    out.stdout
}

fn attempt(input: &Path, output: &Path, optimized: bool) -> Result<(Receipt, Trace), crate::Error> {
    let profile = Profile {
        container: Container::Mkv,
        codec: Codec::H264,
        hardware: Hardware::Off,
        device: None,
        tag: None,
    };
    let pinned = File::open(input).unwrap();
    let writer = File::create_new(output).unwrap();
    let progress = |_: bool, _: u64, _: Option<u64>, _: usize| {};
    TRACE.set(Some(Trace::default()));
    let result = if optimized {
        Receipt::render_with_video_seeking(
            input,
            &pinned,
            writer,
            profile,
            Default::default(),
            Default::default(),
            progress,
        )
    } else {
        render(
            input,
            &pinned,
            writer,
            profile,
            Default::default(),
            Default::default(),
            progress,
        )
    };
    let trace = TRACE.take().unwrap();
    result.map(|receipt| (receipt, trace))
}

fn fixture(input: &Path, gop: &str, open: bool) {
    let params = format!("scenecut=0:b-adapt=0:open-gop={}", u8::from(open));
    // Nonuniform presentation, reordered frames, video on both sides of audio,
    // two long gaps and a short one. Lossless audio gives exact cut edges.
    run(Command::new("ffmpeg").args(["-nostdin", "-v", "error", "-f", "lavfi", "-i",
        "testsrc2=s=96x64:r=12:d=22,select='not(eq(mod(n,7),3))'",
        "-itsoffset", "0.25", "-f", "lavfi", "-i",
        "sine=r=48000:d=21,volume='if(between(t,1,8)+between(t,9,16)+between(t,18,19),0,1)':eval=frame",
        "-fps_mode", "vfr", "-c:v", "libx264", "-g", gop, "-bf", "3",
        "-x264-params", &params, "-c:a", "alac"]).arg(input));
}

fn differential(gop: &str, expected_seeks: usize) {
    let dir = tempfile::tempdir().unwrap();
    let input = dir.path().join("source.mp4");
    fixture(&input, gop, false);
    let a = dir.path().join("linear.mkv");
    let b = dir.path().join("optimized.mkv");
    let (linear, reference) = attempt(&input, &a, false).unwrap();
    let (optimized, actual) = attempt(&input, &b, true).unwrap();
    assert_eq!(reference.seeks, 0);
    assert_eq!(actual.seeks, expected_seeks);
    assert_eq!(linear.report.analysis.cuts().len(), 3);
    assert_eq!(
        linear.report.analysis.cuts(),
        optimized.report.analysis.cuts()
    );
    assert_eq!(reference.samples.len() as u64, linear.samples);
    assert!(reference.samples == actual.samples, "kept PCM differs");
    assert_eq!(reference.images.len() as u64, linear.frames);
    assert_eq!(reference.images[0].1, 0);
    assert!(linear.report.origin_pts > 0);
    assert!(reference.images.iter().any(|image| image.2 < 60_000));
    assert_eq!(reference.images.len(), actual.images.len());
    for (i, (left, right)) in reference.images.iter().zip(&actual.images).enumerate() {
        assert!(left == right, "selected frame {i} differs");
    }
    // Compare decoded A/V content and native presentation timestamps/durations
    // separately: the raw-output muxer can quantize VFR timestamps.
    let decoded = |path: &Path| {
        run(Command::new("ffmpeg")
            .args(["-nostdin", "-v", "error", "-i"])
            .arg(path)
            .args(["-fps_mode", "passthrough", "-f", "framemd5", "-"]))
    };
    let timing = |path: &Path| {
        run(Command::new("ffprobe")
            .args([
                "-v",
                "error",
                "-show_entries",
                "frame=stream_index,pts,duration,nb_samples:stream=time_base",
                "-of",
                "compact",
            ])
            .arg(path))
    };
    assert!(timing(&a) == timing(&b), "decoded presentation differs");
    assert!(decoded(&a) == decoded(&b), "decoded content differs");
}

#[test]
fn vfr_b_frames_and_multiple_seeks_match_linear() {
    differential("12", 2);
}

#[test]
fn no_useful_indexed_keyframe_stays_linear() {
    differential("500", 0);
}

#[test]
fn open_gop_recovery_point_aborts_private_attempt() {
    let dir = tempfile::tempdir().unwrap();
    let input = dir.path().join("open.mp4");
    fixture(&input, "12", true);
    attempt(&input, &dir.path().join("linear.mkv"), false).unwrap();
    assert!(matches!(
        attempt(&input, &dir.path().join("private.mkv"), true),
        Err(crate::Error::Invalid("video seek did not land on an IDR"))
    ));
}

#[test]
fn reject_non_idr_recovery_and_truncated_nals() {
    assert!(!seek::idr(&[0, 0, 0, 1, 0x41]));
    assert!(!seek::idr(&[0, 0, 0, 2, 0x65]));
    assert!(seek::idr(&[0, 0, 0, 1, 6, 0, 0, 0, 1, 0x65]));
}
