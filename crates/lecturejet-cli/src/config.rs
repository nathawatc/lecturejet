use super::args::*;
use serde::Deserialize;
use std::path::PathBuf;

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

#[derive(Clone, Copy, Debug)]
pub struct ResolvedAnalysis {
    pub threshold: f32,
    pub min_silence: u64,
    pub margin: u64,
    pub rnnoise: bool,
}
#[derive(Clone, Copy, Debug)]
pub struct ResolvedCommon {
    pub analysis: ResolvedAnalysis,
    pub format: OutputFormat,
    pub progress: ProgressMode,
    pub verbose: bool,
}
#[derive(Clone, Debug)]
pub struct ResolvedRender {
    pub analysis: ResolvedAnalysis,
    pub audio: AudioChoice,
    pub container: Container,
    pub video_codec: VideoCodec,
    pub hevc_tag: String,
    pub hardware: HardwarePolicy,
    pub vaapi_device: Option<PathBuf>,
    pub threads: String,
    pub in_place: bool,
    pub force: bool,
    pub interactive: bool,
    pub non_interactive: bool,
    pub format: OutputFormat,
    pub progress: ProgressMode,
    pub verbose: bool,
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

fn analysis(raw: &AnalysisOptions, config: Option<&ConfigFile>) -> ResolvedAnalysis {
    let cfg = config.map(|c| &c.analysis);
    ResolvedAnalysis {
        threshold: raw
            .threshold
            .or(cfg.and_then(|c| c.threshold_dbfs))
            .unwrap_or(DEFAULT_THRESHOLD),
        min_silence: raw
            .min_silence
            .or(cfg.and_then(|c| c.min_silence_ms))
            .unwrap_or(DEFAULT_MIN_SILENCE_MS),
        margin: raw
            .margin
            .or(cfg.and_then(|c| c.margin_ms))
            .unwrap_or(DEFAULT_MARGIN_MS),
        rnnoise: raw.rnnoise.or(cfg.and_then(|c| c.rnnoise)).unwrap_or(false),
    }
}

pub fn resolve_common(raw: CommonOptions, config: Option<&ConfigFile>) -> ResolvedCommon {
    ResolvedCommon {
        analysis: analysis(&raw.analysis, config),
        format: raw.output.format,
        progress: raw.output.progress,
        verbose: raw.output.verbose,
    }
}

pub fn resolve_render(
    raw: RenderOptions,
    config: Option<&ConfigFile>,
) -> Result<ResolvedRender, String> {
    let cfg = config.map(|c| &c.render);
    let options = ResolvedRender {
        analysis: analysis(&raw.analysis, config),
        audio: raw.audio.or(cfg.and_then(|c| c.audio)).unwrap_or_default(),
        container: raw
            .container
            .or(cfg.and_then(|c| c.container))
            .unwrap_or_default(),
        video_codec: raw
            .video_codec
            .or(cfg.and_then(|c| c.video_codec))
            .unwrap_or_default(),
        hevc_tag: raw
            .hevc_tag
            .or_else(|| cfg.and_then(|c| c.hevc_tag.clone()))
            .unwrap_or_else(|| DEFAULT_HEVC_TAG.to_owned()),
        hardware: raw
            .hardware
            .or(cfg.and_then(|c| c.hardware))
            .unwrap_or_default(),
        vaapi_device: raw
            .vaapi_device
            .or_else(|| cfg.and_then(|c| c.vaapi_device.clone())),
        threads: raw
            .threads
            .or_else(|| cfg.and_then(|c| c.threads.clone()))
            .unwrap_or_else(|| DEFAULT_THREADS.to_owned()),
        in_place: raw.in_place,
        force: raw.force,
        interactive: raw.interactive,
        non_interactive: raw.non_interactive,
        format: raw.output.format,
        progress: raw.output.progress,
        verbose: raw.output.verbose,
    };
    validate_options(&options)?;
    Ok(options)
}

pub fn validate_options(options: &ResolvedRender) -> Result<(), String> {
    if options.format == OutputFormat::Json && options.interactive {
        return Err("--interactive cannot be combined with --format json".into());
    }
    if options.hevc_tag != "hev1" && options.hevc_tag != "hvc1" {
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
    if options.threads != DEFAULT_THREADS {
        let count: u8 = options
            .threads
            .parse()
            .map_err(|_| "--threads must be auto or an integer from 1 to 64")?;
        if !(1..=64).contains(&count) {
            return Err("--threads must be from 1 to 64".into());
        }
    }
    if !(-120.0..=0.0).contains(&options.analysis.threshold)
        || !options.analysis.threshold.is_finite()
    {
        return Err("threshold must be in [-120, 0]".into());
    }
    if !(10..=3_600_000).contains(&options.analysis.min_silence)
        || !(10..=3_600_000).contains(&options.analysis.margin.max(10))
    {
        return Err("analysis durations are outside the supported range".into());
    }
    Ok(())
}
