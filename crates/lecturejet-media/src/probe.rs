use crate::{Error, ff};
use ff::{format::context::Input, media::Type};

#[derive(Debug, PartialEq)]
pub struct Selection {
    audio: Binding,
    video: Option<Binding>,
}

impl Selection {
    /// An explicit index is an absolute container stream index, not an audio ordinal.
    pub fn probe(input: &Input, audio_index: Option<usize>) -> Result<Self, Error> {
        let audio = match audio_index {
            Some(index) => input
                .stream(index)
                .ok_or(Error::Invalid("audio stream index out of range"))?,
            None => input
                .streams()
                .best(Type::Audio)
                .ok_or(Error::Invalid("no usable audio stream"))?,
        };
        if audio.parameters().medium() != Type::Audio {
            return Err(Error::Invalid("selected stream is not audio"));
        }

        // Prefer FFmpeg's choice in the same program. If it chose cover art,
        // prefer a default real video and break ties by lowest stream index.
        let video = input
            .streams()
            .related(&audio)
            .best(Type::Video)
            .filter(real_video)
            .or_else(|| {
                input.streams().filter(real_video).min_by_key(|s| {
                    (
                        !s.disposition()
                            .contains(ff::format::stream::Disposition::DEFAULT),
                        s.index(),
                    )
                })
            });
        Ok(Self {
            audio: Binding::read(&audio)?,
            video: video.as_ref().map(Binding::read).transpose()?,
        })
    }

    pub fn validate(&self, input: &Input) -> Result<(), Error> {
        // Never re-run automatic audio selection over an explicit binding.
        if Self::probe(input, Some(self.audio_index()))? != *self {
            return Err(Error::Invalid("selected stream identity changed"));
        }
        Ok(())
    }

    pub fn audio_index(&self) -> usize {
        self.audio.index
    }

    pub fn video_index(&self) -> Option<usize> {
        self.video.as_ref().map(|s| s.index)
    }
}

pub(crate) fn audio_codec(id: ff::codec::Id) -> Result<ff::Codec, Error> {
    match id {
        ff::codec::Id::AAC => ff::decoder::find_by_name("aac"),
        id => ff::decoder::find(id),
    }
    .ok_or(ff::Error::DecoderNotFound.into())
}

pub struct Info {
    pub format: String,
    pub audio: usize,
    pub video: Option<usize>,
    pub audio_decoder: String,
    pub video_decoder: Option<String>,
    pub rate: i32,
    pub time_base: (i32, i32),
    pub id: i32,
}

pub fn inspect(
    path: &std::path::Path,
    index: Option<usize>,
    cancel: std::sync::Arc<std::sync::atomic::AtomicBool>,
) -> Result<Info, Error> {
    let source = crate::Input::open(path)?;
    let input = source.demux(cancel)?;
    let s = Selection::probe(&input, index)?;
    let Media::Audio { sample_rate, .. } = s.audio.media else {
        return Err(Error::Invalid("not audio"));
    };
    source.verify()?;
    Ok(Info {
        format: input.format().name().to_owned(),
        audio: s.audio_index(),
        video: s.video_index(),
        audio_decoder: audio_codec(s.audio.codec)?.name().to_owned(),
        video_decoder: s
            .video
            .as_ref()
            .and_then(|v| ff::decoder::find(v.codec))
            .map(|c| c.name().to_owned()),
        rate: sample_rate,
        time_base: s.audio.time_base,
        id: s.audio.id,
    })
}

#[allow(unsafe_code)]
fn real_video(stream: &ff::Stream<'_>) -> bool {
    if stream.parameters().medium() != Type::Video {
        return false;
    }
    // Stream::disposition truncates flags not exposed by ffmpeg-next, including STILL_IMAGE.
    // SAFETY: the stream borrows the live demux context for this scalar read.
    let flags = unsafe { (*stream.as_ptr()).disposition };
    flags
        & (ff::ffi::AV_DISPOSITION_ATTACHED_PIC
            | ff::ffi::AV_DISPOSITION_TIMED_THUMBNAILS
            | ff::ffi::AV_DISPOSITION_STILL_IMAGE)
        == 0
}

#[derive(Debug, PartialEq)]
struct Binding {
    index: usize,
    id: i32,
    time_base: (i32, i32),
    codec: ff::codec::Id,
    format: i32,
    profile: i32,
    config: Vec<u8>,
    media: Media,
}

#[derive(Debug, PartialEq)]
enum Media {
    Audio { sample_rate: i32, layout: Vec<u8> },
    Video { width: i32, height: i32 },
}

