use clap::{Args, Parser, Subcommand, ValueEnum};
use clap_complete::Shell;
use serde::Deserialize;
use std::path::PathBuf;

pub const DEFAULT_THRESHOLD: f32 = -38.0;
pub const DEFAULT_MIN_SILENCE_MS: u64 = 450;
pub const DEFAULT_MARGIN_MS: u64 = 150;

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

#[derive(Clone, Debug, Args)]
pub struct AnalysisOptions {
    #[arg(long, value_parser = parse_threshold)]
    pub threshold: Option<f32>,
    #[arg(long = "min-silence", value_parser = parse_millis)]
    pub min_silence: Option<u64>,
    #[arg(long, value_parser = parse_margin)]
    pub margin: Option<u64>,
    #[arg(long, num_args = 0..=1, default_missing_value = "true", action = clap::ArgAction::Set)]
    pub rnnoise: Option<bool>,
}

#[derive(Clone, Debug, Args)]
pub struct OutputOptions {
    #[arg(long, value_enum, default_value_t = OutputFormat::Text)]
    pub format: OutputFormat,
    #[arg(long, value_enum, default_value_t = ProgressMode::Auto)]
    pub progress: ProgressMode,
    #[arg(short, long)]
    pub verbose: bool,
}

#[derive(Clone, Debug, Args)]
pub struct ProfileOptions {
    #[arg(long, value_enum)]
    pub audio: Option<AudioChoice>,
    #[arg(long, value_enum)]
    pub container: Option<Container>,
    #[arg(long = "video-codec", value_enum)]
    pub video_codec: Option<VideoCodec>,
    #[arg(long, value_enum)]
    pub hardware: Option<HardwarePolicy>,
    #[arg(long)]
    pub vaapi_device: Option<PathBuf>,
}

#[derive(Clone, Debug, Args)]
pub struct RenderOptions {
    #[command(flatten)]
    pub analysis: AnalysisOptions,
    #[command(flatten)]
    pub profile: ProfileOptions,
    #[arg(long)]
    pub in_place: bool,
    #[arg(long)]
    pub force: bool,
    #[arg(long, conflicts_with = "non_interactive")]
    pub interactive: bool,
    #[arg(long, conflicts_with = "interactive")]
    pub non_interactive: bool,
    #[command(flatten)]
    pub output: OutputOptions,
    #[arg(long)]
    pub config: Option<PathBuf>,
}

#[derive(Clone, Debug, Args)]
pub struct CommonOptions {
    #[command(flatten)]
    pub analysis: AnalysisOptions,
    #[command(flatten)]
    pub output: OutputOptions,
    #[arg(long)]
    pub config: Option<PathBuf>,
}

#[derive(Clone, Debug, Args)]
pub struct DoctorOutputOptions {
    #[arg(long, value_enum, default_value_t = OutputFormat::Text)]
    pub format: OutputFormat,
    #[arg(short, long)]
    pub verbose: bool,
}

#[derive(Clone, Debug, Args)]
pub struct DoctorOptions {
    #[command(flatten)]
    pub profile: ProfileOptions,
    #[command(flatten)]
    pub output: DoctorOutputOptions,
    #[arg(long)]
    pub config: Option<PathBuf>,
    #[arg(long)]
    pub output_dir: Option<PathBuf>,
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
        #[command(flatten)]
        options: DoctorOptions,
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

fn parse_threshold(value: &str) -> Result<f32, String> {
    let value: f32 = value
        .parse()
        .map_err(|_| "threshold must be a finite decimal".to_owned())?;
    if value.is_finite() && (-120.0..=0.0).contains(&value) {
        Ok(value)
    } else {
        Err("threshold must be in [-120, 0]".into())
    }
}
fn parse_millis(value: &str) -> Result<u64, String> {
    let value: u64 = value
        .parse()
        .map_err(|_| "duration must be an integer in milliseconds".to_owned())?;
    if (10..=3_600_000).contains(&value) {
        Ok(value)
    } else {
        Err("duration must be from 10 to 3600000 ms".into())
    }
}
fn parse_margin(value: &str) -> Result<u64, String> {
    let value: u64 = value
        .parse()
        .map_err(|_| "margin must be an integer in milliseconds".to_owned())?;
    if value <= 3_600_000 {
        Ok(value)
    } else {
        Err("margin must be from 0 to 3600000 ms".into())
    }
}
