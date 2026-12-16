use super::*;

// Filter complete combinations before prompting: a later pinned field (e.g. a
// device or VP9) can constrain even the first question. No encoder probing here.
#[derive(Clone, Copy)]
struct Choice {
    container: Container,
    codec: Codec,
    hardware: Hardware,
}

impl Choice {
    fn compatible(self, device: bool, tag: bool) -> bool {
        use Codec::*;
        let webm = self.container == Container::Webm;
        if tag && (self.container != Container::Mp4 || self.codec != Hevc) {
            return false;
        }
        if device && (webm || self.hardware == Hardware::Off) {
            return false;
        }
        match self.codec {
            Auto => !webm || self.hardware != Hardware::Require,
            H264 => !webm,
            Hevc => !webm && self.hardware != Hardware::Off,
            Vp8 | Vp9 => webm && self.hardware != Hardware::Require,
        }
    }
}

fn pick<T: Copy + PartialEq>(
    choices: &mut Vec<Choice>,
    field: impl Fn(&Choice) -> T,
    prompt: bool,
    show: bool,
    label: &str,
    describe: impl Fn(T) -> String,
) -> Result<T, Error> {
    let mut values = Vec::new();
    for value in choices.iter().map(&field) {
        if !values.contains(&value) {
            values.push(value);
        }
    }
    let value = if show {
        if !prompt {
            values.truncate(1);
        }
        wizard::choose(label, &values, describe)?
    } else {
        values[0]
    };
    choices.retain(|c| field(c) == value);
    Ok(value)
}

impl RenderArgs {
    pub(super) fn resolve(self, cfg: Config, terminal: bool, json: bool) -> Result<Render, Error> {
        let usage = |msg: &str| Error::new(ErrorKind::Usage, json, msg);
        let prompt = self.analysis.prompt(terminal, json, true)?;
        let policy = self.analysis.policy(&cfg, json)?;
        let mut container = self.container.or(cfg.container);
        let codec = self.video_codec.or(cfg.video_codec);
        let hardware = self.hardware.or(cfg.hardware);
        let mut hevc_tag = self.hevc_tag.or(cfg.hevc_tag);
        let mut vaapi_device = self.vaapi_device.or_else(|| cfg.vaapi_device.clone());
        let output = if self.in_place {
            Some(self.input.clone())
        } else {
            self.output
        };
        if let Some(path) = &output {
            if !self.in_place && path == &self.input {
                return Err(usage("use --in-place to replace the input"));
            }
            let suffix = path
                .extension()
                .and_then(|s| s.to_str())
                .and_then(|s| Container::from_str(s, true).ok())
                .ok_or_else(|| usage("output must end in .mp4, .mkv or .webm"))?;
            if container.is_some_and(|c| c != suffix) {
                return Err(usage("output suffix conflicts with container"));
            }
            container = Some(suffix);
        }
        let stem = self
            .input
            .file_stem()
            .ok_or_else(|| usage("expected an input filename"))?;
        let mut choices = Vec::new();
        for &c in Container::value_variants() {
            for &v in Codec::value_variants() {
                // WebM never asks about hardware. HEVC requires VAAPI even if
                // an explicit preference (rather than requirement) was supplied.
                let policies: &[Hardware] = match hardware.as_ref() {
                    Some(h) => std::slice::from_ref(h),
                    None if c == Container::Webm => &[Hardware::Off],
                    None if v == Codec::Hevc || vaapi_device.is_some() => &[Hardware::Require],
                    None => Hardware::value_variants(),
                };
                for &h in policies {
                    let choice = Choice {
                        container: c,
                        codec: v,
                        hardware: h,
                    };
                    if container.is_none_or(|p| p == c)
                        && codec.is_none_or(|p| p == v)
                        && choice.compatible(vaapi_device.is_some(), hevc_tag.is_some())
                    {
                        choices.push(choice);
                    }
                }
            }
        }
        if choices.is_empty() {
            return Err(usage(
                "incompatible container, video-codec, hardware, vaapi-device or hevc-tag (tags require MP4 HEVC)",
            ));
        }
        let show = terminal && !json;
        if show {
            eprintln!(
                "{}",
                dialoguer::console::style("Encoding plan")
                    .for_stderr()
                    .bold()
            );
        }
        let container = pick(
            &mut choices,
            |c| c.container,
            prompt,
            show,
            "Container",
            wizard::name,
        )?;
        let video_codec = pick(
            &mut choices,
            |c| c.codec,
            prompt,
            show,
            "Video codec",
            |v| wizard::codec(v, container, hardware),
        )?;
        if show && container == Container::Mp4 && video_codec == Codec::Hevc {
            let tags = [HevcTag::Hev1, HevcTag::Hvc1];
            if prompt && hevc_tag.is_none() {
                hevc_tag = Some(wizard::choose("HEVC tag", &tags, wizard::name)?);
            } else {
                wizard::resolved("HEVC tag", &wizard::name(hevc_tag.unwrap_or(HevcTag::Hev1)));
            }
        }
        let devices = if show
            && container != Container::Webm
            && hardware != Some(Hardware::Off)
            && vaapi_device.is_none()
        {
            lecturejet_media::devices()
        } else {
            Vec::new()
        };
        let hardware = pick(
            &mut choices,
            |c| c.hardware,
            prompt,
            show,
            "Hardware",
            |h| {
                if container == Container::Webm {
                    "off (WebM software)".into()
                } else {
                    wizard::hardware(h, vaapi_device.as_deref(), &devices)
                }
            },
        )?;
        if prompt && hardware != Hardware::Off && devices.len() > 1 {
            // Do not pin automatic selection just because a single device is visible.
            vaapi_device = Some(wizard::device(&devices)?);
        }
        let noise_prompt = prompt && self.analysis.rnnoise.or(cfg.rnnoise).is_none();
        let analysis = self.analysis.resolve(&cfg, policy, prompt)?;
        if show {
            if !noise_prompt {
                wizard::resolved(
                    "RNNoise denoising",
                    if analysis.rnnoise { "On" } else { "Off" },
                );
            }
            let audio = if container == Container::Webm {
                "Opus 64"
            } else {
                "AAC 96"
            };
            let stream = analysis
                .audio_stream
                .map(|i| format!("stream {i} → "))
                .unwrap_or_default();
            wizard::resolved("Audio", &format!("{stream}{audio} kb/s • 48 kHz mono"));
        }
        if prompt && self.in_place {
            wizard::confirm_replace()?;
        }
        let output = output.unwrap_or_else(|| {
            let mut name = stem.to_os_string();
            name.push(".out.");
            name.push(container.to_possible_value().unwrap().get_name());
            self.input.with_file_name(name)
        });
        Ok(Render {
            input: self.input,
            output,
            force: self.force,
            in_place: self.in_place,
            analysis,
            container,
            video_codec,
            hardware,
            vaapi_device,
            hevc_tag,
        })
    }
}
