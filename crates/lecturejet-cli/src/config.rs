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
    #[serde(rename = "container")]
    pub container: Option<Container>,
    pub video_codec: Option<VideoCodec>,
    pub hardware: Option<HardwarePolicy>,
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
}
#[derive(Clone, Debug)]
pub struct ResolvedProfile {
    pub container: Container,
    pub video_codec: VideoCodec,
    pub hardware: HardwarePolicy,
    pub vaapi_device: Option<PathBuf>,
}

#[derive(Clone, Debug)]
pub struct ResolvedRender {
    pub analysis: ResolvedAnalysis,
    pub container: Container,
    pub video_codec: VideoCodec,
    pub hardware: HardwarePolicy,
    pub vaapi_device: Option<PathBuf>,
    container_explicit: bool,
    video_codec_explicit: bool,
    hardware_explicit: bool,
    rnnoise_explicit: bool,
    pub in_place: bool,
    pub force: bool,
    pub interactive: bool,
    pub non_interactive: bool,
    pub format: OutputFormat,
    pub progress: ProgressMode,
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

pub fn resolve_common(
    raw: CommonOptions,
    config: Option<&ConfigFile>,
) -> Result<ResolvedCommon, String> {
    let analysis = analysis(&raw.analysis, config);
    validate_analysis(&analysis)?;
    Ok(ResolvedCommon {
        analysis,
        format: raw.output.format,
        progress: raw.output.progress,
    })
}

pub fn resolve_render_for_output(
    raw: RenderOptions,
    config: Option<&ConfigFile>,
    explicit_output: Option<&std::path::Path>,
) -> Result<ResolvedRender, String> {
    let inferred = explicit_output.and_then(container_from_extension);
    if let Some(explicit) = raw.profile.container {
        validate_output_container(explicit, explicit_output)?;
    }
    let mut profile = resolve_profile(&raw.profile, config);
    if raw.profile.container.is_none()
        && let Some(ext_container) = inferred
    {
        profile.container = ext_container;
    }
    let options = ResolvedRender {
        analysis: analysis(&raw.analysis, config),
        container: profile.container,
        video_codec: profile.video_codec,
        hardware: profile.hardware,
        vaapi_device: profile.vaapi_device,
        container_explicit: raw.profile.container.is_some()
            || config.is_some_and(|c| c.render.container.is_some())
            || inferred.is_some(),
        video_codec_explicit: raw.profile.video_codec.is_some()
            || config.is_some_and(|c| c.render.video_codec.is_some()),
        hardware_explicit: raw.profile.hardware.is_some()
            || config.is_some_and(|c| c.render.hardware.is_some()),
        rnnoise_explicit: raw.analysis.rnnoise.is_some()
            || config.is_some_and(|c| c.analysis.rnnoise.is_some()),
        in_place: raw.in_place,
        force: raw.force,
        interactive: raw.interactive,
        non_interactive: raw.non_interactive,
        format: raw.output.format,
        progress: raw.output.progress,
    };
    validate_options(&options)?;
    Ok(options)
}

pub fn validate_output_container(
    container: Container,
    output: Option<&std::path::Path>,
) -> Result<(), String> {
    if let Some(ext_container) = output.and_then(container_from_extension)
        && container != ext_container
    {
        return Err(format!(
            "output extension conflicts with --container {:?}; omit --container or use a matching extension",
            container
        ));
    }
    Ok(())
}

pub fn container_from_extension(path: &std::path::Path) -> Option<Container> {
    let ext = path.extension()?.to_str()?.to_ascii_lowercase();
    match ext.as_str() {
        "mp4" => Some(Container::Mp4),
        "mkv" => Some(Container::Mkv),
        "webm" => Some(Container::Webm),
        _ => None,
    }
}

fn resolve_profile(raw: &ProfileOptions, config: Option<&ConfigFile>) -> ResolvedProfile {
    let cfg = config.map(|c| &c.render);
    ResolvedProfile {
        container: raw
            .container
            .or(cfg.and_then(|c| c.container))
            .unwrap_or_default(),
        video_codec: raw
            .video_codec
            .or(cfg.and_then(|c| c.video_codec))
            .unwrap_or_default(),
        hardware: raw
            .hardware
            .or(cfg.and_then(|c| c.hardware))
            .unwrap_or_default(),
        vaapi_device: raw
            .vaapi_device
            .clone()
            .or_else(|| cfg.and_then(|c| c.vaapi_device.clone())),
    }
}

pub fn resolve_doctor(
    raw: DoctorOptions,
    config: Option<&ConfigFile>,
) -> Result<(ResolvedProfile, OutputFormat), String> {
    let profile = resolve_profile(&raw.profile, config);
    validate_profile(&profile)?;
    Ok((profile, raw.output.format))
}

pub fn validate_profile(profile: &ResolvedProfile) -> Result<(), String> {
    if profile.vaapi_device.is_some() && profile.hardware == HardwarePolicy::Off {
        return Err("--vaapi-device conflicts with --hardware off".into());
    }
    if profile.container == Container::Webm
        && matches!(profile.video_codec, VideoCodec::Hevc | VideoCodec::H264)
    {
        return Err("WebM requires --video-codec auto or vp9".into());
    }
    if profile.container != Container::Webm && profile.video_codec == VideoCodec::Vp9 {
        return Err("VP9 output requires --container webm".into());
    }
    if profile.video_codec == VideoCodec::Hevc && profile.hardware == HardwarePolicy::Off {
        return Err(
            "HEVC output requires VAAPI hardware; omit --hardware off or use --video-codec h264"
                .into(),
        );
    }
    Ok(())
}

fn validate_analysis(analysis: &ResolvedAnalysis) -> Result<(), String> {
    if !analysis.threshold.is_finite() || !(-120.0..=0.0).contains(&analysis.threshold) {
        return Err("threshold must be in [-120, 0]".into());
    }
    if !(10..=3_600_000).contains(&analysis.min_silence) || analysis.margin > 3_600_000 {
        return Err("analysis durations are outside the supported range".into());
    }
    Ok(())
}

impl ResolvedRender {
    pub fn container_is_explicit(&self) -> bool {
        self.container_explicit
    }

