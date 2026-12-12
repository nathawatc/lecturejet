use std::path::{Path, PathBuf};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

use lecturejet_app::{
    AnalysisJob, AudioMode, PreparedRender, PublicationDisposition, PublishMode, RenderProfile,
    Runtime, SoftwareOutput, discover_vaapi_devices,
};
use lecturejet_cli::{
    AnalysisReport, Arguments, Command, Diagnostic, OutputFormat, ProbeReport, RenderOptions,
    Report, validate_options,
};
use lecturejet_core::{CancelToken, CommitGate, SilencePolicy};
use lecturejet_ui::{Progress, ProgressMode as UiProgressMode, TerminalGuard};

fn main() {
    let _ = std::any::TypeId::of::<lecturejet_ui::ProgressMode>();
    let arguments = Arguments::parse();
    let Some(command) = arguments.command else {
        println!(
            "lecturejet render INPUT [OUTPUT] [OPTIONS]\nlecturejet analyze INPUT [OPTIONS]\nlecturejet probe INPUT [OPTIONS]\nlecturejet doctor\nlecturejet completions SHELL"
        );
        return;
    };
    let status = match command {
        Command::Completions { shell } => {
            print!("{}", lecturejet_cli::completions(shell));
            Ok(())
        }
        Command::Analyze { input, options } => analyze(&input, options),
        Command::Probe {
            input,
            options,
            check_render,
        } => probe(&input, options.format, check_render),
        Command::Doctor { .. } => doctor(),
        Command::Render {
            input,
            output,
            options,
        } => render(&input, output.as_deref(), options),
    };
    if let Err(error) = status {
        eprintln!("lecturejet: {error}");
        std::process::exit(1);
    }
}

fn cancel_token() -> CancelToken {
    let cancel = CancelToken::new();
    let requested = Arc::new(AtomicBool::new(false));
    let _ = signal_hook::flag::register(signal_hook::consts::SIGINT, Arc::clone(&requested));
    let _ = signal_hook::flag::register(signal_hook::consts::SIGTERM, Arc::clone(&requested));
    let watcher = cancel.clone();
    std::thread::spawn(move || {
        while !requested.load(Ordering::Acquire) && !watcher.is_cancelled() {
            std::thread::sleep(std::time::Duration::from_millis(25));
        }
        if requested.load(Ordering::Acquire) {
            watcher.cancel();
        }
    });
    cancel
}

