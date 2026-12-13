use clap::{Args, CommandFactory, Parser, Subcommand, ValueEnum};
use clap_complete::Shell;
use serde::Deserialize;
use std::path::PathBuf;

pub const DEFAULT_THRESHOLD: f32 = -38.0;
pub const DEFAULT_MIN_SILENCE_MS: u64 = 450;
pub const DEFAULT_MARGIN_MS: u64 = 150;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, ValueEnum, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum OutputFormat {
    #[default]
    Text,
    Json,
}
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, ValueEnum, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ProgressMode {
    #[default]
    Auto,
    Plain,
    Off,
}
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, ValueEnum, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Container {
    #[default]
    Mp4,
    Mkv,
    Webm,
}
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, ValueEnum, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum VideoCodec {
    #[default]
    Auto,
    Hevc,
    H264,
    Vp9,
}
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, ValueEnum, Deserialize)]
#[serde(rename_all = "lowercase")]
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
}

#[derive(Clone, Debug, Args)]
pub struct ProfileOptions {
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
pub struct FormatOptions {
    #[arg(long, value_enum, default_value_t = OutputFormat::Text)]
    pub format: OutputFormat,
}

#[derive(Clone, Debug, Args)]
pub struct DoctorOptions {
    #[command(flatten)]
    pub profile: ProfileOptions,
    #[command(flatten)]
    pub output: FormatOptions,
    #[arg(long)]
    pub config: Option<PathBuf>,
    #[arg(long)]
    pub output_dir: Option<PathBuf>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, ValueEnum)]
pub enum CompletionShell {
    Bash,
    Elvish,
    Fish,
    PowerShell,
    Zsh,
}

impl From<CompletionShell> for Shell {
    fn from(shell: CompletionShell) -> Self {
        match shell {
            CompletionShell::Bash => Self::Bash,
            CompletionShell::Elvish => Self::Elvish,
            CompletionShell::Fish => Self::Fish,
            CompletionShell::PowerShell => Self::PowerShell,
            CompletionShell::Zsh => Self::Zsh,
        }
    }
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
        output: FormatOptions,
    },
    Doctor {
        #[command(flatten)]
        options: DoctorOptions,
    },
    Completions {
        shell: CompletionShell,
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

impl Arguments {
    pub fn parse() -> Self {
        <Self as clap::Parser>::parse()
    }
}

pub fn completions(shell: CompletionShell) -> String {
    let mut command = Arguments::command();
    let mut output = Vec::new();
    let shell: Shell = shell.into();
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
