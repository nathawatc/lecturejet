mod render;
#[cfg(test)]
mod tests;

use crate::{config::Config, wizard};
use clap::{Args, CommandFactory, Parser, Subcommand, ValueEnum, error::ErrorKind as ClapKind};
use clap_complete::Shell;
use lecturejet_core::SilencePolicy;
use serde::Deserialize;
use std::{
    ffi::OsString,
    fmt,
    io::{self, IsTerminal, Write},
    path::PathBuf,
};

#[derive(Debug)]
pub struct Job {
    pub command: Command,
    pub json: bool,
    pub progress: Progress,
    pub terminal_text: bool,
}

#[derive(Debug)]
pub enum Command {
    Doctor,
    Probe {
        input: PathBuf,
        audio_stream: Option<usize>,
    },
    Analyze {
        input: PathBuf,
        analysis: Analysis,
        dump_cuts: bool,
    },
    Render(Render),
}

#[derive(Debug)]
pub struct Analysis {
    pub audio_stream: Option<usize>,
    pub rnnoise: bool,
    pub policy: SilencePolicy,
}

#[derive(Debug)]
pub struct Render {
    pub input: PathBuf,
    pub output: PathBuf,
    pub force: bool,
    pub in_place: bool,
    pub analysis: Analysis,
    pub container: Container,
    pub video_codec: Codec,
    pub hardware: Hardware,
    pub vaapi_device: Option<PathBuf>,
    pub hevc_tag: Option<HevcTag>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, ValueEnum)]
#[serde(rename_all = "lowercase")]
pub enum Container {
    Mp4,
    Mkv,
    Webm,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, ValueEnum)]
#[serde(rename_all = "lowercase")]
pub enum Codec {
    Auto,
    Hevc,
    H264,
    Vp8,
    Vp9,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, ValueEnum)]
#[serde(rename_all = "lowercase")]
pub enum Hardware {
    Prefer,
    Require,
    Off,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, ValueEnum)]
#[serde(rename_all = "lowercase")]
pub enum HevcTag {
    Hev1,
    Hvc1,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, ValueEnum)]
#[serde(rename_all = "lowercase")]
pub enum Progress {
    Auto,
    Plain,
    Off,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ErrorKind {
    Usage,
    Workflow,
    Cancelled,
}

#[derive(Debug)]
pub struct Error {
    pub kind: ErrorKind,
    pub json: bool,
    pub message: String,
}

impl Error {
    pub fn new(kind: ErrorKind, json: bool, message: impl ToString) -> Self {
        Self {
            kind,
            json,
            message: message.to_string(),
        }
    }

    pub fn exit_code(&self) -> u8 {
        match self.kind {
            ErrorKind::Usage => 2,
            ErrorKind::Workflow => 1,
            ErrorKind::Cancelled => 130,
        }
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.json {
            let kind = match self.kind {
                ErrorKind::Usage => "usage",
                ErrorKind::Workflow => "workflow",
                ErrorKind::Cancelled => "cancelled",
            };
            write!(
                f,
                "{}",
                serde_json::json!({"schema_version": 1, "error": kind,
                "exit_code": self.exit_code(), "message": self.message})
            )
        } else {
            f.write_str(self.message.trim_end())
        }
    }
}

impl std::error::Error for Error {}

#[derive(Parser)]
#[command(
    name = "lecturejet",
    version,
    about = "Remove long silences from recorded lectures"
)]
struct Cli {
    /// Read a version = 1 TOML file (flat keys named like long options).
    #[arg(long, global = true)]
    config: Option<PathBuf>,
    /// Emit a single JSON result instead of text.
    #[arg(long, global = true, num_args = 0..=1, require_equals = true, default_missing_value = "true")]
    json: Option<bool>,
    #[arg(long, global = true)]
    progress: Option<Progress>,
    #[command(subcommand)]
    command: Action,
}

#[derive(Subcommand)]
enum Action {
    /// Check installed media capabilities.
    Doctor,
    /// Inspect an input without rendering.
    Probe {
        input: PathBuf,
        /// Absolute container stream index.
        #[arg(long)]
        audio_stream: Option<usize>,
    },
    /// Detect silence without rendering.
    Analyze {
        input: PathBuf,
        #[command(flatten)]
        analysis: AnalysisArgs,
        /// Include individual cut intervals in the result.
        #[arg(long)]
        dump_cuts: bool,
    },
    /// Write a shortened lecture (default: <stem>.out.<container>).
    Render(RenderArgs),
    /// Write shell completions to stdout.
    Completions { shell: Shell },
}

#[derive(Args)]
struct AnalysisArgs {
    /// Absolute container stream index.
    #[arg(long)]
    audio_stream: Option<usize>,
    /// Silence threshold in dBFS (-120 through 0; default -38).
    #[arg(long, allow_negative_numbers = true)]
    threshold: Option<f32>,
    /// Minimum quiet interval in milliseconds (default 450).
    #[arg(long, value_name = "MS")]
    min_silence: Option<u64>,
    /// Speech protection on each side in milliseconds (default 150).
    #[arg(long, value_name = "MS")]
    margin: Option<u64>,
    /// Enable noise suppression (default off; use --rnnoise=false to disable).
    #[arg(long, num_args = 0..=1, require_equals = true, default_missing_value = "true")]
    rnnoise: Option<bool>,
    /// Prompt for unresolved choices (automatic for terminal renders).
    #[arg(long, conflicts_with = "non_interactive")]
    interactive: bool,
    /// Never prompt.
    #[arg(long)]
    non_interactive: bool,
}

