use std::path::{Path, PathBuf};

use lecturejet_app::{AnalysisOutput, AudioMode, RenderProfile, Runtime, SoftwareOutput};
use lecturejet_cli::{Container, HardwarePolicy, ResolvedRender, VideoCodec};

use crate::error::CliError;

fn software_output_for(
    container: Container,
    video_codec: VideoCodec,
) -> Result<SoftwareOutput, CliError> {
    match (container, video_codec) {
        (Container::Webm, VideoCodec::Vp9) => Ok(SoftwareOutput::WebmVp9Opus),
        (Container::Webm, VideoCodec::Auto) => Ok(SoftwareOutput::WebmVp8Opus),
        (Container::Mkv, VideoCodec::Auto | VideoCodec::H264) => Ok(SoftwareOutput::MkvH264Aac),
        (Container::Mp4, VideoCodec::Auto | VideoCodec::H264) => Ok(SoftwareOutput::Mp4H264Aac),
        (_, VideoCodec::Hevc) => Err(
            "HEVC output requires VAAPI hardware; omit --hardware off or use --video-codec h264"
                .into(),
        ),
        _ => Err("unsupported software container/codec combination".into()),
    }
}

fn va_candidates_for(container: Container, video_codec: VideoCodec) -> &'static [SoftwareOutput] {
    match (container, video_codec) {
        (Container::Mp4, VideoCodec::Hevc) => &[SoftwareOutput::VaHevcAac],
        (Container::Mkv, VideoCodec::Hevc) => &[SoftwareOutput::VaMkvHevcAac],
        (Container::Mp4, VideoCodec::Auto) => {
            &[SoftwareOutput::VaHevcAac, SoftwareOutput::VaH264Aac]
        }
        (Container::Mkv, VideoCodec::Auto) => {
            &[SoftwareOutput::VaMkvHevcAac, SoftwareOutput::VaMkvH264Aac]
        }
        (Container::Mp4, VideoCodec::H264) => &[SoftwareOutput::VaH264Aac],
        (Container::Mkv, VideoCodec::H264) => &[SoftwareOutput::VaMkvH264Aac],
        _ => &[],
    }
}

pub(crate) fn resolve_render_route(
    container: Container,
    video_codec: VideoCodec,
    hardware: HardwarePolicy,
    vaapi_device: Option<&Path>,
    audio: AudioMode,
    runtime: &Runtime,
    warn_fallback: bool,
) -> Result<RenderProfile, CliError> {
    let requested_va = hardware == HardwarePolicy::Require || vaapi_device.is_some();
    if hardware == HardwarePolicy::Off {
        let candidate = RenderProfile {
            output: software_output_for(container, video_codec)?,
            audio,
            vaapi_device: None,
        };
        return runtime.qualify_profile(candidate).map_err(|error| {
            CliError::workflow(format!("software qualification failed: {error}"))
        });
    }
    let va_candidates = va_candidates_for(container, video_codec);
    if !va_candidates.is_empty() {
        let mut last_error = None;
        for &candidate_output in va_candidates {
            let candidate = RenderProfile {
                output: candidate_output,
                audio,
                vaapi_device: vaapi_device.map(Path::to_owned),
            };
            match runtime.qualify_profile(candidate) {
                Ok(profile) => return Ok(profile),
                Err(error) => last_error = Some(error),
            }
        }
        let error = last_error.expect("at least one VA candidate was checked");
        if !requested_va && hardware == HardwarePolicy::Prefer && video_codec != VideoCodec::Hevc {
            if warn_fallback {
                eprintln!("lecturejet: VA route unavailable ({error}); using software fallback");
            }
            let candidate = RenderProfile {
                output: software_output_for(container, video_codec)?,
                audio,
                vaapi_device: None,
            };
            return runtime.qualify_profile(candidate).map_err(|sw_err| {
                CliError::workflow(format!("software fallback qualification failed: {sw_err}"))
            });
        }
        return Err(CliError::workflow(format!(
            "VAAPI qualification failed: {error}"
        )));
    }
    if requested_va {
        return Err(CliError::workflow(
            "VAAPI is not available for the selected container/codec",
        ));
    }
    let candidate = RenderProfile {
        output: software_output_for(container, video_codec)?,
        audio,
        vaapi_device: None,
    };
    runtime
        .qualify_profile(candidate)
        .map_err(|error| CliError::workflow(format!("software qualification failed: {error}")))
}

pub(crate) fn select_render_profile(
    options: &ResolvedRender,
    audio: AudioMode,
    analysis: &AnalysisOutput,
) -> Result<RenderProfile, CliError> {
    if analysis.discovery.video_stream_count() == 0 {
        return Err(CliError::workflow("input has no video stream"));
    }
    let runtime = Runtime::initialize().map_err(|e| format!("media init failed: {e}"))?;
    resolve_render_route(
        options.container,
        options.video_codec,
        options.hardware,
        options.vaapi_device.as_deref(),
        audio,
        &runtime,
        true,
    )
}

pub(crate) fn render_stage_label(profile: &RenderProfile) -> &'static str {
    match profile.output {
        SoftwareOutput::VaHevcAac | SoftwareOutput::VaMkvHevcAac => "render (hevc)",
        SoftwareOutput::VaH264Aac | SoftwareOutput::VaMkvH264Aac => "render (h264)",
        SoftwareOutput::Mp4H264Aac | SoftwareOutput::MkvH264Aac => "render (h264 sw)",
        SoftwareOutput::WebmVp8Opus => "render (vp8 sw)",
        SoftwareOutput::WebmVp9Opus => "render (vp9 sw)",
    }
}

pub(crate) fn automatic_output(input: &Path, container: Container) -> PathBuf {
    let extension = match container {
        Container::Mp4 => "mp4",
        Container::Mkv => "mkv",
        Container::Webm => "webm",
    };
    let stem = input
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("lecture");
    input.with_file_name(format!("{stem}.out.{extension}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn software_route_honors_vp9_and_rejects_hevc() {
        assert_eq!(
            software_output_for(Container::Webm, VideoCodec::Vp9).ok(),
            Some(SoftwareOutput::WebmVp9Opus)
        );
        assert_eq!(
            software_output_for(Container::Webm, VideoCodec::Auto).ok(),
            Some(SoftwareOutput::WebmVp8Opus)
        );
        assert!(software_output_for(Container::Mp4, VideoCodec::Hevc).is_err());
    }

    #[test]
    fn automatic_output_handles_extensions_and_parent_dirs() {
        assert_eq!(
            automatic_output(Path::new("/tmp/talk.mp4"), Container::Mp4),
            PathBuf::from("/tmp/talk.out.mp4")
        );
        assert_eq!(
            automatic_output(Path::new("week.01.lecture.mkv"), Container::Webm),
            PathBuf::from("week.01.lecture.out.webm")
        );
        assert_eq!(
            automatic_output(Path::new("lecture"), Container::Mkv),
            PathBuf::from("lecture.out.mkv")
        );
    }
}
