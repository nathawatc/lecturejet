use std::path::{Path, PathBuf};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

use lecturejet_app::{
    AnalysisJob, AnalyzeError, AudioMode, MediaError, PreparedRender, ProgressSink,
    PublicationDisposition, PublicationError, PublishMode, RenderError, RenderProfile, Runtime,
    SoftwareOutput, discover_vaapi_devices, preflight_destination, probe_stage_dir,
    same_file_identity,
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
    fn usage(message: impl Into<String>) -> Self {
        Self {
            code: 2,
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
            output,
            check_render,
        } => probe(&input, output.format, check_render).map(|()| 0),
        Command::Doctor { options } => doctor(options).map(|()| 0),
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
    render_stage: &'static str,
    render_workflow: bool,
    cut_ends: Vec<u64>,
    stage_start: std::time::Instant,
    last_update: std::time::Instant,
    last_media_secs: f64,
    smoothed_speed: f64,
}

impl<'a> WorkflowProgress<'a> {
    fn for_analyze(progress: &'a mut Progress) -> Self {
        let now = std::time::Instant::now();
        Self {
            progress,
            analyze_total: None,
            render_total: None,
            render_stage: "render",
            render_workflow: false,
            cut_ends: Vec::new(),
            stage_start: now,
            last_update: now,
            last_media_secs: 0.0,
            smoothed_speed: 0.0,
        }
    }

    fn for_render(progress: &'a mut Progress) -> Self {
        let now = std::time::Instant::now();
        Self {
            progress,
            analyze_total: None,
            render_total: None,
            render_stage: "render",
            render_workflow: true,
            cut_ends: Vec::new(),
            stage_start: now,
            last_update: now,
            last_media_secs: 0.0,
            smoothed_speed: 0.0,
        }
    }

    fn start_render_stage(&mut self, stage: &'static str, total_samples: u64, cut_ends: Vec<u64>) {
        let now = std::time::Instant::now();
        self.render_stage = stage;
        self.render_total = (total_samples > 0).then_some(total_samples);
        self.cut_ends = cut_ends;
        self.stage_start = now;
        self.last_update = now;
        self.last_media_secs = 0.0;
        self.smoothed_speed = 0.0;
    }

    fn update_speed(&mut self, media_secs: f64) -> (f64, std::time::Duration) {
        let now = std::time::Instant::now();
        let elapsed = now.saturating_duration_since(self.stage_start);
        if media_secs > self.last_media_secs {
            let dt = now
                .saturating_duration_since(self.last_update)
                .as_secs_f64();
            let d_media = media_secs - self.last_media_secs;
            if dt >= 0.05 && d_media > 0.0 {
                let instant = d_media / dt;
                self.smoothed_speed = if self.smoothed_speed <= 0.0 {
                    instant
                } else {
                    0.15 * instant + 0.85 * self.smoothed_speed
                };
                self.last_media_secs = media_secs;
                self.last_update = now;
            }
        }
        let speed = if self.smoothed_speed > 0.0 {
            self.smoothed_speed
        } else if elapsed.as_secs_f64() > 0.1 && media_secs > 0.0 {
            media_secs / elapsed.as_secs_f64()
        } else {
            0.0
        };
        (speed, elapsed)
    }
}

impl ProgressSink for WorkflowProgress<'_> {
    fn discovery_duration(&mut self, total_samples: Option<u64>) {
        let now = std::time::Instant::now();
        self.analyze_total = total_samples.filter(|total| *total > 0);
        self.stage_start = now;
        self.last_update = now;
        self.last_media_secs = 0.0;
        self.smoothed_speed = 0.0;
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
        let media_secs = decoded_samples as f64 / lecturejet_core::SAMPLE_RATE as f64;
        let (speed, elapsed) = self.update_speed(media_secs);
        let detail = format!("{speed:.1}x speed • {}", format_hms(elapsed.as_secs()));
        self.progress.dashboard_with_osc(
            "analyze",
            decoded_samples,
            self.analyze_total,
            &detail,
            osc,
        );
    }

    fn render_progress(&mut self, source_samples: u64, _kept_samples: u64, _video_frames: u64) {
        let osc = self.render_total.map(|total| {
            let ratio = (source_samples as f64 / total as f64).clamp(0.0, 1.0);
            (20.0 + ratio * 79.0).min(99.0) as u8
        });
        let media_secs = source_samples as f64 / lecturejet_core::SAMPLE_RATE as f64;
        let (speed, elapsed) = self.update_speed(media_secs);
        let eta = match self.render_total {
            Some(total) if speed > 0.05 && total > source_samples => {
                let rem_media =
                    (total - source_samples) as f64 / lecturejet_core::SAMPLE_RATE as f64;
                format_hms((rem_media / speed).round() as u64)
            }
            _ => "--:--:--".to_owned(),
        };
        let total_cuts = self.cut_ends.len();
        let cuts_detail = if total_cuts > 0 {
            let passed = self.cut_ends.partition_point(|&end| end <= source_samples);
            format!("{passed}/{total_cuts} cuts")
        } else {
            "0 cuts".to_owned()
        };
        let detail = format!(
            "{speed:.1}x speed • {} / ETA {eta} • {cuts_detail}",
            format_hms(elapsed.as_secs())
        );
        self.progress.dashboard_with_osc(
            self.render_stage,
            source_samples,
            self.render_total,
            &detail,
            osc,
        );
    }
}