impl Binding {
    #[allow(unsafe_code)]
    fn read(stream: &ff::Stream<'_>) -> Result<Self, Error> {
        let ff::Rational(num, den) = stream.time_base();
        if num <= 0 || den <= 0 {
            return Err(Error::Invalid("invalid stream time base"));
        }
        let parameters = stream.parameters();
        let codec = parameters.id();
        if codec == ff::codec::Id::None {
            return Err(Error::Invalid("unknown stream codec"));
        }
        // SAFETY: parameters keeps the stream's codecpar and its nested buffers alive.
        // Copy only owned data; no pointer or context reference survives probing.
        let p = unsafe { &*parameters.as_ptr() };
        let media = match parameters.medium() {
            Type::Audio if p.sample_rate > 0 && p.ch_layout.nb_channels > 0 => {
                // FFmpeg's round-trippable description includes custom channel ordering
                // without retaining a borrowed AVChannelLayout map.
                let mut layout = vec![0u8; 64];
                loop {
                    // SAFETY: the layout is live and the buffer spans exactly len bytes.
                    let size = unsafe {
                        ff::ffi::av_channel_layout_describe(
                            &p.ch_layout,
                            layout.as_mut_ptr().cast(),
                            layout.len(),
                        )
                    };
                    if size < 0 {
                        return Err(ff::Error::from(size).into());
                    }
                    let needed = size as usize;
                    if needed <= layout.len() {
                        layout.truncate(needed);
                        break;
                    }
                    layout.resize(needed, 0);
                }
                Media::Audio {
                    sample_rate: p.sample_rate,
                    layout,
                }
            }
            Type::Video if p.width > 0 && p.height > 0 => Media::Video {
                width: p.width,
                height: p.height,
            },
            _ => return Err(Error::Invalid("incomplete stream parameters")),
        };
        let config = match p.extradata_size {
            0 => Vec::new(),
            n if n > 0 && !p.extradata.is_null() => {
                // SAFETY: AVCodecParameters owns extradata_size initialized bytes plus padding.
                unsafe { std::slice::from_raw_parts(p.extradata, n as usize) }.to_vec()
            }
            _ => return Err(Error::Invalid("invalid codec configuration")),
        };
        Ok(Self {
            index: stream.index(),
            id: stream.id(),
            time_base: (num, den),
            codec,
            format: p.format,
            profile: p.profile,
            config,
            media,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{io::Cursor, process::Command};

    fn fixture(rate: &str, video: bool) -> Input {
        let mut command = Command::new("ffmpeg");
        command.args([
            "-nostdin",
            "-v",
            "error",
            "-f",
            "lavfi",
            "-i",
            "anullsrc=cl=mono:d=0.1",
        ]);
        if video {
            command.args([
                "-f",
                "lavfi",
                "-i",
                "color=s=32x32:d=0.1",
                "-map",
                "1:v",
                "-c:v",
                "ffv1",
            ]);
        }
        let output = command
            .args([
                "-map",
                "0:a",
                "-map",
                "0:a",
                "-disposition:a:0",
                "0",
                "-disposition:a:1",
                "default",
                "-c:a",
                "pcm_s16le",
                "-ar:a:0",
                rate,
                "-f",
                "matroska",
                "pipe:1",
            ])
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let io = ff::format::context::StreamIo::from_read_seek(Cursor::new(output.stdout)).unwrap();
        ff::format::input_from_stream_with_interrupt(io, None, None, || false).unwrap()
    }

    #[test]
    fn explicit_selection_survives_reprobe_and_detects_parameter_changes() {
        let input = fixture("48000", true);
        let default = Selection::probe(&input, None).unwrap();
        assert_eq!(default.audio_index(), 2);
        assert_eq!(default.video_index(), Some(0));
        let selected = Selection::probe(&input, Some(1)).unwrap();
        assert_eq!(selected.audio_index(), 1);
        assert!(Selection::probe(&input, Some(0)).is_err());
        assert!(Selection::probe(&input, Some(usize::MAX)).is_err());
        drop(input);
        selected.validate(&fixture("48000", true)).unwrap();
        assert!(selected.validate(&fixture("32000", true)).is_err());
    }

    #[test]
    fn audio_only_is_valid_for_analysis() {
        let input = fixture("48000", false);
        let selected = Selection::probe(&input, None).unwrap();
        assert_eq!(selected.audio_index(), 1);
        assert_eq!(selected.video_index(), None);
    }
}