fn policy(options: &lecturejet_cli::CommonOptions) -> Result<SilencePolicy, String> {
    SilencePolicy::new(
        options.analysis.threshold,
        options.analysis.min_silence,
        options.analysis.margin,
    )
    .ok_or_else(|| "invalid analysis policy".into())
}
fn render_policy(options: &RenderOptions) -> Result<SilencePolicy, String> {
    SilencePolicy::new(
        options.analysis.threshold,
        options.analysis.min_silence,
        options.analysis.margin,
    )
    .ok_or_else(|| "invalid analysis policy".into())
}
fn analyze(input: &Path, mut options: lecturejet_cli::CommonOptions) -> Result<(), String> {
    if let Some(path) = &options.config {
        let text = std::fs::read_to_string(path).map_err(|e| e.to_string())?;
        let config = lecturejet_cli::parse_config(&text)?;
        lecturejet_cli::apply_config_common(&mut options, &config);
    }
    let mut progress = Progress::new(match options.progress {
        lecturejet_cli::ProgressMode::Auto => UiProgressMode::Auto,
        lecturejet_cli::ProgressMode::Plain => UiProgressMode::Plain,
        lecturejet_cli::ProgressMode::Off => UiProgressMode::Off,
    });
    progress.phase("discovery");
    let cancel = cancel_token();
    progress.phase("analyze");
    let output = AnalysisJob::new(policy(&options)?)
        .analyze(input, AudioMode::Mono, &cancel)
        .map_err(|e| format!("analysis failed: {e:?}"))?;
    let observed = output
        .result
        .observed()
        .ok_or("analysis produced no observed audio")?;
    let report = Report {
        schema_version: 1,
        command: "analyze",
        status: "success",
        result: AnalysisReport {
            observed_samples: observed.len(),
            kept_samples: output.plan.kept_samples(),
            removed_samples: observed.len().saturating_sub(output.plan.kept_samples()),
            cuts: output.result.silences().len(),
            all_silent: output.result.all_silent(),
        },
        diagnostics: Vec::new(),
    };
    if options.format == OutputFormat::Json {
        println!(
            "{}",
            lecturejet_cli::encode_report(&report).map_err(|e| e.to_string())?
        );
    } else {
        println!(
            "observed samples: {}\nkept samples: {}\nremoved samples: {}\nsilence cuts: {}",
            report.result.observed_samples,
            report.result.kept_samples,
            report.result.removed_samples,
            report.result.cuts
        );
    }
    Ok(())
}
fn probe(input: &Path, format: OutputFormat, check_render: bool) -> Result<(), String> {
    let runtime = Runtime::initialize().map_err(|e| format!("media initialization failed: {e}"))?;
    let discovery = runtime
        .discover(input)
        .map_err(|e| format!("probe failed: {e}"))?;
    if check_render {
        let profile = RenderProfile {
            output: SoftwareOutput::Mp4H264Aac,
            audio: AudioMode::Mono,
            vaapi_device: None,
        };
        runtime
            .qualify_software(&discovery, profile)
            .map_err(|error| format!("render qualification failed: {error}"))?;
    }
    let report = Report {
        schema_version: 1,
        command: "probe",
        status: "success",
        result: ProbeReport {
            duration_nanos: discovery.duration().map(|v| v.as_nanos()),
            audio_streams: discovery.audio_streams().len(),
            video_streams: discovery.video_stream_count(),
            seekable: discovery.seekable(),
            selected_audio: discovery.selected_audio().ordinal,
            missing_plugins: discovery.missing_plugins().to_vec(),
        },
        diagnostics: Vec::new(),
    };
    if format == OutputFormat::Json {
        println!(
            "{}",
            lecturejet_cli::encode_report(&report).map_err(|e| e.to_string())?
        );
    } else {
        println!(
            "audio streams: {}\nvideo streams: {}\nseekable: {}\nmissing plugins: {}",
            report.result.audio_streams,
            report.result.video_streams,
            report.result.seekable,
            if report.result.missing_plugins.is_empty() {
                "none".into()
            } else {
                report.result.missing_plugins.join(", ")
            }
        );
    }
    Ok(())
}
fn doctor() -> Result<(), String> {
    let runtime = Runtime::initialize().map_err(|e| format!("GStreamer unavailable: {e}"))?;
    let mut checks = Vec::new();
    for name in [
        "playbin",
        "appsink",
        "audioconvert",
        "audioresample",
        "vp8enc",
        "opusenc",
        "webmmux",
        "openh264enc",
        "faac",
        "mp4mux",
    ] {
        checks.push(format!(
            "{}: {}",
            name,
            if runtime.factory_available(name) {
                "available"
            } else {
                "missing"
            }
        ));
    }
    let va_nodes = discover_vaapi_devices();
    checks.push(format!(
        "VAAPI render nodes: {}",
        if va_nodes.is_empty() {
            "none".to_owned()
        } else {
            va_nodes
                .iter()
                .map(|path| path.display().to_string())
                .collect::<Vec<_>>()
                .join(", ")
        }
    ));
    checks.push(format!(
        "VA H.264 encoder: {}",
        if runtime.factory_available("vah264enc") {
            "available"
        } else {
            "missing"
        }
    ));
    checks.push(format!(
        "VA H.265 encoder: {}",
        if runtime.factory_available("vah265enc") {
            "available"
        } else {
            "missing"
        }
    ));
    checks.push(format!(
        "RNNoise: {}",
        if runtime.factory_available("audiornnoise") {
            "available"
        } else {
            "missing"
        }
    ));
    checks.push(format!(
        "staging directory: {}",
        if std::env::temp_dir().is_dir() {
            "ready"
        } else {
            "unavailable"
        }
    ));
    println!("GStreamer doctor\n{}", checks.join("\n"));
    Ok(())
}
fn render(
    input: &Path,
    explicit_output: Option<&Path>,
    mut options: RenderOptions,
) -> Result<(), String> {
    if let Some(path) = &options.config {
        let text = std::fs::read_to_string(path).map_err(|e| e.to_string())?;
        let config = lecturejet_cli::parse_config(&text)?;
        lecturejet_cli::apply_config_render(&mut options, &config);
    }
    if !options.interactive && !options.non_interactive && lecturejet_ui::terminals_usable() {
        options.interactive = true;
    }
    if options.interactive {
        wizard(&mut options)?;
    }
    validate_options(&options)?;
    let _terminal_guard = if options.interactive {
        Some(TerminalGuard::enter().map_err(|e| format!("interactive terminal unavailable: {e}"))?)
    } else {
        None
    };
    let mut progress = Progress::new(match options.progress {
        lecturejet_cli::ProgressMode::Auto => UiProgressMode::Auto,
        lecturejet_cli::ProgressMode::Plain => UiProgressMode::Plain,
        lecturejet_cli::ProgressMode::Off => UiProgressMode::Off,
    });
    progress.phase("discovery");
    if options.interactive
        && options.in_place
        && !lecturejet_ui::confirm(&format!("Replace {} atomically?", input.display()), false)
            .map_err(|e| e.to_string())?
    {
        return Err("cancelled: in-place replacement was not confirmed".into());
    }
    let destination = if options.in_place {
        input.to_owned()
    } else {
        explicit_output
            .map(PathBuf::from)
            .unwrap_or_else(|| automatic_output(input, options.container))
    };
    if options.in_place && explicit_output.is_some() {
        return Err("--in-place cannot be combined with an output path".into());
    }
    let cancel = cancel_token();
    let audio = if options.analysis.rnnoise {
        AudioMode::DenoisedMono
    } else {
        AudioMode::Mono
    };
    progress.phase("analyze");
    let analysis = AnalysisJob::new(render_policy(&options)?)
        .analyze(input, audio, &cancel)
        .map_err(|e| format!("analysis failed: {e:?}"))?;
    let output = match options.container {
        lecturejet_cli::Container::Webm => SoftwareOutput::WebmVp8Opus,
        lecturejet_cli::Container::Mkv => SoftwareOutput::MkvH264Aac,
        lecturejet_cli::Container::Mp4 => SoftwareOutput::Mp4H264Aac,
    };
    let va_output = match (options.container, options.video_codec) {
        (lecturejet_cli::Container::Mp4, lecturejet_cli::VideoCodec::Hevc)
        | (lecturejet_cli::Container::Mkv, lecturejet_cli::VideoCodec::Hevc) => {
            Some(SoftwareOutput::VaHevcAac)
        }
        (lecturejet_cli::Container::Mp4, lecturejet_cli::VideoCodec::Auto)
        | (lecturejet_cli::Container::Mkv, lecturejet_cli::VideoCodec::Auto)
        | (_, lecturejet_cli::VideoCodec::H264) => Some(SoftwareOutput::VaH264Aac),
        _ => None,
    };
    let requested_va = options.hardware == lecturejet_cli::HardwarePolicy::Require
        || options.vaapi_device.is_some();
    let software_profile = RenderProfile {
        output,
        audio,
        vaapi_device: None,
    };
    let profile = if options.hardware == lecturejet_cli::HardwarePolicy::Off {
        software_profile
    } else if let Some(candidate_output) = va_output {
        let candidate = RenderProfile {
            output: candidate_output,
            audio,
            vaapi_device: options.vaapi_device.clone(),
        };
        match Runtime::initialize()
            .and_then(|runtime| runtime.qualify_software(&analysis.discovery, candidate))
        {
            Ok(profile) => profile,
            Err(error)
                if !requested_va
                    && options.hardware == lecturejet_cli::HardwarePolicy::Prefer
                    && options.video_codec != lecturejet_cli::VideoCodec::Hevc =>
            {
                eprintln!("lecturejet: VA route unavailable ({error}); using software fallback");
                software_profile
            }
            Err(error) => return Err(format!("VAAPI qualification failed: {error}")),
        }
    } else if requested_va {
        return Err("VAAPI is not available for the selected container/codec".into());
    } else {
        software_profile
    };
    let kept_samples = analysis.plan.kept_samples();
    let prepared = PreparedRender::from_analysis(analysis, profile)
        .map_err(|e| format!("render preparation failed: {e:?}"))?;
    let mode = if options.in_place || options.force {
        PublishMode::Replace
    } else {
        PublishMode::NoReplace
    };
    progress.dashboard("render", 0, Some(kept_samples), "starting");
    progress.phase("render");
    let outcome = prepared
        .render_and_publish_with_mode(&destination, mode, &cancel, &CommitGate::new())
        .map_err(|e| format!("render failed: {e:?}"))?;
    progress.phase("publish");
    if options.format == OutputFormat::Json {
        let report = Report {
            schema_version: 1,
            command: "render",
            status: if outcome.disposition == PublicationDisposition::PublishedDurable {
                "success"
            } else {
                "warning"
            },
            result: outcome.path.display().to_string(),
            diagnostics: if outcome.disposition == PublicationDisposition::PublishedDurable {
                Vec::new()
            } else {
                vec![Diagnostic {
                    code: "DURABILITY_UNKNOWN".into(),
                    phase: "publish".into(),
                    message: format!("publication result: {:?}", outcome.disposition),
                    remediation: Some("inspect the output before retrying".into()),
                }]
            },
        };
        println!(
            "{}",
            lecturejet_cli::encode_report(&report).map_err(|e| e.to_string())?
        );
    } else {
        println!(
            "published {} ({:?})",
            outcome.path.display(),
            outcome.disposition
        );
    }
    Ok(())
}
fn ask(prompt: &str, default: Option<&str>) -> Result<String, String> {
    lecturejet_ui::prompt_line(prompt, default).map_err(|error| error.to_string())
}

