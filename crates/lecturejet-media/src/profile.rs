use crate::{Error, devices};
use std::path::PathBuf;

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
        if self.hardware != Hardware::Off {
            let nodes = match &self.device {
                Some(p) => {
                    let canonical = p.canonicalize()?;
                    if !devices().contains(&canonical) {
                        return Err(Error::Invalid("requested VAAPI render node is unavailable"));
                    }
                    vec![canonical]
                }
                None => devices(),
            };
            for (codec, video) in [(Hevc, "hevc_vaapi"), (H264, "h264_vaapi")] {
                if self.codec != Auto && self.codec != codec {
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
        if self.device.is_none() && self.hardware != Hardware::Require && self.codec != Hevc {
            choices.push(ResolvedProfile {
                format,
                video: "libx264",
                audio: "aac",
                device: None,
                tag: None,
            });
        }
        if choices.is_empty() {
            return Err(Error::Invalid("no usable VAAPI device"));
        }
        Ok(choices)
    }
}
