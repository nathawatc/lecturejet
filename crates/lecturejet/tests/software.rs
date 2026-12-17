use std::{
    fs,
    path::Path,
    process::{Command, Output},
};
use tempfile::tempdir;

fn success(output: Output) -> Vec<u8> {
    assert!(output.status.success(), "{output:?}");
    output.stdout
}

fn render(input: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_lecturejet"))
        .current_dir(input.parent().unwrap())
        .args(["render", "--hardware", "off"])
        .arg(input)
        .args(args)
        .output()
        .unwrap()
}

fn fixture(path: &Path, video: &str, audio: &str, delayed: &str) {
    let mut cmd = Command::new("ffmpeg");
    cmd.args(["-nostdin", "-v", "error"]);
    for (stream, source) in [("video", video), ("audio", audio)] {
        if delayed == stream {
            cmd.args(["-itsoffset", "0.5"]);
        }
        cmd.args(["-f", "lavfi", "-i", source]);
    }
    success(
        cmd.args([
            "-fps_mode",
            "passthrough",
            "-c:v",
            "libx264",
            "-threads:v",
            "1",
            "-x264-params",
            "b-adapt=0:scenecut=0",
            "-c:a",
            "pcm_s16le",
        ])
        .arg(path)
        .output()
        .unwrap(),
    );
}

fn probe(path: &Path, stream: &str, entries: &str) -> String {
    let bytes = success(
        Command::new("ffprobe")
            .args([
                "-v",
                "error",
                "-select_streams",
                stream,
                "-show_entries",
                entries,
                "-of",
                "csv=p=0",
            ])
            .arg(path)
            .output()
            .unwrap(),
    );
    String::from_utf8(bytes).unwrap()
}

fn decode(path: &Path, args: &[&str]) -> Vec<u8> {
    success(
        Command::new("ffmpeg")
            .args(["-nostdin", "-v", "error", "-xerror", "-i"])
            .arg(path)
            .args(args)
            .arg("pipe:1")
            .output()
            .unwrap(),
    )
}

// ffprobe prints *_time in seconds with six decimal places.
fn micros(time: &str) -> i64 {
    time.replace('.', "").parse().unwrap()
}

fn audio(path: &Path, onset_us: i64, samples: usize) -> Vec<i16> {
    let pts = probe(path, "a:0", "frame=pts_time");
    assert_eq!(micros(pts.lines().next().unwrap()), onset_us, "{path:?}");
    let bytes = decode(path, &["-map", "0:a:0", "-f", "s16le"]);
    assert_eq!(bytes.len(), samples * 2, "{path:?}");
    bytes
        .as_chunks::<2>()
        .0
        .iter()
        .map(|&b| i16::from_le_bytes(b))
        .collect()
}

fn video(path: &Path) -> Vec<(i64, i64)> {
    let frames = probe(path, "v:0", "frame=pts_time,duration_time");
    let mut lines = frames.lines().peekable();
    let mut intervals = Vec::new();
    while let Some(line) = lines.next() {
        let (pts, duration) = line.split_once(',').unwrap();
        let start = micros(pts);
        // Matroska/WebM can omit frame durations. Video is the longest
        // stream in every fixture, so the container end bounds its last frame.
        let end = if let Some(next) = lines.peek() {
            micros(next.split_once(',').unwrap().0)
        } else if duration == "N/A" {
            micros(probe(path, "v:0", "format=duration").trim())
        } else {
            start + micros(duration)
        };
        intervals.push((start, end - start));
    }
    intervals
}

fn luma(path: &Path) -> Vec<i64> {
    let raw = decode(
        path,
        &[
            "-map",
            "0:v:0",
            "-fps_mode",
            "passthrough",
            "-vf",
            "extractplanes=y",
            "-f",
            "rawvideo",
        ],
    );
    assert_eq!(raw.len() % (96 * 64), 0);
    raw.as_chunks::<{ 96 * 64 }>()
        .0
        .iter()
        .map(|frame| frame.iter().map(|&v| i64::from(v)).sum::<i64>() / 6144)
        .collect()
}

