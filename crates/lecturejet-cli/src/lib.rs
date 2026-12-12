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
    ResolvedRender, container_from_extension, parse_config, resolve_common, resolve_doctor,
    resolve_render, resolve_render_for_output, validate_options, validate_output_container,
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

    #[test]
    fn output_extension_infers_container_and_rejects_conflicts() {
        let base = RenderOptions {
            analysis: AnalysisOptions {
                threshold: None,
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
        let resolved =
            resolve_render_for_output(base.clone(), None, Some(std::path::Path::new("out.MKV")))
                .unwrap();
        assert_eq!(resolved.container, Container::Mkv);

        let mut conflict = base;
        conflict.profile.container = Some(Container::Mp4);
        assert!(
            resolve_render_for_output(conflict, None, Some(std::path::Path::new("out.mkv")))
                .is_err()
        );
    }

    #[test]
    fn hevc_with_hardware_off_is_rejected() {
        let profile = ResolvedProfile {
            audio: AudioChoice::Mono,
            container: Container::Mp4,
            video_codec: VideoCodec::Hevc,
            hardware: HardwarePolicy::Off,
            vaapi_device: None,
        };
        assert!(validate_profile(&profile).is_err());
    }

    #[test]
    fn validate_output_container_rejects_mismatched_extension() {
        assert!(
            validate_output_container(Container::Mkv, Some(std::path::Path::new("lecture.mkv")))
                .is_ok()
        );
        assert!(
            validate_output_container(Container::Webm, Some(std::path::Path::new("lecture.mp4")))
                .is_err()
        );
        assert!(
            validate_output_container(Container::Webm, Some(std::path::Path::new("lecture.out")))
                .is_ok()
        );
    }

    #[test]
    fn resolve_common_validates_config_analysis_bounds() {
        let raw = CommonOptions {
            analysis: AnalysisOptions {
                threshold: None,
                min_silence: None,
                margin: None,
                rnnoise: None,
            },
            output: OutputOptions {
                format: OutputFormat::Text,
                progress: ProgressMode::Off,
                verbose: false,
            },
            config: None,
        };
        let bad_min = parse_config("version = 1\n[analysis]\nmin_silence_ms = 0\n").unwrap();
        assert!(resolve_common(raw.clone(), Some(&bad_min)).is_err());
        let bad_margin = parse_config("version = 1\n[analysis]\nmargin_ms = 4000000\n").unwrap();
        assert!(resolve_common(raw.clone(), Some(&bad_margin)).is_err());
        let bad_thresh = parse_config("version = 1\n[analysis]\nthreshold_dbfs = 5.0\n").unwrap();
        assert!(resolve_common(raw, Some(&bad_thresh)).is_err());
    }
}
