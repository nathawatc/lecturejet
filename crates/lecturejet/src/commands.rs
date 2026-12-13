use std::path::{Path, PathBuf};

use lecturejet_app::{
    AnalysisJob, AnalysisOutput, AudioMode, PreparedRender, PublicationDisposition, PublishMode,
    Runtime, preflight_destination, probe_stage_dir, same_file_identity,
};
use lecturejet_cli::{
    AnalysisReport, CommonOptions, ConfigFile, Container, Diagnostic, DoctorOptions,
    HardwarePolicy, OutputFormat, ProbeReport, RenderOptions, Report, ResolvedAnalysis, VideoCodec,
    encode_report, parse_config, resolve_common, resolve_doctor, resolve_render_for_output,
    validate_options, validate_output_container,
};
use lecturejet_core::{CommitGate, SilencePolicy};
use lecturejet_ui::{Progress, TerminalGuard};

use crate::error::{CliError, map_analyze_error, map_render_error};
use crate::progress::{WorkflowProgress, print_analysis_summary, ui_progress_mode};
use crate::route::{
    automatic_output, render_stage_label, resolve_render_route, select_render_profile,
};
use crate::signal::cancel_token;
use crate::wizard::wizard;

fn policy(options: ResolvedAnalysis) -> Result<SilencePolicy, String> {
    SilencePolicy::new(options.threshold, options.min_silence, options.margin)
        .ok_or_else(|| "invalid analysis policy".into())
}

fn load_config(path: Option<&Path>) -> Result<Option<ConfigFile>, CliError> {
    path.map(|path| {
        std::fs::read_to_string(path)
            .map_err(|error| CliError::usage(error.to_string()))
            .and_then(|text| parse_config(&text).map_err(CliError::usage))
    })
    .transpose()
}

fn audio_mode(rnnoise: bool) -> AudioMode {
    if rnnoise {
        AudioMode::DenoisedMono
    } else {
        AudioMode::Mono
    }
}

fn build_analysis_report(output: &AnalysisOutput, observed_samples: u64) -> AnalysisReport {
    AnalysisReport {
        observed_samples,
        kept_samples: output.plan.kept_samples(),
        removed_samples: observed_samples.saturating_sub(output.plan.kept_samples()),
        cuts: if output.result.all_silent() {
            0
        } else {
            output.result.silences().len()
        },
        all_silent: output.result.all_silent(),
    }
}

pub(crate) fn analyze(input: &Path, options: CommonOptions) -> Result<(), CliError> {
    let config = load_config(options.config.as_deref())?;
    let options = resolve_common(options, config.as_ref()).map_err(CliError::usage)?;
    let mut progress = Progress::new(ui_progress_mode(options.progress, options.format));
    progress.phase("discovery");
    let cancel = cancel_token();
    let audio = audio_mode(options.analysis.rnnoise);
    let output = {
        let mut sink = WorkflowProgress::new(&mut progress, false);
        AnalysisJob::new(policy(options.analysis).map_err(CliError::usage)?)
            .analyze_with_progress(input, audio, &cancel, Some(&mut sink))
            .map_err(map_analyze_error)?
    };
    progress.finish();
    let observed = output
        .result
        .observed()
        .ok_or("analysis produced no observed audio")?;
    let analysis_report = build_analysis_report(&output, observed.len());
    let report = Report {
        schema_version: 1,
        command: "analyze",
        status: "success",
        result: serde_json::to_string(&analysis_report).map_err(|error| error.to_string())?,
        diagnostics: Vec::new(),
    };
    if options.format == OutputFormat::Json {
        println!("{}", encode_report(&report).map_err(|e| e.to_string())?);
    } else {
        print_analysis_summary(&analysis_report);
    }
    Ok(())
}