fn format_hms(total_secs: u64) -> String {
    let hours = total_secs / 3600;
    let minutes = (total_secs % 3600) / 60;
    let seconds = total_secs % 60;
    format!("{hours:02}:{minutes:02}:{seconds:02}")
}

fn format_samples_hms_ms(samples: u64) -> String {
    let total_ms = (samples as u128 * 1_000 / lecturejet_core::SAMPLE_RATE as u128) as u64;
    let ms = total_ms % 1_000;
    let total_secs = total_ms / 1_000;
    let seconds = total_secs % 60;
    let total_mins = total_secs / 60;
    let minutes = total_mins % 60;
    let hours = total_mins / 60;
    format!("{hours:02}:{minutes:02}:{seconds:02}.{ms:03}")
}

fn print_analysis_summary(report: &AnalysisReport) {
    let total = report.observed_samples as f64;
    let (kept_pct, removed_pct) = if total > 0.0 {
        (
            report.kept_samples as f64 * 100.0 / total,
            report.removed_samples as f64 * 100.0 / total,
        )
    } else {
        (0.0, 0.0)
    };
    let original_str = format_samples_hms_ms(report.observed_samples);
    let kept_str = format!(
        "{} ({kept_pct:.2}%)",
        format_samples_hms_ms(report.kept_samples)
    );
    let removed_str = format!(
        "{} ({removed_pct:.2}%)",
        format_samples_hms_ms(report.removed_samples)
    );
    let cuts_str = if report.all_silent {
        format!("{} (all silent; kept original)", report.cuts)
    } else {
        report.cuts.to_string()
    };
    println!();
    println!("┌─ Silence Cut Analysis ──────────────────────────────────┐");
    println!("│  {:<55}│", format!("Original:  {original_str}"));
    println!("│  {:<55}│", format!("Kept:      {kept_str}"));
    println!("│  {:<55}│", format!("Removed:   {removed_str}"));
    println!("│  {:<55}│", format!("Cuts:      {cuts_str}"));
    println!("└─────────────────────────────────────────────────────────┘");
    println!();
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
fn load_config(path: Option<&Path>) -> Result<Option<lecturejet_cli::ConfigFile>, CliError> {
    path.map(|path| {
        std::fs::read_to_string(path)
            .map_err(|error| CliError::usage(error.to_string()))
            .and_then(|text| lecturejet_cli::parse_config(&text).map_err(CliError::usage))
    })
    .transpose()
}

fn analyze(input: &Path, options: lecturejet_cli::CommonOptions) -> Result<(), CliError> {
    let config = load_config(options.config.as_deref())?;
    let options =
        lecturejet_cli::resolve_common(options, config.as_ref()).map_err(CliError::usage)?;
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
        AnalysisJob::new(policy(options.analysis).map_err(CliError::usage)?)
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
            cuts: if output.result.all_silent() {
                0
            } else {
                output.result.silences().len()
            },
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
        print_analysis_summary(&report.result);
    }
    Ok(())
}
fn probe(input: &Path, format: OutputFormat, check_render: bool) -> Result<(), CliError> {
    let runtime = Runtime::initialize().map_err(|e| format!("media initialization failed: {e}"))?;
    let discovery = runtime
        .discover(input)
        .map_err(|e| format!("probe failed: {e}"))?;
    if check_render {
        if discovery.video_stream_count() == 0 {
            return Err("render qualification failed: NoVideoStream".into());
        }
        resolve_render_route(
            lecturejet_cli::Container::Mp4,
            lecturejet_cli::VideoCodec::Auto,
            lecturejet_cli::HardwarePolicy::Prefer,
            None,
            AudioMode::Mono,
            &runtime,
            false,
        )
        .map_err(|error| {
            CliError::workflow(format!("render qualification failed: {}", error.message))
        })?;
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
fn doctor(options: DoctorOptions) -> Result<(), CliError> {
    let config = load_config(options.config.as_deref())?;
    let (profile, format) = lecturejet_cli::resolve_doctor(options.clone(), config.as_ref())
        .map_err(CliError::usage)?;
    let runtime = Runtime::initialize().map_err(|e| format!("GStreamer unavailable: {e}"))?;
    let mut checks = Vec::new();
    for name in [
        "playbin",
        "appsink",
        "appsrc",
        "fdsink",
        "audioconvert",
        "audioresample",
        "videoconvert",
        "vp8enc",
        "vp9enc",
        "opusenc",
        "webmmux",
        "openh264enc",
        "h264parse",
        "h265parse",
        "faac",
        "aacparse",
        "mp4mux",
        "matroskamux",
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
    let resolved_route = resolve_render_route(
        profile.container,
        profile.video_codec,
        profile.hardware,
        profile.vaapi_device.as_deref(),
        AudioMode::Mono,
        &runtime,
        false,
    )?;
    if let Some(output_dir) = options.output_dir {
        probe_stage_dir(&output_dir).map_err(|error| {
            CliError::workflow(format!(
                "doctor output directory is not writable ({}): {error}",
                output_dir.display()
            ))
        })?;
        checks.push(format!(
            "output directory: ready ({})",
            output_dir.display()
        ));
    }
    checks.push(format!("selected container: {:?}", profile.container));
    checks.push(format!("selected video codec: {:?}", profile.video_codec));
    checks.push(format!("selected hardware policy: {:?}", profile.hardware));
    checks.push(format!(
        "qualified render route: {}",
        render_stage_label(&resolved_route)
    ));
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
    let config = load_config(options.config.as_deref())?;
    if options.in_place && explicit_output.is_some() {
        return Err(CliError::usage(
            "--in-place cannot be combined with an output path",
        ));
    }
    let pinned_output = if options.in_place {
        Some(input)
    } else {
        explicit_output
    };
    let mut options =
        lecturejet_cli::resolve_render_for_output(options, config.as_ref(), pinned_output)
            .map_err(CliError::usage)?;
    if !options.interactive && !options.non_interactive && lecturejet_ui::terminals_usable() {
        options.interactive = true;
    }
    if options.interactive {
        wizard(&mut options, pinned_output)?;
        lecturejet_cli::validate_output_container(options.container, pinned_output)
            .map_err(CliError::usage)?;
        lecturejet_cli::validate_options(&options).map_err(CliError::usage)?;
    }

    if options.interactive
        && options.in_place
        && !lecturejet_ui::confirm(&format!("Replace {} atomically?", input.display()), false)
            .map_err(|e| e.to_string())?
    {
        return Err(CliError::cancelled(
            "cancelled: in-place replacement was not confirmed",
        ));
    }
    let _terminal_guard = if options.interactive {
        Some(TerminalGuard::enter().map_err(|e| format!("interactive terminal unavailable: {e}"))?)
    } else {
        None
    };
    let mut progress = Progress::new(ui_progress_mode(options.progress, options.format));
    progress.phase("discovery");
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
        return Err(CliError::usage(
            "output refers to the input file; use --in-place to replace the source file",
        ));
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
        AnalysisJob::new(policy(options.analysis).map_err(CliError::usage)?)
            .analyze_with_progress(input, audio, &cancel, Some(&mut sink))
            .map_err(map_analyze_error)?
    };
    if analysis.discovery.video_stream_count() == 0 {
        return Err("input has no video stream".into());
    }
    let profile = select_render_profile(&options, audio, &analysis)?;
    let source_end = analysis.plan.source_end().as_u64();
    let observed_samples = analysis
        .result
        .observed()
        .map(|span| span.len())
        .unwrap_or(source_end);
    let cut_ends: Vec<u64> = if analysis.result.all_silent() {
        Vec::new()
    } else {
        analysis
            .result
            .silences()
            .iter()
            .map(|s| s.span().end().as_u64())
            .collect()
    };
    let summary = AnalysisReport {
        observed_samples,
        kept_samples: analysis.plan.kept_samples(),
        removed_samples: observed_samples.saturating_sub(analysis.plan.kept_samples()),
        cuts: cut_ends.len(),
        all_silent: analysis.result.all_silent(),
    };
    let render_stage = render_stage_label(&profile);
    if options.format == OutputFormat::Text {
        progress.clear_line();
        print_analysis_summary(&summary);
    }
    let prepared = PreparedRender::from_analysis(analysis, profile)
        .map_err(|e| format!("render preparation failed: {e:?}"))?;
    let initial_cuts = if cut_ends.is_empty() {
        "0 cuts".to_owned()
    } else {
        format!("0/{} cuts", cut_ends.len())
    };
    progress.dashboard_with_osc(
        render_stage,
        0,
        Some(source_end),
        &format!("0.0x speed • 00:00:00 / ETA --:--:-- • {initial_cuts}"),
        Some(20),
    );
    let outcome = {
        let mut sink = WorkflowProgress::for_render(&mut progress);
        sink.start_render_stage(render_stage, source_end, cut_ends);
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
fn select(prompt: &str, options: &[&str], default: usize) -> Result<usize, CliError> {
    lecturejet_ui::select_option(prompt, options, default).map_err(|error| {
        if error.kind() == std::io::ErrorKind::Interrupted {
            CliError::cancelled("cancelled")
        } else {
            CliError::workflow(error.to_string())
        }
    })
}

fn software_output_for(
    container: lecturejet_cli::Container,
    video_codec: lecturejet_cli::VideoCodec,
) -> Result<SoftwareOutput, CliError> {
    match (container, video_codec) {
        (lecturejet_cli::Container::Webm, lecturejet_cli::VideoCodec::Vp9) => {
            Ok(SoftwareOutput::WebmVp9Opus)
        }
        (lecturejet_cli::Container::Webm, lecturejet_cli::VideoCodec::Auto) => {
            Ok(SoftwareOutput::WebmVp8Opus)
        }
        (
            lecturejet_cli::Container::Mkv,
            lecturejet_cli::VideoCodec::Auto | lecturejet_cli::VideoCodec::H264,
        ) => Ok(SoftwareOutput::MkvH264Aac),
        (
            lecturejet_cli::Container::Mp4,
            lecturejet_cli::VideoCodec::Auto | lecturejet_cli::VideoCodec::H264,
        ) => Ok(SoftwareOutput::Mp4H264Aac),
        (_, lecturejet_cli::VideoCodec::Hevc) => Err(
            "HEVC output requires VAAPI hardware; omit --hardware off or use --video-codec h264"
                .into(),
        ),
        _ => Err("unsupported software container/codec combination".into()),
    }
}

fn va_candidates_for(
    container: lecturejet_cli::Container,
    video_codec: lecturejet_cli::VideoCodec,
) -> &'static [SoftwareOutput] {
    match (container, video_codec) {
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
    }
}

fn resolve_render_route(
    container: lecturejet_cli::Container,
    video_codec: lecturejet_cli::VideoCodec,
    hardware: lecturejet_cli::HardwarePolicy,
    vaapi_device: Option<&Path>,
    audio: AudioMode,
    runtime: &Runtime,
    warn_fallback: bool,
) -> Result<RenderProfile, CliError> {
    let requested_va =
        hardware == lecturejet_cli::HardwarePolicy::Require || vaapi_device.is_some();
    if hardware == lecturejet_cli::HardwarePolicy::Off {
        let candidate = RenderProfile {
            output: software_output_for(container, video_codec)?,
            audio,
            vaapi_device: None,
        };
        return runtime.qualify_profile(candidate).map_err(|error| {
            CliError::workflow(format!("software qualification failed: {error}"))
        });
    }
    let va_candidates = va_candidates_for(container, video_codec);
    if !va_candidates.is_empty() {
        let mut last_error = None;
        for &candidate_output in va_candidates {
            let candidate = RenderProfile {
                output: candidate_output,
                audio,
                vaapi_device: vaapi_device.map(Path::to_owned),
            };
            match runtime.qualify_profile(candidate) {
                Ok(profile) => return Ok(profile),
                Err(error) => last_error = Some(error),
            }
        }
        let error = last_error.expect("at least one VA candidate was checked");
        if !requested_va
            && hardware == lecturejet_cli::HardwarePolicy::Prefer
            && video_codec != lecturejet_cli::VideoCodec::Hevc
        {
            if warn_fallback {
                eprintln!("lecturejet: VA route unavailable ({error}); using software fallback");
            }
            let candidate = RenderProfile {
                output: software_output_for(container, video_codec)?,
                audio,
                vaapi_device: None,
            };
            return runtime.qualify_profile(candidate).map_err(|sw_err| {
                CliError::workflow(format!("software fallback qualification failed: {sw_err}"))
            });
        }
        return Err(CliError::workflow(format!(
            "VAAPI qualification failed: {error}"
        )));
    }
    if requested_va {
        return Err(CliError::workflow(
            "VAAPI is not available for the selected container/codec",
        ));
    }
    let candidate = RenderProfile {
        output: software_output_for(container, video_codec)?,
        audio,
        vaapi_device: None,
    };
    runtime
        .qualify_profile(candidate)
        .map_err(|error| CliError::workflow(format!("software qualification failed: {error}")))
}

fn select_render_profile(
    options: &ResolvedRender,
    audio: AudioMode,
    analysis: &lecturejet_app::AnalysisOutput,
) -> Result<RenderProfile, CliError> {
    if analysis.discovery.video_stream_count() == 0 {
        return Err(CliError::workflow("input has no video stream"));
    }
    let runtime = Runtime::initialize().map_err(|e| format!("media init failed: {e}"))?;
    resolve_render_route(
        options.container,
        options.video_codec,
        options.hardware,
        options.vaapi_device.as_deref(),
        audio,
        &runtime,
        true,
    )
}

fn render_stage_label(profile: &RenderProfile) -> &'static str {
    match profile.output {
        SoftwareOutput::VaHevcAac | SoftwareOutput::VaMkvHevcAac => "render (hevc)",
        SoftwareOutput::VaH264Aac | SoftwareOutput::VaMkvH264Aac => "render (h264)",
        SoftwareOutput::Mp4H264Aac | SoftwareOutput::MkvH264Aac => "render (h264 sw)",
        SoftwareOutput::WebmVp8Opus => "render (vp8 sw)",
        SoftwareOutput::WebmVp9Opus => "render (vp9 sw)",
    }
}

fn wizard(options: &mut ResolvedRender, pinned_output: Option<&Path>) -> Result<(), CliError> {
    let va_nodes = discover_vaapi_devices();
    let va_summary = options
        .vaapi_device
        .as_ref()
        .map(|p| p.display().to_string())
        .or_else(|| va_nodes.first().map(|p| p.display().to_string()));

    if let Some(locked) = pinned_output.and_then(lecturejet_cli::container_from_extension) {
        options.container = locked;
    } else {
        let container_default = match options.container {
            lecturejet_cli::Container::Mp4 => 0,
            lecturejet_cli::Container::Mkv => 1,
            lecturejet_cli::Container::Webm => 2,
        };
        options.container = match select("Container", &["mp4", "mkv", "webm"], container_default)? {
            0 => lecturejet_cli::Container::Mp4,
            1 => lecturejet_cli::Container::Mkv,
            _ => lecturejet_cli::Container::Webm,
        };
    }

    if options.container == lecturejet_cli::Container::Webm {
        let codec_default = match options.video_codec {
            lecturejet_cli::VideoCodec::Vp9 => 1,
            _ => 0,
        };
        options.video_codec = match select("Video codec", &["auto (vp8)", "vp9"], codec_default)? {
            1 => lecturejet_cli::VideoCodec::Vp9,
            _ => lecturejet_cli::VideoCodec::Auto,
        };
    } else {
        let codec_default = match options.video_codec {
            lecturejet_cli::VideoCodec::Auto => 0,
            lecturejet_cli::VideoCodec::Hevc => 1,
            lecturejet_cli::VideoCodec::H264 => 2,
            lecturejet_cli::VideoCodec::Vp9 => 0,
        };
        options.video_codec = match select(
            "Video codec",
            &["auto (prefer hevc, then h264)", "hevc", "h264"],
            codec_default,
        )? {
            1 => lecturejet_cli::VideoCodec::Hevc,
            2 => lecturejet_cli::VideoCodec::H264,
            _ => lecturejet_cli::VideoCodec::Auto,
        };
    }

    let prefer_label = match &va_summary {
        Some(node) => format!("prefer (VAAPI: {node})"),
        None => "prefer (software fallback)".to_owned(),
    };
    let require_label = match &va_summary {
        Some(node) => format!("require (VAAPI: {node})"),
        None => "require (no VAAPI device detected)".to_owned(),
    };
    if options.video_codec == lecturejet_cli::VideoCodec::Hevc {
        let hw_default = usize::from(options.hardware == lecturejet_cli::HardwarePolicy::Require);
        let hw_labels = [prefer_label.as_str(), require_label.as_str()];
        options.hardware = match select("Hardware", &hw_labels, hw_default)? {
            1 => lecturejet_cli::HardwarePolicy::Require,
            _ => lecturejet_cli::HardwarePolicy::Prefer,
        };
    } else {
        let hw_default = match options.hardware {
            lecturejet_cli::HardwarePolicy::Prefer => 0,
            lecturejet_cli::HardwarePolicy::Require => 1,
            lecturejet_cli::HardwarePolicy::Off => 2,
        };
        let hw_labels = [
            prefer_label.as_str(),
            require_label.as_str(),
            "off (software)",
        ];
        options.hardware = match select("Hardware", &hw_labels, hw_default)? {
            0 => lecturejet_cli::HardwarePolicy::Prefer,
            1 => lecturejet_cli::HardwarePolicy::Require,
            _ => {
                options.vaapi_device = None;
                lecturejet_cli::HardwarePolicy::Off
            }
        };
    }

    let rnnoise_default = usize::from(options.analysis.rnnoise);
    options.analysis.rnnoise = select("RNNoise denoising", &["Off", "On"], rnnoise_default)? == 1;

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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn software_route_honors_vp9_and_rejects_hevc() {
        assert_eq!(
            software_output_for(
                lecturejet_cli::Container::Webm,
                lecturejet_cli::VideoCodec::Vp9
            )
            .ok(),
            Some(SoftwareOutput::WebmVp9Opus)
        );
        assert_eq!(
            software_output_for(
                lecturejet_cli::Container::Webm,
                lecturejet_cli::VideoCodec::Auto
            )
            .ok(),
            Some(SoftwareOutput::WebmVp8Opus)
        );
        assert!(
            software_output_for(
                lecturejet_cli::Container::Mp4,
                lecturejet_cli::VideoCodec::Hevc
            )
            .is_err()
        );
    }

    #[test]
    fn automatic_output_handles_extensions_and_parent_dirs() {
        assert_eq!(
            automatic_output(Path::new("/tmp/talk.mp4"), lecturejet_cli::Container::Mp4),
            PathBuf::from("/tmp/talk.out.mp4")
        );
        assert_eq!(
            automatic_output(
                Path::new("week.01.lecture.mkv"),
                lecturejet_cli::Container::Webm
            ),
            PathBuf::from("week.01.lecture.out.webm")
        );
        assert_eq!(
            automatic_output(Path::new("lecture"), lecturejet_cli::Container::Mkv),
            PathBuf::from("lecture.out.mkv")
        );
    }
}
