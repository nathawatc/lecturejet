use std::path::{Path, PathBuf};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

use lecturejet_app::{
    AnalysisJob, AnalyzeError, AudioMode, MediaError, PreparedRender, ProgressSink,
    PublicationDisposition, PublicationError, PublishMode, RenderError, RenderProfile, Runtime,
    SoftwareOutput, discover_vaapi_devices, preflight_destination, same_file_identity,
};
use lecturejet_cli::{
    AnalysisReport, Arguments, Command, Diagnostic, DoctorOptions, OutputFormat, ProbeReport,
    Report, ResolvedAnalysis, ResolvedRender,
};
use lecturejet_core::{CancelToken, CommitGate, SilencePolicy};
use lecturejet_ui::{Progress, ProgressMode as UiProgressMode, TerminalGuard};

struct CliError {
    code: i32,
    message: String,
}

impl CliError {
    fn workflow(message: impl Into<String>) -> Self {
        Self {
            code: 1,
            message: message.into(),
        }
    }
    fn cancelled(message: impl Into<String>) -> Self {
        Self {
            code: 130,
            message: message.into(),
        }
    }
}

impl From<String> for CliError {
    fn from(message: String) -> Self {
        Self::workflow(message)
    }
}

impl From<&str> for CliError {
    fn from(message: &str) -> Self {
        Self::workflow(message)
    }
}

fn map_analyze_error(error: AnalyzeError) -> CliError {
    if matches!(error, AnalyzeError::Media(MediaError::Cancelled)) {
        CliError::cancelled("cancelled")
    } else {
        CliError::workflow(format!("analysis failed: {error:?}"))
    }
}

fn map_render_error(error: RenderError) -> CliError {
    if matches!(
        error,
        RenderError::Media(MediaError::Cancelled)
            | RenderError::Publication(PublicationError::Cancelled)
    ) {
        CliError::cancelled("cancelled")
    } else {
        CliError::workflow(format!("render failed: {error:?}"))
    }
}

fn main() {
    let arguments = Arguments::parse();
    let Some(command) = arguments.command else {
        print!("{}", lecturejet_cli::root_help());
        return;
    };
    let status: Result<i32, CliError> = match command {
        Command::Completions { shell } => {
            print!("{}", lecturejet_cli::completions(shell));
            Ok(0)
        }
        Command::Analyze { input, options } => analyze(&input, options).map(|()| 0),
        Command::Probe {
            input,
            options,
            check_render,
        } => probe(&input, options.output.format, check_render)
            .map(|()| 0)
            .map_err(CliError::from),
        Command::Doctor { options } => doctor(options).map(|()| 0).map_err(CliError::from),
        Command::Render {
            input,
            output,
            options,
        } => render(&input, output.as_deref(), options),
    };
    match status {
        Ok(0) => {}
        Ok(code) => std::process::exit(code),
        Err(error) => {
            eprintln!("lecturejet: {}", error.message);
            std::process::exit(error.code);
        }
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

struct WorkflowProgress<'a> {
    progress: &'a mut Progress,
    analyze_total: Option<u64>,
    render_total: Option<u64>,
    render_workflow: bool,
}

impl<'a> WorkflowProgress<'a> {
    fn for_analyze(progress: &'a mut Progress) -> Self {
        Self {
            progress,
            analyze_total: None,
            render_total: None,
            render_workflow: false,
        }
    }

    fn for_render(progress: &'a mut Progress) -> Self {
        Self {
            progress,
            analyze_total: None,
            render_total: None,
            render_workflow: true,
        }
    }

    fn set_render_total(&mut self, total_samples: u64) {
        self.render_total = (total_samples > 0).then_some(total_samples);
    }
}

impl ProgressSink for WorkflowProgress<'_> {
    fn discovery_duration(&mut self, total_samples: Option<u64>) {
        self.analyze_total = total_samples.filter(|total| *total > 0);
        self.progress.phase("analyze");
    }

    fn audio_samples(&mut self, decoded_samples: u64) {
        let osc = self.analyze_total.map(|total| {
            let ratio = (decoded_samples as f64 / total as f64).clamp(0.0, 1.0);
            if self.render_workflow {
                (ratio * 20.0) as u8
            } else {
                (ratio * 99.0) as u8
            }
        });
        let secs = decoded_samples as f64 / lecturejet_core::SAMPLE_RATE as f64;
        self.progress.dashboard_with_osc(
            "analyze",
            decoded_samples,
            self.analyze_total,
            &format!("{secs:.1}s"),
            osc,
        );
    }

    fn render_progress(&mut self, source_samples: u64, _kept_samples: u64, video_frames: u64) {
        let osc = self.render_total.map(|total| {
            let ratio = (source_samples as f64 / total as f64).clamp(0.0, 1.0);
            (20.0 + ratio * 79.0).min(99.0) as u8
        });
        self.progress.dashboard_with_osc(
            "render",
            source_samples,
            self.render_total,
            &format!("{video_frames} frames"),
            osc,
        );
    }
}

