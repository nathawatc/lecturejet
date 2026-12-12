use std::path::{Path, PathBuf};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

use lecturejet_app::{
    AnalysisJob, AudioMode, PreparedRender, PublicationDisposition, PublishMode, RenderProfile,
    Runtime, SoftwareOutput,
};
use lecturejet_cli::{
    AnalysisReport, Arguments, Command, Diagnostic, OutputFormat, ProbeReport, RenderOptions,
    Report, validate_options,
};
use lecturejet_core::{CancelToken, CommitGate, SilencePolicy};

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
        Command::Probe { input, options, .. } => probe(&input, options.format),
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
fn analyze(input: &Path, options: lecturejet_cli::CommonOptions) -> Result<(), String> {
    if let Some(path) = &options.config {
        let text = std::fs::read_to_string(path).map_err(|e| e.to_string())?;
        lecturejet_cli::parse_config(&text)?;
    }
    let cancel = cancel_token();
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
fn probe(input: &Path, format: OutputFormat) -> Result<(), String> {
    let runtime = Runtime::initialize().map_err(|e| format!("media initialization failed: {e}"))?;
    let discovery = runtime
        .discover(input)
        .map_err(|e| format!("probe failed: {e}"))?;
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
    println!("GStreamer doctor\n{}", checks.join("\n"));
    Ok(())
}
fn render(
    input: &Path,
    explicit_output: Option<&Path>,
    options: RenderOptions,
) -> Result<(), String> {
    validate_options(&options)?;
    if let Some(path) = &options.config {
        let text = std::fs::read_to_string(path).map_err(|e| e.to_string())?;
        lecturejet_cli::parse_config(&text)?;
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
    let analysis = AnalysisJob::new(render_policy(&options)?)
        .analyze(input, audio, &cancel)
        .map_err(|e| format!("analysis failed: {e:?}"))?;
    let output = match options.container {
        lecturejet_cli::Container::Webm => SoftwareOutput::WebmVp8Opus,
        lecturejet_cli::Container::Mkv => SoftwareOutput::MkvH264Aac,
        lecturejet_cli::Container::Mp4 => SoftwareOutput::Mp4H264Aac,
    };
    let profile = RenderProfile { output, audio };
    if options.hardware == lecturejet_cli::HardwarePolicy::Require || options.vaapi_device.is_some()
    {
        return Err("the requested VAAPI route is not available in this build; use --hardware off or prefer".into());
    }
    let prepared = PreparedRender::prepare(input, &analysis.plan, profile)
        .map_err(|e| format!("render preparation failed: {e:?}"))?;
    let mode = if options.in_place || options.force {
        PublishMode::Replace
    } else {
        PublishMode::NoReplace
    };
    let outcome = prepared
        .render_and_publish_with_mode(&destination, mode, &cancel, &CommitGate::new())
        .map_err(|e| format!("render failed: {e:?}"))?;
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
