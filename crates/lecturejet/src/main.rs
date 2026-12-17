mod cli;
mod config;
mod progress;
mod publication;
mod wizard;
mod workflow;

use cli::{Error, ErrorKind};
use signal_hook::{
    consts::{SIGINT, SIGTERM},
    flag,
};
use std::{
    io::{self, Write},
    process::ExitCode,
    sync::{Arc, atomic::AtomicBool},
};

fn run() -> Result<ExitCode, Error> {
    let Some(job) = cli::parse()? else {
        return Ok(ExitCode::SUCCESS);
    };
    let cancel = Arc::new(AtomicBool::new(false));
    for signal in [SIGINT, SIGTERM] {
        flag::register(signal, cancel.clone())
            .map_err(|e| Error::new(ErrorKind::Workflow, job.json, e))?;
    }
    let json = job.json;
    workflow::run(job, cancel).map_err(|e| Error::new(e.kind(), json, e))
}

fn main() -> ExitCode {
    match run() {
        Ok(code) => code,
        Err(error) => {
            let _ = writeln!(io::stderr().lock(), "{error}");
            ExitCode::from(error.exit_code())
        }
    }
}