fn ui_progress_mode(
    progress: lecturejet_cli::ProgressMode,
    format: OutputFormat,
) -> UiProgressMode {
    if format == OutputFormat::Json && progress == lecturejet_cli::ProgressMode::Auto {
        return UiProgressMode::Off;
    }
    match progress {
        lecturejet_cli::ProgressMode::Auto => UiProgressMode::Auto,
        lecturejet_cli::ProgressMode::Plain => UiProgressMode::Plain,
        lecturejet_cli::ProgressMode::Off => UiProgressMode::Off,
    }
}

fn policy(options: ResolvedAnalysis) -> Result<SilencePolicy, String> {
    SilencePolicy::new(options.threshold, options.min_silence, options.margin)
        .ok_or_else(|| "invalid analysis policy".into())
}
fn analyze(input: &Path, options: lecturejet_cli::CommonOptions) -> Result<(), CliError> {
    let config = options
        .config
        .as_deref()
        .map(|path| {
            std::fs::read_to_string(path)
                .map_err(|error| error.to_string())
                .and_then(|text| lecturejet_cli::parse_config(&text))
        })
        .transpose()?;
    let options = lecturejet_cli::resolve_common(options, config.as_ref());
    let mut progress = Progress::new(ui_progress_mode(options.progress, options.format));
    progress.phase("discovery");
    let cancel = cancel_token();
    let audio = if options.analysis.rnnoise {
        AudioMode::DenoisedMono
    } else {
        AudioMode::Mono
    };
    let output = {
        let mut sink = WorkflowProgress::for_analyze(&mut progress);
        AnalysisJob::new(policy(options.analysis)?)
            .analyze_with_progress(input, audio, &cancel, Some(&mut sink))
            .map_err(map_analyze_error)?
    };
    progress.finish();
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
fn doctor(options: DoctorOptions) -> Result<(), String> {
    let config = options
        .config
        .as_deref()
        .map(|path| {
            std::fs::read_to_string(path)
                .map_err(|error| error.to_string())
                .and_then(|text| lecturejet_cli::parse_config(&text))
        })
        .transpose()?;
    let (profile, format) = lecturejet_cli::resolve_doctor(options.clone(), config.as_ref())?;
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
        "vah264enc",
        "vah265enc",
        "audiornnoise",
    ] {
        checks.push(format!(
            "{name}: {}",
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
    if let Some(device) = profile.vaapi_device
        && !va_nodes.iter().any(|candidate| candidate == &device)
    {
        return Err(format!(
            "VAAPI device is not an available render node: {}",
            device.display()
        ));
    }
    if let Some(output_dir) = options.output_dir {
        if !output_dir.is_dir() {
            return Err(format!(
                "doctor output directory is not a directory: {}",
                output_dir.display()
            ));
        }
        checks.push(format!(
            "output directory: ready ({})",
            output_dir.display()
        ));
    }
    checks.push(format!("selected container: {:?}", profile.container));
    checks.push(format!("selected video codec: {:?}", profile.video_codec));
    checks.push(format!("selected hardware policy: {:?}", profile.hardware));
    if format == OutputFormat::Json {
        let report = Report {
            schema_version: 1,
            command: "doctor",
            status: "success",
            result: checks,
            diagnostics: Vec::new(),
        };
        println!(
            "{}",
            lecturejet_cli::encode_report(&report).map_err(|e| e.to_string())?
        );
    } else {
        println!("GStreamer doctor\n{}", checks.join("\n"));
    }
    Ok(())
}
fn render(
    input: &Path,
    explicit_output: Option<&Path>,
    options: lecturejet_cli::RenderOptions,
) -> Result<i32, CliError> {
    let config = options
        .config
        .as_deref()
        .map(|path| {
            std::fs::read_to_string(path)
                .map_err(|error| error.to_string())
                .and_then(|text| lecturejet_cli::parse_config(&text))
        })
        .transpose()?;
    let mut options =
        lecturejet_cli::resolve_render_for_output(options, config.as_ref(), explicit_output)?;
    if options.in_place && explicit_output.is_some() {
        return Err("--in-place cannot be combined with an output path".into());
    }
    if !options.interactive && !options.non_interactive && lecturejet_ui::terminals_usable() {
        options.interactive = true;
    }
    if options.interactive {
        wizard(&mut options)?;
        lecturejet_cli::validate_options(&options)?;
    }

    let _terminal_guard = if options.interactive {
        Some(TerminalGuard::enter().map_err(|e| format!("interactive terminal unavailable: {e}"))?)
    } else {
        None
    };
    let mut progress = Progress::new(ui_progress_mode(options.progress, options.format));
    progress.phase("discovery");
    if options.interactive
        && options.in_place
        && !lecturejet_ui::confirm(&format!("Replace {} atomically?", input.display()), false)
            .map_err(|e| e.to_string())?
    {
        return Err(CliError::cancelled(
            "cancelled: in-place replacement was not confirmed",
        ));
    }
    let destination = if options.in_place {
        input.to_owned()
    } else {
        explicit_output
            .map(PathBuf::from)
            .unwrap_or_else(|| automatic_output(input, options.container))
    };
    let mode = if options.in_place || options.force {
        PublishMode::Replace
    } else {
        PublishMode::NoReplace
    };
    if !options.in_place
        && same_file_identity(input, &destination).map_err(|e| format!("preflight failed: {e}"))?
    {
        return Err(
            "output refers to the input file; use --in-place to replace the source file".into(),
        );
    }
    preflight_destination(&destination, mode).map_err(|e| format!("preflight failed: {e}"))?;
    let cancel = cancel_token();
    let audio = if options.analysis.rnnoise {
        AudioMode::DenoisedMono
    } else {
        AudioMode::Mono
    };
    let analysis = {
        let mut sink = WorkflowProgress::for_render(&mut progress);
        AnalysisJob::new(policy(options.analysis)?)
            .analyze_with_progress(input, audio, &cancel, Some(&mut sink))
            .map_err(map_analyze_error)?
    };
    if analysis.discovery.video_stream_count() == 0 {
        return Err("input has no video stream".into());
    }
    let output = match options.container {
        lecturejet_cli::Container::Webm => SoftwareOutput::WebmVp8Opus,
        lecturejet_cli::Container::Mkv => SoftwareOutput::MkvH264Aac,
        lecturejet_cli::Container::Mp4 => SoftwareOutput::Mp4H264Aac,
    };
    let va_candidates: &[SoftwareOutput] = match (options.container, options.video_codec) {
        (lecturejet_cli::Container::Mp4, lecturejet_cli::VideoCodec::Hevc) => {
            &[SoftwareOutput::VaHevcAac]
        }
        (lecturejet_cli::Container::Mkv, lecturejet_cli::VideoCodec::Hevc) => {
            &[SoftwareOutput::VaMkvHevcAac]
        }
        (lecturejet_cli::Container::Mp4, lecturejet_cli::VideoCodec::Auto) => {
            &[SoftwareOutput::VaHevcAac, SoftwareOutput::VaH264Aac]
        }
        (lecturejet_cli::Container::Mkv, lecturejet_cli::VideoCodec::Auto) => {
            &[SoftwareOutput::VaMkvHevcAac, SoftwareOutput::VaMkvH264Aac]
        }
        (lecturejet_cli::Container::Mp4, lecturejet_cli::VideoCodec::H264) => {
            &[SoftwareOutput::VaH264Aac]
        }
        (lecturejet_cli::Container::Mkv, lecturejet_cli::VideoCodec::H264) => {
            &[SoftwareOutput::VaMkvH264Aac]
        }
        _ => &[],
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
    } else if !va_candidates.is_empty() {
        let runtime = Runtime::initialize().map_err(|e| format!("media init failed: {e}"))?;
        let mut selected = None;
        let mut last_error = None;
        for &candidate_output in va_candidates {
            let candidate = RenderProfile {
                output: candidate_output,
                audio,
                vaapi_device: options.vaapi_device.clone(),
            };
            match runtime.qualify_software(&analysis.discovery, candidate) {
                Ok(profile) => {
                    selected = Some(profile);
                    break;
                }
                Err(error) => last_error = Some(error),
            }
        }
        match selected {
            Some(profile) => profile,
            None => {
                let error = last_error.expect("at least one VA candidate was checked");
                if !requested_va
                    && options.hardware == lecturejet_cli::HardwarePolicy::Prefer
                    && options.video_codec != lecturejet_cli::VideoCodec::Hevc
                {
                    eprintln!(
                        "lecturejet: VA route unavailable ({error}); using software fallback"
                    );
                    software_profile
                } else {
                    return Err(format!("VAAPI qualification failed: {error}").into());
                }
            }
        }
    } else if requested_va {
        return Err("VAAPI is not available for the selected container/codec".into());
    } else {
        software_profile
    };
    let source_end = analysis.plan.source_end().as_u64();
    let prepared = PreparedRender::from_analysis(analysis, profile)
        .map_err(|e| format!("render preparation failed: {e:?}"))?;
    progress.dashboard_with_osc("render", 0, Some(source_end), "0 frames", Some(20));
    let outcome = {
        let mut sink = WorkflowProgress::for_render(&mut progress);
        sink.set_render_total(source_end);
        prepared
            .render_and_publish_with_progress(
                &destination,
                mode,
                &cancel,
                &CommitGate::new(),
                Some(&mut sink),
            )
            .map_err(map_render_error)?
    };
    progress.finish();
    let exit_code = if outcome.disposition == PublicationDisposition::PublishedDurable {
        0
    } else {
        3
    };
    if options.format == OutputFormat::Json {
        let report = Report {
            schema_version: 1,
            command: "render",
            status: if exit_code == 0 { "success" } else { "warning" },
            result: outcome.path.display().to_string(),
            diagnostics: if exit_code == 0 {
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
    Ok(exit_code)
}
fn ask(prompt: &str, default: Option<&str>) -> Result<String, String> {
    lecturejet_ui::prompt_line(prompt, default).map_err(|error| error.to_string())
}

fn ask_confirm(prompt: &str, default: bool) -> Result<bool, String> {
    lecturejet_ui::confirm(prompt, default).map_err(|error| error.to_string())
}

fn wizard(options: &mut ResolvedRender) -> Result<(), String> {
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
    options.analysis.rnnoise = ask_confirm("Enable RNNoise denoising?", options.analysis.rnnoise)?;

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