    pub fn video_codec_is_explicit(&self) -> bool {
        self.video_codec_explicit
    }

    pub fn hardware_is_explicit(&self) -> bool {
        self.hardware_explicit
    }

    pub fn rnnoise_is_explicit(&self) -> bool {
        self.rnnoise_explicit
    }
}

pub fn validate_options(options: &ResolvedRender) -> Result<(), String> {
    if options.format == OutputFormat::Json && options.interactive {
        return Err("--interactive cannot be combined with --format json".into());
    }

    if options.in_place && options.force {
        return Err("--in-place and --force are mutually exclusive".into());
    }
    validate_profile(&ResolvedProfile {
        container: options.container,
        video_codec: options.video_codec,
        hardware: options.hardware,
        vaapi_device: options.vaapi_device.clone(),
    })?;
    validate_analysis(&options.analysis)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_render_options() -> RenderOptions {
        RenderOptions {
            analysis: AnalysisOptions {
                threshold: None,
                min_silence: None,
                margin: None,
                rnnoise: None,
            },
            profile: ProfileOptions {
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
            },
            config: None,
        }
    }

    #[test]
    fn config_accepts_cli_enum_spellings() {
        let config = parse_config(
            "version = 1\n[render]\ncontainer = \"webm\"\nvideo_codec = \"vp9\"\nhardware = \"off\"\n",
        )
        .unwrap();
        assert_eq!(config.render.container, Some(Container::Webm));
        assert_eq!(config.render.video_codec, Some(VideoCodec::Vp9));
        assert_eq!(config.render.hardware, Some(HardwarePolicy::Off));
    }

    #[test]
    fn explicit_render_values_are_marked_for_wizard_precedence() {
        let mut raw = test_render_options();
        raw.analysis.rnnoise = Some(true);
        raw.profile.container = Some(Container::Webm);
        raw.profile.video_codec = Some(VideoCodec::Vp9);
        raw.profile.hardware = Some(HardwarePolicy::Off);
        let resolved = resolve_render_for_output(raw, None, None).unwrap();
        assert!(resolved.container_is_explicit());
        assert!(resolved.video_codec_is_explicit());
        assert!(resolved.hardware_is_explicit());
        assert!(resolved.rnnoise_is_explicit());
    }

    #[test]
    fn config_does_not_override_explicit_cli_values() {
        let mut raw = test_render_options();
        raw.analysis.threshold = Some(-20.0);
        let config = parse_config("version = 1\n[analysis]\nthreshold_dbfs = -60.0\n").unwrap();
        assert_eq!(
            resolve_render_for_output(raw, Some(&config), None)
                .unwrap()
                .analysis
                .threshold,
            -20.0
        );
    }

    #[test]
    fn output_extension_infers_container_and_rejects_conflicts() {
        let base = test_render_options();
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
