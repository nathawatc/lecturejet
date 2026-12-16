//! Explicit, flat TOML. Destination and replacement authorization are CLI-only.
use crate::cli::{Codec, Container, Hardware, HevcTag, Progress};
use serde::Deserialize;
use std::{
    fs,
    path::{Path, PathBuf},
};

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
pub(crate) struct Config {
    version: u32,
    pub json: Option<bool>,
    pub progress: Option<Progress>,
    pub audio_stream: Option<usize>,
    pub threshold: Option<f32>,
    pub min_silence: Option<u64>,
    pub margin: Option<u64>,
    pub rnnoise: Option<bool>,
    pub container: Option<Container>,
    pub video_codec: Option<Codec>,
    pub hardware: Option<Hardware>,
    pub vaapi_device: Option<PathBuf>,
    pub hevc_tag: Option<HevcTag>,
}

impl Config {
    pub fn load(path: Option<&Path>) -> Result<Self, String> {
        let Some(path) = path else {
            return Ok(Self::default());
        };
        let text = fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
        Self::parse(&text).map_err(|e| format!("{}: {e}", path.display()))
    }

    fn parse(text: &str) -> Result<Self, String> {
        let config: Self = toml::from_str(text).map_err(|e| e.to_string())?;
        if config.version != 1 {
            return Err(format!(
                "unsupported config version {} (expected 1)",
                config.version
            ));
        }
        if config
            .vaapi_device
            .as_ref()
            .is_some_and(|p| p.as_os_str().is_empty())
        {
            return Err("vaapi-device must not be empty".into());
        }
        Ok(config)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strict_schema() {
        for text in [
            "",
            "version=2",
            "version=1\nforce=true",
            "version=1\nhardware='maybe'",
            "version=1\nvaapi-device=''",
            "version=1\nmargin=-1",
        ] {
            assert!(Config::parse(text).is_err(), "{text}");
        }
    }
}
