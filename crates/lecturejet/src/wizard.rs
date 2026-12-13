use std::path::Path;

use lecturejet_app::discover_vaapi_devices;
use lecturejet_cli::{
    Container, HardwarePolicy, ResolvedRender, VideoCodec, container_from_extension,
};

use crate::error::CliError;

fn select(prompt: &str, options: &[&str], default: usize) -> Result<usize, CliError> {
    lecturejet_ui::select_option(prompt, options, default).map_err(|error| {
        if error.kind() == std::io::ErrorKind::Interrupted {
            CliError::cancelled("cancelled")
        } else {
            CliError::workflow(error.to_string())
        }
    })
}

pub(crate) fn wizard(
    options: &mut ResolvedRender,
    pinned_output: Option<&Path>,
) -> Result<(), CliError> {
    let va_nodes = discover_vaapi_devices();
    let va_summary = options
        .vaapi_device
        .as_ref()
        .map(|p| p.display().to_string())
        .or_else(|| va_nodes.first().map(|p| p.display().to_string()));

    if let Some(locked) = pinned_output.and_then(container_from_extension) {
        options.container = locked;
    } else if !options.container_is_explicit()
        && !(options.video_codec_is_explicit() && options.video_codec != VideoCodec::Auto)
    {
        let container_default = match options.container {
            Container::Mp4 => 0,
            Container::Mkv => 1,
            Container::Webm => 2,
        };
        options.container = match select("Container", &["mp4", "mkv", "webm"], container_default)? {
            0 => Container::Mp4,
            1 => Container::Mkv,
            _ => Container::Webm,
        };
    } else if !options.container_is_explicit() {
        options.container = match options.video_codec {
            VideoCodec::Vp9 => Container::Webm,
            VideoCodec::Hevc | VideoCodec::H264 => Container::Mp4,
            VideoCodec::Auto => options.container,
        };
    }

    if options.container == Container::Webm && !options.video_codec_is_explicit() {
        let codec_default = usize::from(options.video_codec == VideoCodec::Vp9);
        options.video_codec = match select("Video codec", &["auto (vp8)", "vp9"], codec_default)? {
            1 => VideoCodec::Vp9,
            _ => VideoCodec::Auto,
        };
    } else if !options.video_codec_is_explicit() {
        let codec_default = match options.video_codec {
            VideoCodec::Auto | VideoCodec::Vp9 => 0,
            VideoCodec::Hevc => 1,
            VideoCodec::H264 => 2,
        };
        options.video_codec = match select(
            "Video codec",
            &["auto (prefer hevc, then h264)", "hevc", "h264"],
            codec_default,
        )? {
            1 => VideoCodec::Hevc,
            2 => VideoCodec::H264,
            _ => VideoCodec::Auto,
        };
    }

    let prefer_label = match &va_summary {
        Some(node) => format!("prefer (VAAPI: {node})"),
        None => "prefer (software fallback)".to_owned(),
    };
    let require_label = match &va_summary {
        Some(node) => format!("require (VAAPI: {node})"),
        None => "require (no VAAPI device detected)".to_owned(),
    };
    if !options.hardware_is_explicit() {
        if options.video_codec == VideoCodec::Hevc {
            let hw_default = usize::from(options.hardware == HardwarePolicy::Require);
            let hw_labels = [prefer_label.as_str(), require_label.as_str()];
            options.hardware = match select("Hardware", &hw_labels, hw_default)? {
                1 => HardwarePolicy::Require,
                _ => HardwarePolicy::Prefer,
            };
        } else {
            let hw_default = match options.hardware {
                HardwarePolicy::Prefer => 0,
                HardwarePolicy::Require => 1,
                HardwarePolicy::Off => 2,
            };
            let hw_labels = [
                prefer_label.as_str(),
                require_label.as_str(),
                "off (software)",
            ];
            options.hardware = match select("Hardware", &hw_labels, hw_default)? {
                0 => HardwarePolicy::Prefer,
                1 => HardwarePolicy::Require,
                _ => {
                    options.vaapi_device = None;
                    HardwarePolicy::Off
                }
            };
        }
    }

    if !options.rnnoise_is_explicit() {
        let rnnoise_default = usize::from(options.analysis.rnnoise);
        options.analysis.rnnoise =
            select("RNNoise denoising", &["Off", "On"], rnnoise_default)? == 1;
    }

    Ok(())
}
