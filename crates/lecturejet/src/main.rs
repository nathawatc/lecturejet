mod publication;
mod workflow;
use clap::{Parser, Subcommand};
use lecturejet_core::RATE;
use signal_hook::{
    consts::{SIGINT, SIGTERM},
    flag,
};
use std::{
    path::PathBuf,
    process::ExitCode,
    sync::{Arc, atomic::AtomicBool},
    time::Instant,
};

#[derive(Parser)]
#[command(about = "Remove long silences from recorded lectures")]
struct Args {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    Render(workflow::Render),
    Analyze {
        input: PathBuf,
        /// Absolute container stream index.
        #[arg(long)]
        audio_stream: Option<usize>,
        #[arg(long)]
        dump_cuts: bool,
        /// Use the built-in nnnoiseless 0.5.2 model.
        #[arg(long)]
        rnnoise: bool,
    },
}

fn main() -> ExitCode {
    let command = Args::parse().command;
    let cancel = Arc::new(AtomicBool::new(false));
    for signal in [SIGINT, SIGTERM] {
        if let Err(e) = flag::register(signal, cancel.clone()) {
            eprintln!("signal registration: {e}");
            return ExitCode::FAILURE;
        }
    }
    let (input, audio_stream, dump_cuts, rnnoise) = match command {
        Command::Render(args) => return workflow::render(args, cancel),
        Command::Analyze {
            input,
            audio_stream,
            dump_cuts,
            rnnoise,
        } => (input, audio_stream, dump_cuts, rnnoise),
    };
    let start = Instant::now();
    let report =
        match lecturejet_media::analyze_with_pcm(&input, audio_stream, rnnoise, cancel, |_| Ok(()))
        {
            Ok(report) => report,
            Err(lecturejet_media::Error::Cancelled) => return ExitCode::from(130),
            Err(error) => {
                eprintln!("{}: {error}", input.display());
                return ExitCode::FAILURE;
            }
        };
    let elapsed = start.elapsed();
    let a = report.analysis;
    let seconds = a.samples() as f64 / f64::from(RATE);
    let removed = a.removed();
    println!(
        "samples={} kept={} removed={removed} cuts={} stream={} decoder={} extent={} origin_pts={} time_base={}/{} rnnoise={} probe_us={} decode_us={} detector_us={} wall_us={} seconds={seconds:.6} realtime={:.2}",
        a.samples(),
        a.samples() - removed,
        a.cuts().len(),
        report.stream,
        report.decoder,
        a.extent(),
        report.origin_pts,
        report.time_base.0,
        report.time_base.1,
        if report.rnnoise {
            "nnnoiseless-0.5.2"
        } else {
            "off"
        },
        report.probe.as_micros(),
        report.decode.as_micros(),
        report.detector.as_micros(),
        elapsed.as_micros(),
        seconds / elapsed.as_secs_f64()
    );
    if dump_cuts {
        for cut in a.cuts() {
            println!("cut {} {}", cut.start, cut.end);
        }
    }
    ExitCode::SUCCESS
}
