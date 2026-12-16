use lecturejet_media::analyze;
use std::{fs, path::Path, process::Command};

fn fixture(path: &Path, args: &[&str]) {
    let output = Command::new("ffmpeg")
        .args(["-nostdin", "-v", "error"])
        .args(args)
        .arg(path)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn non_default_track_resamples_and_drains() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("two.mp4");
    fixture(
        &path,
        &[
            "-f",
            "lavfi",
            "-i",
            "sine=d=2:r=48000",
            "-f",
            "lavfi",
            "-i",
            "sine=d=1:r=44100,apad=pad_dur=1",
            "-map",
            "0:a",
            "-map",
            "1:a",
            "-c:a",
            "aac",
        ],
    );
    let first = analyze(&path, None, Default::default()).unwrap();
    assert_eq!(first.stream, 0);
    assert_eq!(first.analysis.removed(), 0);
    let second = analyze(&path, Some(1), Default::default()).unwrap();
    assert_eq!(second.decoder, "aac");
    assert_eq!(second.origin_pts, 0);
    assert_eq!(second.analysis.samples(), 96_000);
    assert_eq!(second.analysis.cuts().len(), 1);
    assert_eq!(second.analysis.cuts()[0], 55_200..88_800);
    assert!(analyze(&path, Some(2), Default::default()).is_err());
}

#[test]
fn mov_edit_preserves_onset_and_partial_tail_impulses() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("impulses.m4a");
    fixture(
        &path,
        &[
            "-f",
            "lavfi",
            "-i",
            "aevalsrc='0.8*(eq(n,123)+eq(n,48076))':s=48000:d=1.1,atrim=end_sample=48137",
            "-c:a",
            "aac",
            "-b:a",
            "192k",
            "-movie_timescale",
            "48000",
        ],
    );
    let mut pcm = Vec::new();
    let report = lecturejet_media::analyze_with_pcm(&path, None, false, Default::default(), |s| {
        pcm.extend_from_slice(s);
        Ok(())
    })
    .unwrap();
    assert_eq!(report.origin_pts, 0);
    assert_eq!(pcm.len(), 48137);
    for expected in [123, 48076] {
        let peak = (expected - 60..=expected + 60)
            .max_by(|&a, &b| pcm[a].abs().total_cmp(&pcm[b].abs()))
            .unwrap();
        assert_eq!(peak, expected);
        assert!(pcm[peak].abs() > 0.1);
    }
}

#[test]
fn unobserved_time_is_not_quiet_pcm() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("gap.mkv");
    fixture(
        &path,
        &[
            "-f",
            "lavfi",
            "-i",
            r"sine=d=3:r=48000,asetnsamples=n=480,aselect=not(between(t\,1\,1.99))",
            "-c:a",
            "pcm_s16le",
        ],
    );
    let report = analyze(&path, None, Default::default()).unwrap();
    let mut filtered = Vec::new();
    let cleaned =
        lecturejet_media::analyze_with_pcm(&path, None, true, Default::default(), |pcm| {
            filtered.extend_from_slice(pcm);
            Ok(())
        })
        .unwrap();
    assert_eq!(cleaned.analysis.extent(), 144_000);
    assert_eq!(filtered.len(), 96_000);
    // The two one-second sine segments are identical. A gap resets model state.
    assert_eq!(&filtered[..48_000], &filtered[48_000..]);
    assert_eq!(report.analysis.extent(), 144_000);
    assert_eq!(report.analysis.samples(), 96_000);
    assert_eq!(report.analysis.removed(), 0);
}

#[test]
fn transport_stream_preserves_offset() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("offset.ts");
    fixture(
        &path,
        &[
            "-f",
            "lavfi",
            "-i",
            "sine=d=3:r=48000",
            "-c:a",
            "aac",
            "-muxdelay",
            "0.7",
        ],
    );
    let report = analyze(&path, None, Default::default()).unwrap();
    assert_eq!(report.time_base, (1, 90_000));
    assert_eq!(report.origin_pts, 126_000);
}

#[test]
fn reject_playlists_and_damaged_input() {
    let dir = tempfile::tempdir().unwrap();
    let wav = dir.path().join("track.wav");
    fixture(&wav, &["-f", "lavfi", "-i", "sine=d=2:r=48000", "-ac", "2"]);
    assert_eq!(
        analyze(&wav, None, Default::default())
            .unwrap()
            .analysis
            .samples(),
        96_000
    );
    let list = dir.path().join("list.ffconcat");
    fs::write(&list, "ffconcat version 1.0\nfile track.wav\n").unwrap();
    assert!(analyze(&list, None, Default::default()).is_err());
    fs::OpenOptions::new()
        .write(true)
        .open(&wav)
        .unwrap()
        .set_len(17_001)
        .unwrap();
    assert!(analyze(&wav, None, Default::default()).is_err());
}
