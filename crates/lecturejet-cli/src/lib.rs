#![doc = "CLI parsing, configuration, validation, and versioned report DTO ownership."]

mod args;
mod config;
mod report;

pub use args::{
    AnalysisOptions, Arguments, AudioChoice, Command, CommonOptions, Container, DoctorOptions,
    DoctorOutputOptions, HardwarePolicy, OutputFormat, OutputOptions, ProfileOptions, ProgressMode,
    RenderOptions, VideoCodec,
};
pub use config::{
    ConfigAnalysis, ConfigFile, ConfigRender, ResolvedAnalysis, ResolvedCommon, ResolvedProfile,
    ResolvedRender, parse_config, resolve_common, resolve_doctor, resolve_render, validate_options,
    validate_profile,
};
pub use report::{AnalysisReport, Diagnostic, ProbeReport, Report, encode_report};

use clap::CommandFactory;
use clap_complete::Shell;

impl Arguments {
    pub fn parse() -> Self {
        <Self as clap::Parser>::parse()
    }
}

pub fn completions(shell: Shell) -> String {
    let mut command = Arguments::command();
    let mut output = Vec::new();
    clap_complete::generate(shell, &mut command, "lecturejet", &mut output);
    String::from_utf8(output).expect("completion output is UTF-8")
}

pub fn root_help() -> String {
    let mut command = Arguments::command();
    let mut output = Vec::new();
    command
        .write_long_help(&mut output)
        .expect("help output is writable");
    String::from_utf8(output).expect("help output is UTF-8")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_does_not_override_explicit_cli_values() {
        let raw = RenderOptions {
            analysis: AnalysisOptions {
                threshold: Some(-20.0),
                min_silence: None,
                margin: None,
                rnnoise: None,
            },
            profile: ProfileOptions {
                audio: None,
                container: None,
                video_codec: None,
                hardware: None,
                vaapi_device: None,
            },
            in_place: false,
            force: false,
            interactive: false,
            non_interactive: true,
            output: OutputOptions {
                format: OutputFormat::Text,
                progress: ProgressMode::Off,
                verbose: false,
            },
            config: None,
        };
        let config = parse_config("version = 1\n[analysis]\nthreshold_dbfs = -60.0\n").unwrap();
        assert_eq!(
            resolve_render(raw, Some(&config))
                .unwrap()
                .analysis
                .threshold,
            -20.0
        );
    }
}
