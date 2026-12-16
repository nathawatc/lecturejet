use super::*;

fn parse_args(args: &[&str], terminal: bool) -> Result<Job, Error> {
    let argv = std::iter::once("lecturejet")
        .chain(args.iter().copied())
        .map(OsString::from)
        .collect();
    parse_from(argv, terminal, io::sink()).map(Option::unwrap)
}

fn render(args: &[&str]) -> Render {
    let Command::Render(r) = parse_args(args, false).unwrap().command else {
        panic!()
    };
    r
}

#[test]
fn clap_fast_paths() {
    Cli::command().debug_assert();
    for (flag, kind) in [
        ("--help", ClapKind::DisplayHelp),
        ("--version", ClapKind::DisplayVersion),
    ] {
        let err = Cli::try_parse_from(["lecturejet", "--config", "missing", flag])
            .err()
            .unwrap();
        assert_eq!(err.kind(), kind);
    }
    let mut out = Vec::new();
    let args = ["lecturejet", "--config", "missing", "completions", "bash"].map(OsString::from);
    assert!(parse_from(args.into(), true, &mut out).unwrap().is_none());
    assert!(String::from_utf8(out).unwrap().contains("lecturejet"));
}

#[test]
fn gate0_analyze_is_silent_and_preserves_defaults() {
    let job = parse_args(&["analyze", "lecture.mp4", "--dump-cuts"], true).unwrap();
    assert!(!job.json);
    assert_eq!(job.progress, Progress::Auto);
    let Command::Analyze {
        analysis,
        dump_cuts,
        ..
    } = job.command
    else {
        panic!()
    };
    assert!(dump_cuts);
    assert!(!analysis.rnnoise);
    assert_eq!(analysis.audio_stream, None);
    assert_eq!(analysis.policy, SilencePolicy::default());
}

#[test]
fn cli_overrides_config_before_validation_and_prompting() {
    let file = tempfile::NamedTempFile::new().unwrap();
    std::fs::write(file.path(), "version=1\njson=true\nprogress='plain'\naudio-stream=3\nthreshold=-40\nmin-silence=600\nmargin=200\nrnnoise=true\ncontainer='mkv'\nvideo-codec='vp9'\nhardware='off'").unwrap();
    let config = file.path().to_str().unwrap();
    let job = parse_args(
        &[
            "render",
            "a.mov",
            "--interactive",
            "--config",
            config,
            "--threshold",
            "-41.5",
            "--json=false",
            "--rnnoise=false",
            "--video-codec",
            "h264",
        ],
        true,
    )
    .unwrap();
    assert!(!job.json);
    assert_eq!(job.progress, Progress::Plain);
    let Command::Render(r) = job.command else {
        panic!()
    };
    assert_eq!(r.output, PathBuf::from("a.out.mkv"));
    assert_eq!(
        r.analysis.policy,
        SilencePolicy::new(-41.5, 600, 200).unwrap()
    );
    assert!(!r.analysis.rnnoise);
    assert_eq!(r.analysis.audio_stream, Some(3));
    let job = parse_args(
        &[
            "--config",
            config,
            "probe",
            "x",
            "--audio-stream",
            "0",
            "--progress",
            "off",
        ],
        true,
    )
    .unwrap();
    assert!(job.json);
    assert_eq!(job.progress, Progress::Off);
    assert!(matches!(
        job.command,
        Command::Probe {
            audio_stream: Some(0),
            ..
        }
    ));
    let err = parse_args(&["--config", config, "render", "x", "x.webm"], false).unwrap_err();
    assert!(err.json && err.message.contains("suffix"));
}

#[test]
fn contextual_defaults_and_explicit_choices() {
    let r = render(&["render", "dir/a.b.avi"]);
    assert_eq!(r.output, PathBuf::from("dir/a.b.out.mp4"));
    assert_eq!((r.video_codec, r.hardware), (Codec::Auto, Hardware::Prefer));
    let r = render(&["render", "a.mov", "--video-codec", "vp9", "--rnnoise"]);
    assert_eq!(r.output, PathBuf::from("a.out.webm"));
    assert_eq!(r.hardware, Hardware::Off);
    assert!(r.analysis.rnnoise);
    let r = render(&["render", "a.MKV", "--in-place", "--video-codec", "hevc"]);
    assert_eq!(r.input, r.output);
    assert_eq!(r.container, Container::Mkv);
    assert_eq!(r.hardware, Hardware::Require);
    assert!(r.in_place && !r.force);
    let r = render(&[
        "render",
        "a",
        "b.mp4",
        "--video-codec",
        "hevc",
        "--hevc-tag",
        "hvc1",
        "--vaapi-device",
        "/dev/dri/renderD129",
    ]);
    assert_eq!(r.hevc_tag, Some(HevcTag::Hvc1));
    assert_eq!(r.vaapi_device, Some(PathBuf::from("/dev/dri/renderD129")));
}

#[test]
fn rejects_invalid_combinations() {
    for args in [
        "render a a.mp4 --in-place",
        "render a.mp4 --force --in-place",
        "render a.mp4 a.mp4 --force",
        "render a.mov --in-place",
        "render a.mkv --in-place --container mp4",
        "render a b.wav",
        "render a b.webm --video-codec h264",
        "render a b.mp4 --video-codec vp8",
        "render a b.webm --hardware require",
        "render a b.webm --vaapi-device gpu",
        "render a --video-codec hevc --hardware off",
        "render a --hardware off --vaapi-device gpu",
        "render a b.mkv --hevc-tag hev1",
        "render a --video-codec h264 --hevc-tag hvc1",
        "analyze a --threshold NaN",
        "analyze a --threshold -121",
        "analyze a --margin 604800001",
        "analyze a --interactive",
        "render a --interactive --non-interactive",
    ] {
        let args: Vec<_> = args.split_whitespace().collect();
        assert_eq!(
            parse_args(&args, false).unwrap_err().kind,
            ErrorKind::Usage,
            "{args:?}"
        );
    }
}

#[test]
fn interactive_skips_deterministic_choices_and_rejects_invalid_policy_first() {
    let job = parse_args(
        &[
            "render",
            "a",
            "--interactive",
            "--video-codec",
            "vp8",
            "--rnnoise=false",
        ],
        true,
    )
    .unwrap();
    let Command::Render(r) = job.command else {
        panic!()
    };
    assert_eq!(r.container, Container::Webm);
    assert_eq!(r.hardware, Hardware::Off);
    let err = parse_args(&["render", "a", "--threshold", "1"], true).unwrap_err();
    assert_eq!(err.kind, ErrorKind::Usage);
}

#[test]
fn never_prompt_in_json_or_noninteractive_mode() {
    parse_args(&["render", "a", "--json"], true).unwrap();
    parse_args(&["render", "a", "--non-interactive"], true).unwrap();
    for args in [
        ["render", "a", "--json", "--interactive"],
        ["analyze", "a", "--json", "--unknown"],
    ] {
        let err = parse_args(&args, true).unwrap_err();
        let value: serde_json::Value = serde_json::from_str(&err.to_string()).unwrap();
        assert_eq!(value["schema_version"], 1);
        assert_eq!(value["error"], "usage");
        assert_eq!(value["exit_code"], 2);
    }
}
