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
fn short_resampling_preserves_both_edges_and_resets_at_gaps() {
    let dir = tempfile::tempdir().unwrap();
    for (n, expected) in [(20, 22), (24, 26), (44120, 48022)] {
        let path = dir.path().join(format!("{n}.wav"));
        let signal = format!(
            "aevalsrc='0.6*(lt(n,5)-gte(n,{}))':s=44100,atrim=end_sample={n}",
            n - 5
        );
        fixture(&path, &["-f", "lavfi", "-i", &signal, "-c:a", "pcm_s16le"]);
        for rnnoise in [false, true] {
            let mut pcm = Vec::new();
            let report =
                lecturejet_media::analyze_with_pcm(&path, None, rnnoise, Default::default(), |s| {
                    pcm.extend_from_slice(s);
                    Ok(())
                })
                .unwrap();
            assert_eq!(report.analysis.samples(), expected);
            assert_eq!(pcm.len(), expected as usize);
            assert!(pcm[..5].iter().any(|&x| x > 0.001), "onset {n} {rnnoise}");
            assert!(
                pcm[pcm.len() - 5..].iter().any(|&x| x < -0.001),
                "tail {n} {rnnoise}"
            );
        }
    }

    let path = dir.path().join("short-gap.mkv");
    fixture(
        &path,
        &[
            "-f",
            "lavfi",
            "-i",
            "aevalsrc='0.5*cos(2*PI*2205*t)':s=44100,atrim=end_sample=40,asetnsamples=n=20,asetpts='if(eq(N,0),0,44100)'",
            "-c:a",
            "pcm_s16le",
        ],
    );
    for rnnoise in [false, true] {
        let mut pcm = Vec::new();
        let report =
            lecturejet_media::analyze_with_pcm(&path, None, rnnoise, Default::default(), |s| {
                pcm.extend_from_slice(s);
                Ok(())
            })
            .unwrap();
        assert_eq!(report.analysis.extent(), 48_022);
        assert_eq!(report.analysis.samples(), 44);
        assert_eq!(pcm.len(), 44);
        assert_eq!(&pcm[..22], &pcm[22..]);
        assert!(pcm[0].abs() > 0.001 && pcm[21].abs() > 0.001);
    }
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
fn only_selected_audio_packet_corruption_aborts_analysis() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("tracks.ts");
    fixture(
        &path,
        &[
            "-f",
            "lavfi",
            "-i",
            "testsrc2=s=96x64:r=25:d=3",
            "-f",
            "lavfi",
            "-i",
            "sine=d=1:r=48000,apad=pad_dur=2",
            "-map",
            "0:v",
            "-map",
            "1:a",
            "-map",
            "1:a",
            "-c:v",
            "libx264",
            "-c:a",
            "aac",
            "-mpegts_start_pid",
            "256",
        ],
    );
    let clean = analyze(&path, Some(1), Default::default()).unwrap();
    assert!(!clean.analysis.cuts().is_empty());
    let bytes = fs::read(&path).unwrap();
    for stream in [0, 2, 1] {
        let mut damaged = bytes.clone();
        // Mark a continuation packet (not the PES header) with the transport
        // error indicator, leaving the encoded payload and timestamps intact.
        let mut packets: Vec<_> = damaged
            .as_chunks_mut::<188>()
            .0
            .iter_mut()
            .filter(|p| {
                p[1] & 0x40 == 0 && u16::from_be_bytes([p[1], p[2]]) & 0x1fff == 256 + stream
            })
            .collect();
        let middle = packets.len() / 2;
        packets[middle][1] |= 0x80;
        fs::write(&path, damaged).unwrap();
        let probe = Command::new("ffprobe")
            .args([
                "-v",
                "error",
                "-show_entries",
                "packet=stream_index,flags",
                "-of",
                "csv=p=0",
            ])
            .arg(&path)
            .output()
            .unwrap();
        assert!(probe.status.success());
        let prefix = format!("{stream},");
        assert!(
            String::from_utf8_lossy(&probe.stdout)
                .lines()
                .any(|line| line.starts_with(&prefix) && line.contains('C')),
            "expected corrupt packet in stream {stream}"
        );
        let result = analyze(&path, Some(1), Default::default());
        if stream == 1 {
            assert!(matches!(
                result,
                Err(lecturejet_media::Error::Invalid("corrupt audio packet"))
            ));
        } else {
            let report = result.unwrap();
            assert_eq!(report.origin_pts, clean.origin_pts);
            assert_eq!(report.time_base, clean.time_base);
            assert_eq!(report.analysis, clean.analysis);
        }
    }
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
