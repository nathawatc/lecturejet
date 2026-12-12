#![doc = "CLI parsing, configuration, validation, and versioned report DTO ownership."]

use clap::{Args, Parser, Subcommand, ValueEnum};
use clap_complete::Shell;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, ValueEnum, Deserialize)]
pub enum OutputFormat {
    #[default]
    Text,
    Json,
}
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, ValueEnum, Deserialize)]
pub enum ProgressMode {
    #[default]
    Auto,
    Plain,
    Off,
}
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, ValueEnum, Deserialize)]
pub enum AudioChoice {
    #[default]
    Mono,
    Stereo,
}
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, ValueEnum, Deserialize)]
pub enum Container {
    #[default]
    Mp4,
    Mkv,
    Webm,
}
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, ValueEnum, Deserialize)]
pub enum VideoCodec {
    #[default]
    Auto,
    Hevc,
    H264,
    Vp9,
}
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, ValueEnum, Deserialize)]
pub enum HardwarePolicy {
    #[default]
    Prefer,
    Require,
    Off,
}
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, ValueEnum)]
pub enum ThreadCount {
    #[default]
    Auto,
}

#[derive(Clone, Debug, Args)]
pub struct AnalysisOptions {
    #[arg(long, default_value_t = -38.0, value_parser = parse_threshold)]
    pub threshold: f32,
    #[arg(long = "min-silence", default_value_t = 450, value_parser = parse_millis)]
    pub min_silence: u64,
    #[arg(long, default_value_t = 150, value_parser = parse_millis)]
    pub margin: u64,
    #[arg(long, default_value_t = false, num_args = 0..=1, default_missing_value = "true")]
    pub rnnoise: bool,
}
#[derive(Clone, Debug, Args)]
pub struct RenderOptions {
    #[command(flatten)]
    pub analysis: AnalysisOptions,
    #[arg(long, value_enum, default_value_t)]
    pub audio: AudioChoice,
    #[arg(long, value_enum, default_value_t)]
    pub container: Container,
    #[arg(long = "video-codec", value_enum, default_value_t)]
    pub video_codec: VideoCodec,
    #[arg(long, value_parser = parse_hevc_tag, default_value = "hev1")]
    pub hevc_tag: String,
    #[arg(long, value_enum, default_value_t)]
    pub hardware: HardwarePolicy,
    #[arg(long)]
    pub vaapi_device: Option<PathBuf>,
    #[arg(long, default_value = "auto")]
    pub threads: String,
    #[arg(long)]
    pub in_place: bool,
    #[arg(long)]
    pub force: bool,
    #[arg(long, conflicts_with = "non_interactive")]
    pub interactive: bool,
    #[arg(long, conflicts_with = "interactive")]
    pub non_interactive: bool,
    #[arg(long, value_enum, default_value_t)]
    pub format: OutputFormat,
    #[arg(long, value_enum, default_value_t)]
    pub progress: ProgressMode,
    #[arg(long)]
    pub config: Option<PathBuf>,
    #[arg(short, long)]
    pub verbose: bool,
}
#[derive(Clone, Debug, Args)]
pub struct CommonOptions {
    #[command(flatten)]
    pub analysis: AnalysisOptions,
    #[arg(long, value_enum, default_value_t)]
    pub progress: ProgressMode,
    #[arg(long, value_enum, default_value_t)]
    pub format: OutputFormat,
    #[arg(long)]
    pub config: Option<PathBuf>,
    #[arg(short, long)]
    pub verbose: bool,
}
#[derive(Clone, Debug, Subcommand)]
pub enum Command {
    Render {
        input: PathBuf,
        output: Option<PathBuf>,
        #[command(flatten)]
        options: RenderOptions,
    },
    Analyze {
        input: PathBuf,
        #[command(flatten)]
        options: CommonOptions,
    },
    Probe {
        input: PathBuf,
        #[arg(long)]
        check_render: bool,
        #[command(flatten)]
        options: CommonOptions,
    },
    Doctor {
        #[arg(long)]
        output_dir: Option<PathBuf>,
        #[command(flatten)]
        options: CommonOptions,
    },
    Completions {
        shell: Shell,
    },
}
#[derive(Clone, Debug, Parser)]
#[command(
    name = "lecturejet",
    version,
    about = "Conservatively remove silence from recorded lectures"
)]
pub struct Arguments {
    #[command(subcommand)]
    pub command: Option<Command>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConfigFile {
    pub version: u8,
    #[serde(default)]
    pub analysis: ConfigAnalysis,
    #[serde(default)]
    pub render: ConfigRender,
}
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConfigAnalysis {
    pub threshold_dbfs: Option<f32>,
    pub min_silence_ms: Option<u64>,
    pub margin_ms: Option<u64>,
    pub rnnoise: Option<bool>,
}
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConfigRender {
    pub audio: Option<AudioChoice>,
    pub container: Option<Container>,
    pub video_codec: Option<VideoCodec>,
    pub hardware: Option<HardwarePolicy>,
    pub threads: Option<String>,
    pub hevc_tag: Option<String>,
    pub vaapi_device: Option<PathBuf>,
}

#[derive(Clone, Debug, Serialize)]
pub struct Report<T: Serialize> {
    pub schema_version: u8,
    pub command: &'static str,
    pub status: &'static str,
    pub result: T,
    pub diagnostics: Vec<Diagnostic>,
}
#[derive(Clone, Debug, Serialize)]
pub struct Diagnostic {
    pub code: String,
    pub phase: String,
    pub message: String,
    pub remediation: Option<String>,
}
#[derive(Clone, Debug, Serialize)]
pub struct AnalysisReport {
    pub observed_samples: u64,
    pub kept_samples: u64,
    pub removed_samples: u64,
    pub cuts: usize,
    pub all_silent: bool,
}
#[derive(Clone, Debug, Serialize)]
pub struct ProbeReport {
    pub duration_nanos: Option<u64>,
    pub audio_streams: usize,
    pub video_streams: usize,
    pub seekable: bool,
    pub selected_audio: usize,
    pub missing_plugins: Vec<String>,
}

pub fn parse_config(input: &str) -> Result<ConfigFile, String> {
    let config: ConfigFile = toml::from_str(input).map_err(|e| e.to_string())?;
    if config.version != 1 {
        return Err(format!(
            "unsupported config version {}; expected 1",
            config.version
        ));
    }
    Ok(config)
}
pub fn encode_report<T: Serialize>(report: &Report<T>) -> Result<String, serde_json::Error> {
    serde_json::to_string(report)
}
pub fn completion_shell() -> Shell {
    Shell::Bash
}
pub fn apply_config_analysis(options: &mut AnalysisOptions, config: &ConfigFile) {
    if let Some(value) = config.analysis.threshold_dbfs {
        options.threshold = value;
    }
    if let Some(value) = config.analysis.min_silence_ms {
        options.min_silence = value;
    }
    if let Some(value) = config.analysis.margin_ms {
        options.margin = value;
    }
    if let Some(value) = config.analysis.rnnoise {
        options.rnnoise = value;
    }
}

pub fn apply_config_common(options: &mut CommonOptions, config: &ConfigFile) {
    apply_config_analysis(&mut options.analysis, config);
}

pub fn apply_config_render(options: &mut RenderOptions, config: &ConfigFile) {
    apply_config_analysis(&mut options.analysis, config);
    if let Some(value) = config.render.audio {
        options.audio = value;
    }
    if let Some(value) = config.render.container {
        options.container = value;
    }
    if let Some(value) = config.render.video_codec {
        options.video_codec = value;
    }
    if let Some(value) = config.render.hardware {
        options.hardware = value;
    }
    if let Some(value) = &config.render.threads {
        options.threads = value.clone();
    }
    if let Some(value) = &config.render.hevc_tag {
        options.hevc_tag = value.clone();
    }
    if let Some(value) = &config.render.vaapi_device {
        options.vaapi_device = Some(value.clone());
    }
}

pub fn validate_options(options: &RenderOptions) -> Result<(), String> {
    if options.format == OutputFormat::Json && options.interactive {
        return Err("--interactive cannot be combined with --format json".into());
    }
    if !options.hevc_tag.is_empty() && options.hevc_tag != "hev1" && options.hevc_tag != "hvc1" {
        return Err("HEVC tag must be hev1 or hvc1".into());
    }
    if options.in_place && options.force {
        return Err("--in-place and --force are mutually exclusive".into());
    }
    if options.audio == AudioChoice::Stereo {
        return Err(
            "stereo output is not supported by the current bounded renderer; use --audio mono"
                .into(),
        );
    }
    if options.vaapi_device.is_some() && options.hardware == HardwarePolicy::Off {
        return Err("--vaapi-device conflicts with --hardware off".into());
    }
    if options.container == Container::Webm
        && matches!(options.video_codec, VideoCodec::Hevc | VideoCodec::H264)
    {
        return Err("WebM requires --video-codec auto or vp9".into());
    }
    if options.container != Container::Webm && options.video_codec == VideoCodec::Vp9 {
        return Err("VP9 output requires --container webm".into());
    }
    if options.threads != "auto" {
        let n: u8 = options
            .threads
            .parse()
            .map_err(|_| "--threads must be auto or an integer from 1 to 64")?;
        if !(1..=64).contains(&n) {
            return Err("--threads must be from 1 to 64".into());
        }
    }
    Ok(())
}
fn parse_threshold(value: &str) -> Result<f32, String> {
    let value: f32 = value
        .parse()
        .map_err(|_| "threshold must be a finite decimal".to_string())?;
    if value.is_finite() && (-120.0..=0.0).contains(&value) {
        Ok(value)
    } else {
        Err("threshold must be in [-120, 0]".into())
    }
}
fn parse_millis(value: &str) -> Result<u64, String> {
    let value: u64 = value
        .parse()
        .map_err(|_| "duration must be an integer in milliseconds".to_string())?;
    if (10..=3_600_000).contains(&value) {
        Ok(value)
    } else {
        Err("duration must be from 10 to 3600000 ms".into())
    }
}
fn parse_hevc_tag(value: &str) -> Result<String, String> {
    match value {
        "hev1" | "hvc1" => Ok(value.to_owned()),
        _ => Err("HEVC tag must be hev1 or hvc1".into()),
    }
}

pub fn zero_time() -> lecturejet_core::SourceTime {
    lecturejet_core::SourceTime::from_nanos(0).expect("zero is valid")
}

impl Arguments {
    pub fn parse() -> Self {
        <Self as clap::Parser>::parse()
    }
}

pub fn completions(shell: Shell) -> String {
    use clap::CommandFactory;
    let mut command = Arguments::command();
    let mut output = Vec::new();
    clap_complete::generate(shell, &mut command, "lecturejet", &mut output);
    String::from_utf8(output).expect("completion output is UTF-8")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn explicit_validation_rejects_unsupported_stereo() {
        let options = RenderOptions {
            analysis: AnalysisOptions {
                threshold: -38.0,
                min_silence: 450,
                margin: 150,
                rnnoise: false,
            },
            audio: AudioChoice::Stereo,
            container: Container::Mp4,
            video_codec: VideoCodec::Auto,
            hevc_tag: "hev1".into(),
            hardware: HardwarePolicy::Prefer,
            vaapi_device: None,
            threads: "auto".into(),
            in_place: false,
            force: false,
            interactive: false,
            non_interactive: true,
            format: OutputFormat::Text,
            progress: ProgressMode::Off,
            config: None,
            verbose: false,
        };
        assert!(validate_options(&options).is_err());
    }
}
