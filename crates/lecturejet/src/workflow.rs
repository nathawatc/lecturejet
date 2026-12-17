use crate::{
    cli::{self, Command, ErrorKind, Job},
    progress::{Display, analysis_summary},
    publication::{self, Mode, Outcome, Stage},
};
use lecturejet_media as media;
use serde_json::json;
use std::{
    io::{self, Write},
    process::ExitCode,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Instant,
};

#[derive(thiserror::Error, Debug)]
pub enum Failure {
    #[error(transparent)]
    Publication(#[from] publication::Error),
    #[error(transparent)]
    Media(#[from] media::Error),
}

impl Failure {
    pub fn kind(&self) -> ErrorKind {
        match self {
            Failure::Publication(publication::Error::Cancelled)
            | Failure::Media(media::Error::Cancelled) => ErrorKind::Cancelled,
            _ => ErrorKind::Workflow,
        }
    }
}

impl From<cli::Analysis> for media::AnalyzeOptions {
    fn from(args: cli::Analysis) -> Self {
        Self {
            stream: args.audio_stream,
            rnnoise: args.rnnoise,
            policy: args.policy,
        }
    }
}

fn profile(args: &cli::Render) -> media::Profile {
    media::Profile {
        preserve_container: args.in_place,
        container: match args.container {
            cli::Container::Mp4 => media::Container::Mp4,
            cli::Container::Mkv => media::Container::Mkv,
            cli::Container::Webm => media::Container::Webm,
        },
        codec: match args.video_codec {
            cli::Codec::Auto => media::Codec::Auto,
            cli::Codec::H264 => media::Codec::H264,
            cli::Codec::Hevc => media::Codec::Hevc,
            cli::Codec::Vp8 => media::Codec::Vp8,
            cli::Codec::Vp9 => media::Codec::Vp9,
        },
        hardware: match args.hardware {
            cli::Hardware::Prefer => media::Hardware::Prefer,
            cli::Hardware::Require => media::Hardware::Require,
            cli::Hardware::Off => media::Hardware::Off,
        },
        tag: args.hevc_tag.map(|t| match t {
            cli::HevcTag::Hev1 => media::HevcTag::Hev1,
            cli::HevcTag::Hvc1 => media::HevcTag::Hvc1,
        }),
        device: args.vaapi_device.clone(),
    }
}

pub fn run(job: Job, cancel: Arc<AtomicBool>) -> Result<ExitCode, Failure> {
    let mut display = Display::new(job.progress, job.json, job.terminal_text);
    let started = Instant::now();
    if cancel.load(Ordering::Relaxed) {
        return Err(media::Error::Cancelled.into());
    }
    match job.command {
        Command::Doctor => {
            let version = media::ffmpeg_version();
            let encoders = media::available_encoders();
            let nodes = media::devices();
            if job.json {
                println!(
                    "{}",
                    json!({"schema_version":1,"ffmpeg":version,"encoders":encoders,"vaapi_devices":nodes,"rnnoise":"nnnoiseless-0.5.2"})
                );
            } else {
                println!(
                    "FFmpeg {version}\nEncoders: {}\nVAAPI contexts: {}\nRNNoise: nnnoiseless 0.5.2",
                    encoders.join(", "),
                    nodes.len()
                );
                for node in nodes {
                    println!("  {}", node.display());
                }
            }
        }
        Command::Probe {
            input,
            audio_stream,
        } => {
            let info = media::inspect(&input, audio_stream, cancel)?;
            if job.json {
                println!(
                    "{}",
                    json!({"schema_version":1,"ffmpeg":media::ffmpeg_version(),"format":info.format,"audio_stream":info.audio,"id":info.id,"time_base":info.time_base,"rate":info.rate,"audio_decoder":info.audio_decoder,"video_stream":info.video,"video_decoder":info.video_decoder})
                );
            } else {
                println!(
                    "format={} audio={} decoder={} rate={} time_base={}/{} video={} video_decoder={}",
                    info.format,
                    info.audio,
                    info.audio_decoder,
                    info.rate,
                    info.time_base.0,
                    info.time_base.1,
                    info.video
                        .map_or_else(|| "none".to_owned(), |v| v.to_string()),
                    info.video_decoder.as_deref().unwrap_or("none")
                );
            }
        }
        Command::Analyze {
            input,
            analysis,
            dump_cuts,
        } => {
            let r = media::analyze_options(
                &input,
                analysis.into(),
                cancel,
                |_| Ok(()),
                |_, samples, total, cuts| display.analyze(samples, total, cuts),
            )?;
            display.finish();
            let elapsed = started.elapsed();
            let a = r.analysis;
            let seconds = a.samples() as f64 / f64::from(lecturejet_core::RATE);
            let realtime = seconds / elapsed.as_secs_f64();
            let model = if r.rnnoise {
                "nnnoiseless-0.5.2"
            } else {
                "off"
            };
            let kept = a.samples() - a.removed();
            if job.json {
                let mut report = json!({"schema_version":1,"samples":a.samples(),"kept":kept,"removed":a.removed(),"cuts":a.cuts().len(),"stream":r.stream,"decoder":r.decoder,"extent":a.extent(),"origin_pts":r.origin_pts,"time_base":r.time_base,"rnnoise":model,"seconds":seconds,"wall_us":elapsed.as_micros(),"realtime":realtime,"probe_us":r.probe.as_micros(),"decode_us":r.decode.as_micros(),"detector_us":r.detector.as_micros()});
                if dump_cuts {
                    report["intervals"] = json!(a.cuts());
                }
                println!("{report}");
            } else if job.terminal_text {
                println!("{}", analysis_summary(&a));
            } else {
                println!(
                    "samples={} kept={kept} removed={} cuts={} stream={} decoder={} extent={} origin_pts={} time_base={}/{} rnnoise={model} probe_us={} decode_us={} detector_us={} wall_us={} seconds={seconds:.6} realtime={realtime:.2}",
                    a.samples(),
                    a.removed(),
                    a.cuts().len(),
                    r.stream,
                    r.decoder,
                    a.extent(),
                    r.origin_pts,
                    r.time_base.0,
                    r.time_base.1,
                    r.probe.as_micros(),
                    r.decode.as_micros(),
                    r.detector.as_micros(),
                    elapsed.as_micros()
                );
            }
            if dump_cuts && !job.json {
                for cut in a.cuts() {
                    println!("cut {} {}", cut.start, cut.end);
                }
            }
        }
        Command::Render(args) => {
            let mode = if args.in_place {
                Mode::InPlace
            } else if args.force {
                Mode::Force
            } else {
                Mode::NoReplace
            };
            let stage = Stage::prepare(&args.input, &args.output, mode)?;
            let r = media::render(
                &args.input,
                stage.input(),
                stage.writer()?,
                profile(&args),
                args.analysis.into(),
                cancel.clone(),
                &mut display,
            )?;
            display.finish();
            let outcome = stage.seal(r.identity)?.publish(&cancel)?;
            let (mut code, warning) = match outcome {
                Outcome::Durable => (0, None),
                Outcome::VisibleWarning(msg) => (3, Some(msg)),
            };
            let p = r.profile;
            let hardware = if r.resident {
                "resident"
            } else if p.device.is_some() {
                "upload"
            } else {
                "software"
            };
            let cuts = r.report.analysis.cuts().len();
            let mut stdout = io::stdout().lock();
            let result = if job.json {
                writeln!(
                    stdout,
                    "{}",
                    json!({"schema_version":1,"exit_code":code,"output":args.output.to_string_lossy(),"warning":warning,"video":p.video,"audio":p.audio,"container":p.format,"hevc_tag":p.tag.map(media::HevcTag::name),"device":p.device,"hardware":hardware,"frames":r.frames,"samples":r.samples,"cuts":cuts,"bytes":r.identity.2,"wall_us":started.elapsed().as_micros()})
                )
            } else if job.terminal_text {
                let device = p
                    .device
                    .as_ref()
                    .map(|d| format!(" on {}", d.display()))
                    .unwrap_or_default();
                let tag = p
                    .tag
                    .map(|t| format!(" / {}", t.name()))
                    .unwrap_or_default();
                writeln!(
                    stdout,
                    "{} {} ({}{tag}, {hardware}{device} • {:.2} s)",
                    dialoguer::console::style("Published").green().bold(),
                    args.output.display(),
                    p.video,
                    started.elapsed().as_secs_f64()
                )
            } else {
                writeln!(
                    stdout,
                    "video={} audio={} hardware={hardware} device={} frames={} samples={} cuts={cuts} output={}",
                    p.video,
                    p.audio,
                    p.device
                        .as_ref()
                        .map_or_else(|| "none".to_string(), |p| p.display().to_string()),
                    r.frames,
                    r.samples,
                    args.output.display()
                )
            };
            if let Err(error) = result.and_then(|()| stdout.flush()) {
                code = 3;
                let message = format!(
                    "output committed to {}; failed to report render result on stdout: {error}",
                    args.output.display()
                );
                let mut stderr = io::stderr().lock();
                if job.json {
                    let diagnostic = json!({
                        "schema_version": 1, "exit_code": code, "error": "reporting",
                        "committed": true, "output": args.output.to_string_lossy(),
                        "message": message, "warning": warning,
                    });
                    let _ = writeln!(stderr, "{diagnostic}");
                } else {
                    let _ = writeln!(stderr, "{message}");
                }
            }
            if !job.json
                && let Some(msg) = warning
            {
                let _ = writeln!(io::stderr().lock(), "{msg}");
            }
            return Ok(ExitCode::from(code));
        }
    }
    Ok(ExitCode::SUCCESS)
}