#[derive(Args)]
struct RenderArgs {
    input: PathBuf,
    #[arg(conflicts_with = "in_place")]
    output: Option<PathBuf>,
    /// Allow replacing an existing destination, never the input.
    #[arg(long, conflicts_with = "in_place")]
    force: bool,
    /// Replace the input in its original container.
    #[arg(long)]
    in_place: bool,
    #[command(flatten)]
    analysis: AnalysisArgs,
    #[arg(long)]
    container: Option<Container>,
    #[arg(long)]
    video_codec: Option<Codec>,
    #[arg(long)]
    hardware: Option<Hardware>,
    #[arg(long)]
    vaapi_device: Option<PathBuf>,
    /// MP4 with HEVC only (default hev1).
    #[arg(long)]
    hevc_tag: Option<HevcTag>,
}

pub fn parse() -> Result<Option<Job>, Error> {
    let terminal =
        io::stdin().is_terminal() && io::stdout().is_terminal() && io::stderr().is_terminal();
    parse_from(std::env::args_os().collect(), terminal, io::stdout())
}

fn parse_from(
    args: Vec<OsString>,
    terminal: bool,
    mut out: impl Write,
) -> Result<Option<Job>, Error> {
    let cli = match Cli::try_parse_from(&args) {
        Ok(cli) => cli,
        Err(e) if matches!(e.kind(), ClapKind::DisplayHelp | ClapKind::DisplayVersion) => e.exit(),
        Err(e) => {
            // Clap has no ArgMatches on failure. Respect an explicit JSON request even then.
            let json = args
                .iter()
                .skip(1)
                .take_while(|s| *s != "--")
                .any(|s| s == "--json" || s == "--json=true");
            return Err(Error::new(ErrorKind::Usage, json, e));
        }
    };
    if let Action::Completions { shell } = cli.command {
        let mut script = Vec::new();
        clap_complete::generate(shell, &mut Cli::command(), "lecturejet", &mut script);
        out.write_all(&script)
            .and_then(|()| out.flush())
            .map_err(|e| Error::new(ErrorKind::Workflow, cli.json.unwrap_or(false), e))?;
        return Ok(None);
    }
    let cfg = Config::load(cli.config.as_deref())
        .map_err(|e| Error::new(ErrorKind::Usage, cli.json.unwrap_or(false), e))?;
    let json = cli.json.or(cfg.json).unwrap_or(false);
    let progress = cli.progress.or(cfg.progress).unwrap_or(Progress::Auto);
    let command = match cli.command {
        Action::Doctor => Command::Doctor,
        Action::Probe {
            input,
            audio_stream,
        } => Command::Probe {
            input,
            audio_stream: audio_stream.or(cfg.audio_stream),
        },
        Action::Analyze {
            input,
            analysis,
            dump_cuts,
        } => {
            let prompt = analysis.prompt(terminal, json, false)?;
            let policy = analysis.policy(&cfg, json)?;
            let analysis = analysis.resolve(&cfg, policy, prompt)?;
            Command::Analyze {
                input,
                analysis,
                dump_cuts,
            }
        }
        Action::Render(args) => Command::Render(args.resolve(cfg, terminal, json)?),
        Action::Completions { .. } => unreachable!(),
    };
    Ok(Some(Job {
        command,
        json,
        progress,
        terminal_text: terminal && !json,
    }))
}

impl AnalysisArgs {
    fn prompt(&self, terminal: bool, json: bool, automatic: bool) -> Result<bool, Error> {
        if self.interactive && (!terminal || json) {
            return Err(Error::new(
                ErrorKind::Usage,
                json,
                "--interactive requires terminal input/output and text mode",
            ));
        }
        Ok(self.interactive || (automatic && terminal && !json && !self.non_interactive))
    }

    fn policy(&self, cfg: &Config, json: bool) -> Result<SilencePolicy, Error> {
        SilencePolicy::new(
            self.threshold.or(cfg.threshold).unwrap_or(-38.0),
            self.min_silence.or(cfg.min_silence).unwrap_or(450),
            self.margin.or(cfg.margin).unwrap_or(150),
        )
        .ok_or_else(|| {
            Error::new(
                ErrorKind::Usage,
                json,
                "threshold must be -120..=0 dBFS; min-silence and margin must be 0..=604800000 ms",
            )
        })
    }

    fn resolve(self, cfg: &Config, policy: SilencePolicy, prompt: bool) -> Result<Analysis, Error> {
        let rnnoise = match self.rnnoise.or(cfg.rnnoise) {
            Some(value) => value,
            None if prompt => wizard::noise()?,
            None => false,
        };
        Ok(Analysis {
            audio_stream: self.audio_stream.or(cfg.audio_stream),
            policy,
            rnnoise,
        })
    }
}
