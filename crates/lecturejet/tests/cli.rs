use serde_json::Value;
use std::{
    fs,
    path::Path,
    process::{Command, Output, Stdio},
};
use tempfile::tempdir;

fn run(dir: &Path, args: &[&str], code: i32) -> Output {
    let output = Command::new(env!("CARGO_BIN_EXE_lecturejet"))
        .current_dir(dir)
        .stdin(Stdio::piped())
        .args(args)
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(code), "{args:?}: {output:?}");
    output
}

fn json(bytes: &[u8]) -> Value {
    let value: Value = serde_json::from_slice(bytes)
        .unwrap_or_else(|e| panic!("{e}: {}", String::from_utf8_lossy(bytes)));
    assert_eq!(value["schema_version"], 1, "{value}");
    value
}

fn fixture(dir: &Path) {
    // A 600 ms pause between two 200 ms tones, exactly 48,000 mono samples.
    let output = Command::new("ffmpeg")
        .current_dir(dir)
        .args([
            "-nostdin",
            "-v",
            "error",
            "-f",
            "lavfi",
            "-i",
            "aevalsrc=if(between(n\\,9600\\,38399)\\,0\\,0.5*sin(2*PI*440*t)):s=48000:d=1",
            "-c:a",
            "pcm_s16le",
            "lecture.wav",
        ])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
}

#[test]
fn help_version_and_completions_bypass_missing_config() {
    let dir = tempdir().unwrap();
    for (args, expected) in [
        (&["--help"][..], "analyze"),
        (&["render", "--help"], "--video-codec"),
        (&["analyze", "--help"], "--dump-cuts"),
        (&["--version"], "lecturejet"),
        (&["completions", "bash"], "lecturejet"),
    ] {
        let mut command = vec!["--config", "missing.toml"];
        command.extend_from_slice(args);
        let output = run(dir.path(), &command, 0);
        assert!(output.stderr.is_empty(), "{output:?}");
        assert!(
            String::from_utf8_lossy(&output.stdout).contains(expected),
            "{output:?}"
        );
    }
}

#[test]
fn analyze_json_respects_config_and_explicit_overrides() {
    let dir = tempdir().unwrap();
    fixture(dir.path());
    fs::write(
        dir.path().join("options.toml"),
        "version = 1\njson = true\nmin-silence = 700\n",
    )
    .unwrap();
    for (extra, expected_cuts) in [(&[][..], 0), (&["--min-silence", "450"], 1)] {
        let mut args = vec!["analyze", "lecture.wav", "--config", "options.toml"];
        args.extend_from_slice(extra);
        let output = run(dir.path(), &args, 0);
        assert!(output.stderr.is_empty(), "{output:?}");
        let report = json(&output.stdout);
        assert_eq!(report["samples"], 48_000);
        assert_eq!(report["cuts"], expected_cuts);
    }
}

#[test]
fn json_errors_are_single_stderr_documents() {
    let dir = tempdir().unwrap();
    fs::write(dir.path().join("bad.toml"), "version=1\nunknown=true\n").unwrap();
    for (args, code) in [
        (&["--json", "analyze", "missing.wav", "--unknown"][..], 2),
        (&["doctor", "--json", "--config", "bad.toml"], 2),
        (&["render", "missing.mp4", "--interactive", "--json"], 2),
        (&["analyze", "missing.wav", "--json"], 1),
    ] {
        let output = run(dir.path(), args, code);
        assert!(output.stdout.is_empty(), "{output:?}");
        let error = json(&output.stderr);
        assert!(error.get("error").is_some_and(|e| !e.is_null()), "{error}");
    }
}

#[test]
fn piped_render_skips_wizard_unless_explicitly_requested() {
    let dir = tempdir().unwrap();
    let output = run(
        dir.path(),
        &["render", "missing.mp4", "--hardware", "off"],
        1,
    );
    assert!(output.stdout.is_empty());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        !stderr.contains("Container:") && !stderr.contains("\x1b["),
        "{stderr}"
    );
    let output = run(dir.path(), &["render", "missing.mp4", "--interactive"], 2);
    assert!(output.stdout.is_empty());
    assert!(String::from_utf8_lossy(&output.stderr).contains("--interactive"));
}

