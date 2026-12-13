use std::fs::File;
use std::path::{Path, PathBuf};

use gstreamer as gst;
use gstreamer::prelude::*;

use crate::{AudioMode, Discovery, MediaError, Runtime, discover_vaapi_devices};

const BASE_FACTORIES: [&str; 8] = [
    "playbin",
    "uridecodebin3",
    "appsink",
    "appsrc",
    "fdsink",
    "audioconvert",
    "audioresample",
    "videoconvert",
];

const EXTRA_DOCTOR_FACTORIES: [&str; 14] = [
    "vp8enc",
    "vp9enc",
    "opusenc",
    "webmmux",
    "openh264enc",
    "h264parse",
    "h265parse",
    "faac",
    "aacparse",
    "mp4mux",
    "matroskamux",
    "vah264enc",
    "vah265enc",
    "audiornnoise",
];

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SoftwareOutput {
    WebmVp8Opus,
    WebmVp9Opus,
    Mp4H264Aac,
    MkvH264Aac,
    /// Modern GStreamer VA H.264 encoder into MP4. Memory provenance is reported as unknown
    /// unless the selected encoder accepts the negotiated VA allocator.
    VaH264Aac,
    /// Modern GStreamer VA H.264 encoder into Matroska.
    VaMkvH264Aac,
    /// Modern GStreamer VA HEVC encoder into MP4.
    VaHevcAac,
    /// Modern GStreamer VA HEVC encoder into Matroska.
    VaMkvHevcAac,
}

impl SoftwareOutput {
    pub(crate) const fn va_encoder_suffix(self) -> Option<&'static str> {
        match self {
            Self::VaH264Aac | Self::VaMkvH264Aac => Some("h264enc"),
            Self::VaHevcAac | Self::VaMkvHevcAac => Some("h265enc"),
            Self::WebmVp8Opus | Self::WebmVp9Opus | Self::Mp4H264Aac | Self::MkvH264Aac => None,
        }
    }

    pub(crate) const fn is_va(self) -> bool {
        self.va_encoder_suffix().is_some()
    }

    pub(crate) const fn mux_factory(self) -> &'static str {
        match self {
            Self::WebmVp8Opus | Self::WebmVp9Opus => "webmmux",
            Self::MkvH264Aac | Self::VaMkvH264Aac | Self::VaMkvHevcAac => "matroskamux",
            Self::Mp4H264Aac | Self::VaH264Aac | Self::VaHevcAac => "mp4mux",
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RenderProfile {
    pub output: SoftwareOutput,
    pub audio: AudioMode,
    pub vaapi_device: Option<PathBuf>,
}

#[derive(Debug)]
pub struct FinalizedMedia {
    file: Option<File>,
    pub audio_samples: u64,
    pub video_frames: u64,
}

impl FinalizedMedia {
    pub(crate) fn new(file: File, audio_samples: u64, video_frames: u64) -> Self {
        Self {
            file: Some(file),
            audio_samples,
            video_frames,
        }
    }

    pub fn into_file(mut self) -> File {
        self.file
            .take()
            .expect("finalized media owns its output file")
    }
}

impl Runtime {
    pub fn doctor_plugin_checks(&self) -> Vec<(&'static str, bool)> {
        BASE_FACTORIES
            .into_iter()
            .chain(EXTRA_DOCTOR_FACTORIES)
            .map(|name| (name, self.factory_available(name)))
            .collect()
    }

    pub fn qualify_profile(&self, profile: RenderProfile) -> Result<RenderProfile, MediaError> {
        for factory in BASE_FACTORIES {
            if gst::ElementFactory::find(factory).is_none() {
                return Err(MediaError::MissingPlugin(factory.into()));
            }
        }
        let required: &[&str] = match profile.output {
            SoftwareOutput::WebmVp8Opus => &["vp8enc", "opusenc", "webmmux"],
            SoftwareOutput::WebmVp9Opus => &["vp9enc", "opusenc", "webmmux"],
            SoftwareOutput::Mp4H264Aac | SoftwareOutput::MkvH264Aac => {
                &["openh264enc", "h264parse", "faac", "aacparse"]
            }
            SoftwareOutput::VaH264Aac | SoftwareOutput::VaMkvH264Aac => {
                &["h264parse", "faac", "aacparse"]
            }
            SoftwareOutput::VaHevcAac | SoftwareOutput::VaMkvHevcAac => {
                &["h265parse", "faac", "aacparse"]
            }
        };
        let mux = profile.output.mux_factory();
        if gst::ElementFactory::find(mux).is_none() {
            return Err(MediaError::MissingPlugin(mux.into()));
        }
        if let Some(va_suffix) = profile.output.va_encoder_suffix() {
            if let Some(device) = &profile.vaapi_device {
                let valid = discover_vaapi_devices()
                    .iter()
                    .any(|candidate| candidate == device);
                if !valid {
                    return Err(MediaError::VaapiDevice(device.display().to_string()));
                }
            } else if discover_vaapi_devices().is_empty() {
                return Err(MediaError::VaapiUnavailable);
            }
            if resolve_va_factory(va_suffix, profile.vaapi_device.as_deref()).is_none() {
                return Err(match &profile.vaapi_device {
                    Some(device) => MediaError::VaapiDevice(device.display().to_string()),
                    None => MediaError::MissingPlugin(format!("va{va_suffix}")),
                });
            }
        }
        for factory in required {
            if gst::ElementFactory::find(factory).is_none() {
                return Err(MediaError::MissingPlugin((*factory).into()));
            }
        }
        if profile.audio == AudioMode::DenoisedMono
            && gst::ElementFactory::find("audiornnoise").is_none()
        {
            return Err(MediaError::RequestedDenoiserUnavailable);
        }
        Ok(profile)
    }

    pub(crate) fn qualify_software(
        &self,
        discovery: &Discovery,
        profile: RenderProfile,
    ) -> Result<RenderProfile, MediaError> {
        if discovery.video_stream_count() == 0 {
            return Err(MediaError::NoVideoStream);
        }
        self.qualify_profile(profile)
    }
}

/// Resolve the GStreamer `va` plugin factory for a given suffix (`"h264enc"`, `"h265enc"`,
/// `"postproc"`) and optional DRM render node. Modern GStreamer VA elements bind their
/// device at plugin registration time: the primary node uses `va<suffix>` (verified via its
/// read-only `device-path` property), while secondary nodes register `va<renderD...><suffix>`.
pub(crate) fn resolve_va_factory(suffix: &str, device: Option<&Path>) -> Option<String> {
    let default_name = format!("va{suffix}");
    let Some(device) = device else {
        return gst::ElementFactory::find(&default_name).map(|_| default_name);
    };
    if let Some(node) = device.file_name().and_then(|name| name.to_str()) {
        let per_node = format!("va{node}{suffix}");
        if gst::ElementFactory::find(&per_node).is_some() {
            return Some(per_node);
        }
    }
    let element = gst::ElementFactory::make(&default_name).build().ok()?;
    let actual = element.property::<Option<String>>("device-path")?;
    (Path::new(&actual) == device).then_some(default_name)
}