pub(crate) fn probe(
    input: &Path,
    format: OutputFormat,
    check_render: bool,
) -> Result<(), CliError> {
    let runtime = Runtime::initialize().map_err(|e| format!("media initialization failed: {e}"))?;
    let discovery = runtime
        .discover(input)
        .map_err(|e| format!("probe failed: {e}"))?;
    if check_render {
        if discovery.video_stream_count() == 0 {
            return Err("render qualification failed: NoVideoStream".into());
        }
        resolve_render_route(
            Container::Mp4,
            VideoCodec::Auto,
            HardwarePolicy::Prefer,
            None,
            AudioMode::Mono,
            &runtime,
            false,
        )
        .map_err(|error| {
            CliError::workflow(format!("render qualification failed: {}", error.message))
        })?;
    }
    let probe_report = ProbeReport {
        duration_nanos: discovery.duration().map(|v| v.as_nanos()),
        audio_streams: discovery.audio_streams().len(),
        video_streams: discovery.video_stream_count(),
        seekable: discovery.seekable(),
        selected_audio: discovery.selected_audio().ordinal,
        missing_plugins: discovery.missing_plugins().to_vec(),
    };
    let report = Report {
        schema_version: 1,
        command: "probe",
        status: "success",
        result: serde_json::to_string(&probe_report).map_err(|error| error.to_string())?,
        diagnostics: Vec::new(),
    };
    if format == OutputFormat::Json {
        println!("{}", encode_report(&report).map_err(|e| e.to_string())?);
    } else {
        println!(
            "audio streams: {}\nvideo streams: {}\nseekable: {}\nmissing plugins: {}",
            probe_report.audio_streams,
            probe_report.video_streams,
            probe_report.seekable,
            if probe_report.missing_plugins.is_empty() {
                "none".into()
            } else {
                probe_report.missing_plugins.join(", ")
            }
        );
    }
    Ok(())
}

pub(crate) fn doctor(options: DoctorOptions) -> Result<(), CliError> {
    let config = load_config(options.config.as_deref())?;
    let (profile, format) =
        resolve_doctor(options.clone(), config.as_ref()).map_err(CliError::usage)?;
    let runtime = Runtime::initialize().map_err(|e| format!("GStreamer unavailable: {e}"))?;
    let mut checks: Vec<String> = runtime
        .doctor_plugin_checks()
        .into_iter()
        .map(|(name, available)| {
            format!(
                "{name}: {}",
                if available { "available" } else { "missing" }
            )
        })
        .collect();
    let va_nodes = lecturejet_app::discover_vaapi_devices();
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
            result: serde_json::to_string(&checks).map_err(|error| error.to_string())?,
            diagnostics: Vec::new(),
        };
        println!("{}", encode_report(&report).map_err(|e| e.to_string())?);
    } else {
        println!("GStreamer doctor\n{}", checks.join("\n"));
    }
    Ok(())
}

pub(crate) fn render(
    input: &Path,
    explicit_output: Option<&Path>,
    options: RenderOptions,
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
    let mut options = resolve_render_for_output(options, config.as_ref(), pinned_output)
        .map_err(CliError::usage)?;
    if !options.interactive && !options.non_interactive && lecturejet_ui::terminals_usable() {
        options.interactive = true;
    }
    if options.interactive {
        wizard(&mut options, pinned_output)?;
        validate_output_container(options.container, pinned_output).map_err(CliError::usage)?;
        validate_options(&options).map_err(CliError::usage)?;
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
    let audio = audio_mode(options.analysis.rnnoise);
    let analysis = {
        let mut sink = WorkflowProgress::new(&mut progress, true);
        AnalysisJob::new(policy(options.analysis).map_err(CliError::usage)?)
            .analyze_with_progress(input, audio, &cancel, Some(&mut sink))
            .map_err(map_analyze_error)?
    };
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
    let summary = build_analysis_report(&analysis, observed_samples);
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
        let mut sink = WorkflowProgress::new(&mut progress, true);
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
            result: serde_json::to_string(&outcome.path.display().to_string())
                .map_err(|error| error.to_string())?,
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
        println!("{}", encode_report(&report).map_err(|e| e.to_string())?);
    } else {
        println!(
            "published {} ({:?})",
            outcome.path.display(),
            outcome.disposition
        );
    }
    Ok(exit_code)
}