#[cfg(target_os = "linux")]
#[test]
fn interrupted_wizard_restores_the_terminal_before_processing() {
    use rustix::{
        fs::{OFlags, fcntl_setfl},
        process::{Pid, Signal, kill_process},
        pty::{OpenptFlags, ioctl_tiocgptpeer, openpt, unlockpt},
        termios::{LocalModes, tcgetattr},
    };
    use std::{
        io::{Read, Write},
        thread,
        time::{Duration, Instant},
    };

    #[derive(Debug)]
    enum Interrupt {
        Key(u8),
        Signal(Signal),
    }
    for interrupt in [
        Interrupt::Key(3),
        Interrupt::Key(27),
        Interrupt::Signal(Signal::INT),
        Interrupt::Signal(Signal::TERM),
    ] {
        let dir = tempdir().unwrap();
        let flags = OpenptFlags::RDWR | OpenptFlags::NOCTTY | OpenptFlags::CLOEXEC;
        let mut master = fs::File::from(openpt(flags).unwrap());
        unlockpt(&master).unwrap();
        let slave = fs::File::from(ioctl_tiocgptpeer(&master, flags).unwrap());
        let modes = || tcgetattr(&slave).unwrap().local_modes;
        let original = modes();
        let mut child = Command::new(env!("CARGO_BIN_EXE_lecturejet"))
            .current_dir(dir.path())
            .args([
                "render",
                "missing.mp4",
                "--interactive",
                "--hardware",
                "off",
            ])
            .stdin(slave.try_clone().unwrap())
            .stdout(slave.try_clone().unwrap())
            .stderr(slave.try_clone().unwrap())
            .spawn()
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut sent = false;
        let status = loop {
            if let Some(status) = child.try_wait().unwrap() {
                break status;
            }
            if Instant::now() >= deadline {
                let _ = child.kill();
                let _ = child.wait();
                panic!("wizard blocked: {interrupt:?}");
            }
            if !sent && !modes().contains(LocalModes::ICANON) {
                match interrupt {
                    Interrupt::Signal(sig) => {
                        kill_process(Pid::from_raw(child.id() as i32).unwrap(), sig).unwrap()
                    }
                    Interrupt::Key(key) => master.write_all(&[key]).unwrap(),
                }
                sent = true;
            }
            thread::sleep(Duration::from_millis(5));
        };
        assert_eq!(modes(), original);
        fcntl_setfl(&master, OFlags::NONBLOCK).unwrap();
        let mut bytes = Vec::new();
        let err = master.read_to_end(&mut bytes).unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::WouldBlock);
        let text = String::from_utf8_lossy(&bytes);
        assert_eq!(status.code(), Some(130), "{text}");
        let (_, after_hide) = text.rsplit_once("\x1b[?25l").unwrap();
        assert!(after_hide.contains("\x1b[?25h"), "{text}");
        assert!(text.contains("cancelled"), "{text}");
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 0);
    }
}

#[cfg(target_os = "linux")]
#[test]
fn render_stdout_failure_reports_committed_output() {
    let dir = tempdir().unwrap();
    let fixture = Command::new("ffmpeg")
        .current_dir(dir.path())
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
            "sine=sample_rate=48000:duration=1",
            "-c:v",
            "ffv1",
            "-c:a",
            "pcm_s16le",
            "input.mkv",
        ])
        .output()
        .unwrap();
    assert!(fixture.status.success(), "{fixture:?}");

    let full = || {
        Stdio::from(
            fs::OpenOptions::new()
                .write(true)
                .open("/dev/full")
                .unwrap(),
        )
    };
    for as_json in [false, true] {
        let (reader, writer) = std::io::pipe().unwrap();
        drop(reader);
        for (name, stdout, stderr) in [
            ("full", full(), Stdio::piped()),
            ("pipe", Stdio::from(writer), Stdio::piped()),
            ("both", full(), full()),
        ] {
            let dest = format!("{name}-{as_json}.mkv");
            let mut cmd = Command::new(env!("CARGO_BIN_EXE_lecturejet"));
            cmd.current_dir(dir.path())
                .args([
                    "render",
                    "input.mkv",
                    &dest,
                    "--hardware",
                    "off",
                    "--progress",
                    "off",
                ])
                .stdout(stdout)
                .stderr(stderr);
            if as_json {
                cmd.arg("--json");
            }
            let output = cmd.output().unwrap();
            assert_eq!(output.status.code(), Some(3), "{dest}: {output:?}");
            assert!(dir.path().join(&dest).metadata().unwrap().len() > 0);
            if name == "both" {
                continue;
            }
            let message = if as_json {
                let diagnostic = json(&output.stderr);
                assert_eq!(diagnostic["exit_code"], 3);
                assert_eq!(diagnostic["committed"], true);
                assert_eq!(diagnostic["output"], dest);
                diagnostic["message"].as_str().unwrap().to_owned()
            } else {
                String::from_utf8(output.stderr).unwrap()
            };
            assert!(
                message.contains("committed")
                    && message.contains("stdout")
                    && message.contains(&dest),
                "{message}"
            );
        }
    }
}

#[test]
fn piped_analysis_keeps_gate0_text_separate_from_progress() {
    let dir = tempdir().unwrap();
    fixture(dir.path());
    for mode in ["auto", "plain", "off"] {
        let output = run(
            dir.path(),
            &["analyze", "lecture.wav", "--dump-cuts", "--progress", mode],
            0,
        );
        let text = std::str::from_utf8(&output.stdout).unwrap();
        let mut lines = text.lines();
        let summary = lines.next().unwrap();
        assert!(
            summary.split_whitespace().all(|field| field.contains('=')),
            "{summary}"
        );
        assert!(
            summary
                .split_whitespace()
                .any(|field| field == "samples=48000")
        );
        assert!(summary.split_whitespace().any(|field| field == "cuts=1"));
        assert_eq!(lines.next(), Some("cut 16800 31200"));
        assert_eq!(lines.next(), None);
        if mode == "plain" {
            let stderr = String::from_utf8(output.stderr).unwrap();
            assert!(
                stderr.contains("analyze") && stderr.contains("cuts="),
                "{stderr}"
            );
            assert!(!stderr.contains(['\x1b', '%']), "{stderr}");
        } else {
            assert!(output.stderr.is_empty(), "{output:?}");
        }
    }
}