fn ask_confirm(prompt: &str, default: bool) -> Result<bool, String> {
    lecturejet_ui::confirm(prompt, default).map_err(|error| error.to_string())
}

fn wizard(options: &mut RenderOptions) -> Result<(), String> {
    eprintln!("lecturejet interactive wizard (Enter keeps the shown default)");
    let container = ask(
        "Container (mp4/mkv/webm)",
        Some(match options.container {
            lecturejet_cli::Container::Mp4 => "mp4",
            lecturejet_cli::Container::Mkv => "mkv",
            lecturejet_cli::Container::Webm => "webm",
        }),
    )?;
    options.container = match container.to_ascii_lowercase().as_str() {
        "mp4" => lecturejet_cli::Container::Mp4,
        "mkv" => lecturejet_cli::Container::Mkv,
        "webm" => lecturejet_cli::Container::Webm,
        _ => return Err("wizard: container must be mp4, mkv, or webm".into()),
    };
    let codec = ask(
        "Video codec (auto/h264/hevc/vp9)",
        Some(match options.video_codec {
            lecturejet_cli::VideoCodec::Auto => "auto",
            lecturejet_cli::VideoCodec::H264 => "h264",
            lecturejet_cli::VideoCodec::Hevc => "hevc",
            lecturejet_cli::VideoCodec::Vp9 => "vp9",
        }),
    )?;
    options.video_codec = match codec.to_ascii_lowercase().as_str() {
        "auto" => lecturejet_cli::VideoCodec::Auto,
        "h264" => lecturejet_cli::VideoCodec::H264,
        "hevc" => lecturejet_cli::VideoCodec::Hevc,
        "vp9" => lecturejet_cli::VideoCodec::Vp9,
        _ => return Err("wizard: codec must be auto, h264, hevc, or vp9".into()),
    };
    let hardware = ask(
        "Hardware (prefer/require/off)",
        Some(match options.hardware {
            lecturejet_cli::HardwarePolicy::Prefer => "prefer",
            lecturejet_cli::HardwarePolicy::Require => "require",
            lecturejet_cli::HardwarePolicy::Off => "off",
        }),
    )?;
    options.hardware = match hardware.to_ascii_lowercase().as_str() {
        "prefer" => lecturejet_cli::HardwarePolicy::Prefer,
        "require" => lecturejet_cli::HardwarePolicy::Require,
        "off" => lecturejet_cli::HardwarePolicy::Off,
        _ => return Err("wizard: hardware must be prefer, require, or off".into()),
    };
    let audio = ask(
        "Audio (mono/stereo)",
        Some(match options.audio {
            lecturejet_cli::AudioChoice::Mono => "mono",
            lecturejet_cli::AudioChoice::Stereo => "stereo",
        }),
    )?;
    options.audio = match audio.to_ascii_lowercase().as_str() {
        "mono" => lecturejet_cli::AudioChoice::Mono,
        "stereo" => lecturejet_cli::AudioChoice::Stereo,
        _ => return Err("wizard: audio must be mono or stereo".into()),
    };
    if options.audio == lecturejet_cli::AudioChoice::Stereo {
        options.analysis.rnnoise = false;
    } else {
        options.analysis.rnnoise =
            ask_confirm("Enable RNNoise denoising?", options.analysis.rnnoise)?;
    }
    if options.video_codec == lecturejet_cli::VideoCodec::Hevc
        && options.container == lecturejet_cli::Container::Mp4
    {
        let tag = ask("HEVC tag (hev1/hvc1)", Some(&options.hevc_tag))?;
        if tag != "hev1" && tag != "hvc1" {
            return Err("wizard: HEVC tag must be hev1 or hvc1".into());
        }
        options.hevc_tag = tag;
    }
    Ok(())
}

fn automatic_output(input: &Path, container: lecturejet_cli::Container) -> PathBuf {
    let extension = match container {
        lecturejet_cli::Container::Mp4 => "mp4",
        lecturejet_cli::Container::Mkv => "mkv",
        lecturejet_cli::Container::Webm => "webm",
    };
    let stem = input
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("lecture");
    input.with_file_name(format!("{stem}.out.{extension}"))
}
