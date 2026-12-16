use clap::{Parser, Subcommand};
use lecturejet_core::RATE;
use std::{path::PathBuf, process::ExitCode, time::Instant};

#[derive(Parser)]
#[command(about = "LectureJet Gate 0 audio analysis prototype")]
struct Args {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    Analyze {
        input: PathBuf,
        #[arg(long)]
        dump_cuts: bool,
    },
}

fn main() -> ExitCode {
    let Command::Analyze { input, dump_cuts } = Args::parse().command;
    let start = Instant::now();
    let report = match lecturejet_media::analyze(&input, Default::default()) {
        Ok(report) => report,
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
        "samples={} kept={} removed={removed} cuts={} stream={} decoder={} rnnoise=off probe_us={} decode_us={} detector_us={} wall_us={} seconds={seconds:.6} realtime={:.2}",
        a.samples(),
        a.samples() - removed,
        a.cuts().len(),
        report.stream,
        report.decoder,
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
