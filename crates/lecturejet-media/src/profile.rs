use crate::{Error, ff, hw};
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Container {
    Mp4,
    Mkv,
    Webm,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Codec {
    Auto,
    H264,
    Hevc,
    Vp8,
    Vp9,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Hardware {
    Prefer,
    Require,
    Off,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HevcTag {
    Hev1,
    Hvc1,
}
impl HevcTag {
    pub fn name(self) -> &'static str {
        match self {
            Self::Hev1 => "hev1",
            Self::Hvc1 => "hvc1",
        }
    }
}

pub struct Profile {
    pub container: Container,
    pub preserve_container: bool,
    pub codec: Codec,
    pub hardware: Hardware,
    pub device: Option<PathBuf>,
    pub tag: Option<HevcTag>,
}

#[derive(Clone, Debug)]
pub struct ResolvedProfile {
    pub format: &'static str,
    pub video: &'static str,
    pub audio: &'static str,
    pub device: Option<PathBuf>,
    pub tag: Option<HevcTag>,
}

impl Profile {
    pub(crate) fn candidates(&self) -> Result<Vec<ResolvedProfile>, Error> {
        self.candidates_with(hw::select, |name| ff::encoder::find_by_name(name).is_some())
    }

    fn candidates_with(
        &self,
        select: impl FnOnce(Option<&Path>) -> Result<Vec<PathBuf>, Error>,
        available: impl Fn(&str) -> bool,
    ) -> Result<Vec<ResolvedProfile>, Error> {
        use Codec::*;
        let bad = Error::Invalid("incompatible codec, device or container");
        let format = match self.container {
            Container::Mp4 => "mp4",
            Container::Mkv => "matroska",
            Container::Webm => "webm",
        };
        if self.tag.is_some() && (format != "mp4" || self.codec != Hevc) {
            return Err(bad);
        }
        if format == "webm" {
            if self.device.is_some() || self.hardware == Hardware::Require {
                return Err(bad);
            }
            let video = match self.codec {
                Auto | Vp8 => "libvpx",
                Vp9 => "libvpx-vp9",
                _ => return Err(bad),
            };
            if !available("libopus") {
                return Err(Error::Invalid("WebM requires the libopus encoder"));
            }
            if !available(video) {
                return Err(Error::Invalid(if self.codec == Vp9 {
                    "VP9 requires the libvpx-vp9 encoder"
                } else {
                    "VP8 requires the libvpx encoder"
                }));
            }
            return Ok(vec![ResolvedProfile {
                format,
                video,
                audio: "libopus",
                device: None,
                tag: None,
            }]);
        }
        if matches!(self.codec, Vp8 | Vp9)
            || (self.hardware == Hardware::Off && (self.device.is_some() || self.codec == Hevc))
        {
            return Err(bad);
        }
        let mut choices = Vec::new();
        let software =
            self.device.is_none() && self.hardware != Hardware::Require && self.codec != Hevc;
        if self.hardware != Hardware::Off {
            let nodes = select(self.device.as_deref())?;
            if nodes.is_empty() && !software {
                return Err(Error::Invalid("no usable VAAPI device under /dev/dri"));
            }
            // Codec-major order: try every eligible GPU before lowering the auto preference.
            // Video::new still has to qualify each encoder on the actual device.
            for (codec, video) in [(Hevc, "hevc_vaapi"), (H264, "h264_vaapi")] {
                if (self.codec != Auto && self.codec != codec) || !available(video) {
                    continue;
                }
                let tag =
                    (codec == Hevc && format == "mp4").then_some(self.tag.unwrap_or(HevcTag::Hev1));
                for path in &nodes {
                    choices.push(ResolvedProfile {
                        format,
                        video,
                        audio: "aac",
                        device: Some(path.clone()),
                        tag,
                    });
                }
            }
        }
        if software && available("libx264") {
            choices.push(ResolvedProfile {
                format,
                video: "libx264",
                audio: "aac",
                device: None,
                tag: None,
            });
        }
        if choices.is_empty() {
            return Err(Error::Invalid(match self.codec {
                Hevc => "HEVC requires the hevc_vaapi encoder",
                H264 if !software => "hardware H.264 requires the h264_vaapi encoder",
                Auto if !software => "neither hevc_vaapi nor h264_vaapi encoder is available",
                _ => "no usable video encoder; software H.264 requires libx264",
            }));
        }
        if !available("aac") {
            return Err(Error::Invalid("MP4 and Matroska require the aac encoder"));
        }
        Ok(choices)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn profile(codec: Codec, hardware: Hardware) -> Profile {
        Profile {
            preserve_container: false,
            container: Container::Mp4,
            codec,
            hardware,
            device: None,
            tag: None,
        }
    }

    #[test]
    fn auto_prefers_codec_then_device_then_software() {
        let p = profile(Codec::Auto, Hardware::Prefer);
        let choices = p
            .candidates_with(|_| Ok(vec!["a".into(), "b".into()]), |_| true)
            .unwrap();
        let order: Vec<_> = choices
            .iter()
            .map(|c| (c.video, c.device.as_deref()))
            .collect();
        let a = Some(Path::new("a"));
        let b = Some(Path::new("b"));
        assert_eq!(
            order,
            [
                ("hevc_vaapi", a),
                ("hevc_vaapi", b),
                ("h264_vaapi", a),
                ("h264_vaapi", b),
                ("libx264", None)
            ]
        );
        assert_eq!(choices[0].tag, Some(HevcTag::Hev1));
        assert_eq!(choices[2].tag, None);
    }

    #[test]
    fn pinned_auto_stays_on_one_device_even_when_hevc_is_missing() {
        let mut p = profile(Codec::Auto, Hardware::Prefer);
        p.device = Some("alias".into());
        let select = |path: Option<&Path>| {
            assert_eq!(path, Some(Path::new("alias")));
            Ok(vec!["gpu".into()])
        };
        let choices = p
            .candidates_with(select, |name| name != "hevc_vaapi")
            .unwrap();
        assert_eq!(choices.len(), 1);
        assert_eq!(choices[0].video, "h264_vaapi");
        assert_eq!(choices[0].device.as_deref(), Some(Path::new("gpu")));
        assert!(
            p.candidates_with(select, |name| !name.ends_with("_vaapi"))
                .is_err()
        );
        p.device = Some("/proc/self/lecturejet-missing-render-node".into());
        assert!(p.candidates().unwrap_err().to_string().contains("VAAPI"));
    }

    #[test]
    fn only_permitted_fallbacks_survive_preflight() {
        let gpu = |_: Option<&Path>| Ok(vec!["gpu".into()]);
        let no_gpu = |_: Option<&Path>| Ok(vec![]);
        let h264 = profile(Codec::H264, Hardware::Prefer);
        let choices = h264.candidates_with(gpu, |n| n != "h264_vaapi").unwrap();
        assert_eq!(choices.len(), 1);
        assert_eq!(choices[0].video, "libx264");
        assert_eq!(
            h264.candidates_with(no_gpu, |_| true).unwrap()[0].video,
            "libx264"
        );
        for (codec, hardware, missing) in [
            (Codec::Hevc, Hardware::Prefer, "hevc_vaapi"),
            (Codec::H264, Hardware::Require, "h264_vaapi"),
        ] {
            let p = profile(codec, hardware);
            assert!(
                p.candidates_with(gpu, |n| n != missing)
                    .unwrap_err()
                    .to_string()
                    .contains(missing)
            );
            assert!(
                p.candidates_with(no_gpu, |_| true)
                    .unwrap_err()
                    .to_string()
                    .contains("/dev/dri")
            );
        }
        assert!(h264.candidates_with(gpu, |n| n != "aac").is_err());
    }

    #[test]
    fn software_profiles_never_probe_or_substitute() {
        let never = |_: Option<&Path>| panic!("unexpected GPU probe");
        let mut p = profile(Codec::Auto, Hardware::Off);
        assert!(p.candidates_with(never, |n| n != "libx264").is_err());
        p.container = Container::Webm;
        p.hardware = Hardware::Prefer;
        assert!(p.candidates_with(never, |n| n != "libvpx").is_err());
        p.codec = Codec::Vp9;
        assert!(p.candidates_with(never, |n| n != "libvpx-vp9").is_err());
        assert!(p.candidates_with(never, |n| n != "libopus").is_err());
        assert_eq!(
            p.candidates_with(never, |_| true).unwrap()[0].video,
            "libvpx-vp9"
        );
    }
}
