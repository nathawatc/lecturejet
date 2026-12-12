use std::path::Path;
use std::process::{Command, Output};

fn lecturejet(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_lecturejet"))
        .args(args)
        .output()
        .expect("lecturejet binary should execute")
}

fn write_wav(path: &Path) {
    let frames: u32 = 48_000;
    let data_bytes = frames * 2;
    let mut bytes = Vec::with_capacity(44 + data_bytes as usize);
    bytes.extend_from_slice(b"RIFF");
    bytes.extend_from_slice(&(36 + data_bytes).to_le_bytes());
    bytes.extend_from_slice(b"WAVEfmt ");
    bytes.extend_from_slice(&16u32.to_le_bytes());
    bytes.extend_from_slice(&1u16.to_le_bytes());
    bytes.extend_from_slice(&1u16.to_le_bytes());
    bytes.extend_from_slice(&48_000u32.to_le_bytes());
    bytes.extend_from_slice(&96_000u32.to_le_bytes());
    bytes.extend_from_slice(&2u16.to_le_bytes());
    bytes.extend_from_slice(&16u16.to_le_bytes());
    bytes.extend_from_slice(b"data");
    bytes.extend_from_slice(&data_bytes.to_le_bytes());
    for _ in 0..frames {
        bytes.extend_from_slice(&4000i16.to_le_bytes());
    }
    std::fs::write(path, bytes).unwrap();
}

#[test]
fn help_version_and_completions_exit_zero() {
    for args in [
        &["--help"][..],
        &["--version"][..],
        &["completions", "bash"][..],
    ] {
        let out = lecturejet(args);
        assert_eq!(out.status.code(), Some(0), "args={args:?}");
        assert!(!out.stdout.is_empty(), "args={args:?}");
    }
}

#[test]
fn usage_and_config_errors_exit_two() {
    let cases: &[&[&str]] = &[
        &[
            "render",
            "--non-interactive",
            "--in-place",
            "--force",
            "a.mp4",
        ],
        &[
            "render",
            "--non-interactive",
            "--in-place",
            "a.mp4",
            "b.mp4",
        ],
        &[
            "render",
            "--non-interactive",
            "a.mp4",
            "b.mkv",
            "--container",
            "mp4",
        ],
        &[
            "render",
            "--non-interactive",
            "a.mp4",
            "--video-codec",
            "hevc",
            "--hardware",
            "off",
        ],
        &[
            "analyze",
            "a.mp4",
            "--config",
            "/nonexistent/lecturejet.toml",
        ],
        &[
            "doctor",
            "--hardware",
            "off",
            "--vaapi-device",
            "/dev/dri/renderD128",
        ],
    ];
    for args in cases {
        let out = lecturejet(args);
        assert_eq!(
            out.status.code(),
            Some(2),
            "expected exit 2 for {args:?}, stderr={}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
}

#[test]
fn workflow_errors_exit_one() {
    let missing_analyze = lecturejet(&["analyze", "/nonexistent/lecturejet-missing.wav"]);
    assert_eq!(missing_analyze.status.code(), Some(1));

    let missing_dir = lecturejet(&["doctor", "--output-dir", "/nonexistent/lecturejet-dir"]);
    assert_eq!(missing_dir.status.code(), Some(1));
}

#[test]
fn analyze_json_writes_only_json_to_stdout() {
    let root = std::env::temp_dir().join(format!("lecturejet-cli-test-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    let wav = root.join("tone.wav");
    write_wav(&wav);

    let out = lecturejet(&["analyze", wav.to_str().unwrap(), "--format", "json"]);
    assert_eq!(
        out.status.code(),
        Some(0),
        "stderr={}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8(out.stdout).unwrap();
    assert!(
        stdout.starts_with("{\"schema_version\":1,\"command\":\"analyze\",\"status\":\"success\"")
    );
    assert_eq!(stdout.lines().count(), 1);
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn doctor_probes_writable_output_dir_without_leaving_files() {
    let root = std::env::temp_dir().join(format!("lecturejet-cli-doc-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();

    let out = lecturejet(&[
        "doctor",
        "--container",
        "webm",
        "--hardware",
        "off",
        "--output-dir",
        root.to_str().unwrap(),
        "--format",
        "json",
    ]);
    assert_eq!(
        out.status.code(),
        Some(0),
        "stderr={}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(std::fs::read_dir(&root).unwrap().count(), 0);
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn probe_accepts_relative_path_and_check_render_rejects_audio_only() {
    let root = std::env::temp_dir().join(format!("lecturejet-cli-probe-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    let wav = root.join("tone.wav");
    write_wav(&wav);

    let out = Command::new(env!("CARGO_BIN_EXE_lecturejet"))
        .current_dir(&root)
        .args(["probe", "tone.wav", "--format", "json"])
        .output()
        .expect("lecturejet binary should execute");
    assert_eq!(
        out.status.code(),
        Some(0),
        "stderr={}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8(out.stdout).unwrap();
    assert!(
        stdout.starts_with("{\"schema_version\":1,\"command\":\"probe\",\"status\":\"success\"")
    );

    let check = Command::new(env!("CARGO_BIN_EXE_lecturejet"))
        .current_dir(&root)
        .args(["probe", "tone.wav", "--check-render"])
        .output()
        .expect("lecturejet binary should execute");
    assert_eq!(check.status.code(), Some(1));
    let _ = std::fs::remove_dir_all(root);
}