fn check_profile(name: &str, codec: &str, audio_codec: &str) {
    let dir = tempdir().unwrap();
    let input = dir.path().join("source.mkv");
    let output = dir.path().join(name);
    // Each source frame has a distinct gray level. Drop every third frame before
    // encoding, so both cut boundaries fall strictly inside display intervals.
    fixture(
        &input,
        "nullsrc=s=96x64:r=25:d=1.8,geq=lum='20+4*N':cb=128:cr=128,select='not(eq(mod(n,3),1))'",
        "aevalsrc='0.4*sin(2*PI*1000*t)*(between(n,2400,19199)+between(n,57600,75359))':s=48000,atrim=end_sample=76814",
        "",
    );
    assert!(
        probe(&input, "v:0", "frame=pict_type")
            .lines()
            .any(|t| t == "B")
    );
    success(render(&input, &[name, "--video-codec", codec]));
    for (stream, expected) in [("v:0", codec), ("a:0", audio_codec)] {
        assert_eq!(probe(&output, stream, "stream=codec_name").trim(), expected);
    }

    // Quiet [400,1200) ms minus two 150 ms margins removes [550,1050).
    let map = |t: i64| t - (t - 550_000).clamp(0, 500_000);
    let source = video(&input);
    let levels = luma(&input);
    assert_eq!(source.len(), levels.len());
    assert!(
        source
            .windows(2)
            .any(|pair| pair[1].0 - pair[0].0 == 80_000)
    );
    let mut expected = Vec::new();
    let mut retained = Vec::new();
    for (i, &(start, duration)) in source.iter().enumerate() {
        let end = start + duration;
        if map(end) > map(start) {
            expected.push((map(start), map(end) - map(start)));
            retained.push(levels[i]);
        }
    }
    assert_eq!(video(&output), expected);
    let actual = luma(&output);
    assert_eq!(actual.len(), retained.len());
    for (i, (&a, &b)) in actual.iter().zip(&retained).enumerate() {
        assert!(a.abs_diff(b) <= 2, "frame {i}: luma {a} != {b}");
    }

    // A short final encoder frame must not add padding. Check both sides of
    // the splice as well as onset/tail; allow ringing from lossy coding.
    let pcm = audio(&output, 0, 76_814 - 24_000);
    for (range, start, end) in [
        (0..26_400, 2400, 19_200),
        (26_400..pcm.len(), 33_600, 51_360),
    ] {
        let loud = |&v: &i16| v.unsigned_abs() > 5000;
        let first = range.start + pcm[range.clone()].iter().position(loud).unwrap();
        let last = range.start + pcm[range].iter().rposition(loud).unwrap() + 1;
        assert!(
            first.abs_diff(start) <= 12 && last.abs_diff(end) <= 12,
            "marker {first}..{last}"
        );
    }
}

#[test]
fn fractional_cut_remnants_follow_the_container_clock() {
    let dir = tempdir().unwrap();
    let input = dir.path().join("source.mov");
    // Offset 25 fps video by 1430 samples. At both cuts the leading image
    // retains only 10 samples, distinguishable in MP4 but not on MKV's ms grid.
    success(
        Command::new("ffmpeg")
            .args([
                "-nostdin",
                "-v",
                "error",
                "-f",
                "lavfi",
                "-i",
                "testsrc2=s=96x64:r=25:d=4",
                "-f",
                "lavfi",
                "-i",
                "aevalsrc='0.4*sin(2*PI*1000*t)*gte(mod(t,2),1)':s=48000:d=4",
                "-vf",
                "settb=1/48000,setpts=PTS+1430",
                "-enc_time_base:v",
                "1:48000",
                "-fps_mode",
                "passthrough",
                "-c:v",
                "libx264",
                "-bf",
                "0",
                "-movie_timescale",
                "48000",
                "-c:a",
                "pcm_s16le",
            ])
            .arg(&input)
            .output()
            .unwrap(),
    );
    for (name, tick) in [("out.mp4", 1), ("out.mkv", 1000)] {
        success(render(&input, &[name]));
        let boundary = |i: i64| {
            let t = 29_792 + i * 40_000;
            let kept = t - (t - 150_000).clamp(0, 700_000) - (t - 2_150_000).clamp(0, 700_000);
            (kept + tick / 2) / tick * tick
        };
        let expected: Vec<_> = (0..100)
            .filter_map(|i| {
                let start = boundary(i);
                let duration = boundary(i + 1) - start;
                (duration > 0).then_some((start, duration))
            })
            .collect();
        assert_eq!(video(&dir.path().join(name)), expected, "{name}");
    }
}

