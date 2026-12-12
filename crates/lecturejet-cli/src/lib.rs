#![doc = "CLI parsing and versioned report DTO ownership."]

use clap::Parser;
use clap_complete::Shell;
use lecturejet_core::SourceTime;
use serde::{Deserialize, Serialize};

#[derive(Debug, Deserialize, Serialize)]
pub struct Report {
    pub elapsed_nanos: Option<u64>,
}

pub fn completion_shell() -> Shell {
    Shell::Bash
}

pub fn zero_time() -> SourceTime {
    SourceTime::from_nanos(0).expect("zero is valid")
}

pub fn encode_report(report: &Report) -> Result<String, serde_json::Error> {
    serde_json::to_string(report)
}

pub fn parse_config(input: &str) -> Result<toml::Table, toml::de::Error> {
    input.parse()
}

#[derive(Debug, Parser)]
#[command(name = "lecturejet")]
pub struct Arguments {
    #[arg(short, long)]
    pub verbose: bool,
}