#[test]
fn linear_vfr_mp4() {
    check_profile("out.mp4", "h264", "aac");
}
#[test]
fn linear_vfr_mkv() {
    check_profile("out.mkv", "h264", "aac");
}
#[test]
fn linear_vfr_vp8() {
    check_profile("out.webm", "vp8", "opus");
}
#[test]
fn linear_vfr_vp9() {
    check_profile("out.webm", "vp9", "opus");
}

const VIDEO: &str = "testsrc2=s=96x64:r=10:d=3";
const TONE: &str = "sine=frequency=1000:sample_rate=48000,atrim=end_sample=112814";

#[test]
fn delayed_pcm_round_trips_or_fails_privately() {
    let dir = tempdir().unwrap();
    let input = dir.path().join("source.mkv");
    fixture(&input, VIDEO, TONE, "audio");
    let original = video(&input);
    assert_eq!(original[0].0, 0);
    audio(&input, 500_000, 112_814);
    success(render(&input, &["out.mkv", "--video-codec", "h264"]));
    let mkv = dir.path().join("out.mkv");
    assert_eq!(video(&mkv), original);
    audio(&mkv, 500_000, 112_814);

    let mp4 = dir.path().join("out.mp4");
    fs::write(&mp4, b"existing").unwrap();
    let result = render(&input, &["out.mp4", "--video-codec", "h264", "--force"]);
    if result.status.success() {
        // Future muxers may preserve both the empty edit and discard padding.
        assert_eq!(video(&mp4), original);
        audio(&mp4, 500_000, 112_814);
    } else {
        assert_eq!(result.status.code(), Some(1), "{result:?}");
        assert!(
            String::from_utf8_lossy(&result.stderr).contains("use MKV"),
            "{result:?}"
        );
        assert_eq!(fs::read(mp4).unwrap(), b"existing");
    }
    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 3);
}

#[test]
fn video_can_start_after_audio() {
    let dir = tempdir().unwrap();
    let input = dir.path().join("source.mkv");
    fixture(&input, VIDEO, TONE, "video");
    success(render(&input, &["out.mp4", "--video-codec", "h264"]));
    let output = dir.path().join("out.mp4");
    assert_eq!(video(&output)[0].0, 500_000);
    audio(&output, 0, 112_814);
}

#[test]
fn in_place_requires_the_original_container() {
    let dir = tempdir().unwrap();
    for (ext, wrong) in [
        ("mp4", "mkv"),
        ("mkv", "mp4"),
        ("webm", "mkv"),
        ("mkv", "webm"),
    ] {
        let original = dir.path().join(format!("original-{wrong}.{ext}"));
        let codec = if ext == "webm" { "libvpx" } else { "libx264" };
        success(
            Command::new("ffmpeg")
                .args([
                    "-nostdin",
                    "-v",
                    "error",
                    "-f",
                    "lavfi",
                    "-i",
                    "color=s=64x64:r=10:d=1",
                    "-f",
                    "lavfi",
                    "-i",
                    "sine=r=48000:d=1",
                    "-c:v",
                    codec,
                ])
                .arg(&original)
                .output()
                .unwrap(),
        );
        let renamed = original.with_extension(wrong);
        fs::copy(&original, &renamed).unwrap();
        success(render(&original, &["--in-place"]));
        let before = fs::read(&renamed).unwrap();
        let result = render(&renamed, &["--in-place"]);
        assert_eq!(result.status.code(), Some(1), "{result:?}");
        assert!(String::from_utf8_lossy(&result.stderr).contains("input container"));
        assert_eq!(fs::read(&renamed).unwrap(), before);
        success(render(&renamed, &[&format!("converted-{ext}.{wrong}")]));
    }
}

#[test]
fn media_failure_never_publishes() {
    let dir = tempdir().unwrap();
    let input = dir.path().join("broken.mkv");
    fs::write(&input, b"invalid media").unwrap();
    for args in [&["new.mp4"][..], &["--in-place"]] {
        let result = render(&input, args);
        assert_eq!(result.status.code(), Some(1), "{result:?}");
        assert_eq!(fs::read(&input).unwrap(), b"invalid media");
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
    }
}
