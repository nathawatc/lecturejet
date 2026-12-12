use gstreamer as gst;

use lecturejet_core::{SAMPLE_RATE, SampleIndex48k, SourceTime};
#[cfg(unix)]
use std::os::unix::fs::FileTypeExt;

/// Sorted accessible DRM render nodes. Discovery checks that each node is a character
/// device that the current process can open read/write, so restricted nodes do not
/// trigger broken VA routes under `--hardware prefer`.
pub fn discover_vaapi_devices() -> Vec<std::path::PathBuf> {
    let mut devices = std::fs::read_dir("/dev/dri")
        .ok()
        .into_iter()
        .flat_map(|entries| entries.flatten())
        .filter_map(|entry| {
            let name = entry.file_name();
            let name = name.to_str()?;
            let path = entry.path();
            (name.starts_with("renderD")
                && std::fs::symlink_metadata(&path)
                    .map(|metadata| metadata.file_type().is_char_device())
                    .unwrap_or(false)
                && std::fs::OpenOptions::new()
                    .read(true)
                    .write(true)
                    .open(&path)
                    .is_ok())
            .then_some(path)
        })
        .collect::<Vec<_>>();
    devices.sort();
    devices
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AudioMode {
    Mono,
    DenoisedMono,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum MediaError {
    Initialization(String),
    NotRegularFile,
    Discovery(String),
    MissingPlugin(String),
    NoAudioStream,
    NoVideoStream,
    AmbiguousStreamBinding,
    UnsupportedAudio(String),
    RequestedDenoiserUnavailable,
    Pipeline(String),
    Cancelled,
    EndOfStream,
    MissingTimestamp,
    TimestampDiscontinuity,
    NonFiniteSample,
    ArithmeticOverflow,
    TooManyCuts,
    VaapiUnavailable,
    VaapiDevice(String),
}
impl std::fmt::Display for MediaError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{self:?}")
    }
}
impl std::error::Error for MediaError {}

#[derive(Clone, Copy, Debug)]
pub struct AudioChunk<'a> {
    pub(crate) start: SampleIndex48k,
    pub(crate) samples: &'a [f32],
    pub(crate) pts: Option<SourceTime>,
    pub(crate) discont: bool,
}
impl<'a> AudioChunk<'a> {
    pub fn start(&self) -> SampleIndex48k {
        self.start
    }
    pub fn samples(&self) -> &'a [f32] {
        self.samples
    }
    pub fn pts(&self) -> Option<SourceTime> {
        self.pts
    }
    pub fn is_discontinuous(&self) -> bool {
        self.discont
    }
}
pub trait PcmConsumer {
    fn consume(&mut self, chunk: AudioChunk<'_>) -> Result<(), MediaError>;
}
pub trait ProgressSink {
    fn discovery_duration(&mut self, _total_samples: Option<u64>) {}
    fn audio_samples(&mut self, decoded_samples: u64);
    fn render_progress(&mut self, _source_samples: u64, _kept_samples: u64, _video_frames: u64) {}
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct StreamInfo {
    pub ordinal: usize,
    pub stream_id: Option<String>,
    pub caps: String,
    pub channels: Option<u32>,
    pub rate: Option<u32>,
}
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct StreamIdentity {
    ordinal: usize,
    stream_id: String,
    caps: String,
}
impl StreamIdentity {
    pub(crate) fn from_info(info: &StreamInfo) -> Result<Self, MediaError> {
        Ok(Self {
            ordinal: info.ordinal,
            stream_id: info
                .stream_id
                .clone()
                .ok_or(MediaError::AmbiguousStreamBinding)?,
            caps: info.caps.clone(),
        })
    }
    pub fn ordinal(&self) -> usize {
        self.ordinal
    }
    pub fn stream_id(&self) -> &str {
        &self.stream_id
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PresentationOffset(i128);
impl PresentationOffset {
    pub const fn from_nanos(nanos: i128) -> Self {
        Self(nanos)
    }
    pub const fn as_nanos(self) -> i128 {
        self.0
    }
    pub fn map(self, timestamp: i128) -> Option<i128> {
        timestamp.checked_sub(self.0)
    }
}
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct TimestampMapper {
    origin: i128,
}
impl TimestampMapper {
    pub const fn new(origin: PresentationOffset) -> Self {
        Self { origin: origin.0 }
    }
    pub fn map(self, timestamp: i128) -> Option<i128> {
        timestamp.checked_sub(self.origin)
    }
    pub fn sample_index(self, timestamp: i128) -> Option<u64> {
        let relative = self.map(timestamp)?;
        if relative < 0 {
            return None;
        }
        let scaled = (relative as u128).checked_mul(SAMPLE_RATE as u128)?;
        u64::try_from((scaled + 500_000_000) / 1_000_000_000).ok()
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Discovery {
    pub(crate) uri: String,
    pub(crate) duration: Option<SourceTime>,
    pub(crate) seekable: bool,
    pub(crate) audio: Vec<StreamInfo>,
    pub(crate) video_streams: usize,
    pub(crate) selected_audio: usize,
    pub(crate) selected_audio_identity: StreamIdentity,
    pub(crate) missing_plugins: Vec<String>,
}
impl Discovery {
    pub(crate) fn uri(&self) -> &str {
        &self.uri
    }
    pub fn duration(&self) -> Option<SourceTime> {
        self.duration
    }
    pub fn seekable(&self) -> bool {
        self.seekable
    }
    pub fn audio_streams(&self) -> &[StreamInfo] {
        &self.audio
    }
    pub fn video_stream_count(&self) -> usize {
        self.video_streams
    }
    pub fn selected_audio(&self) -> &StreamInfo {
        &self.audio[self.selected_audio]
    }
    pub fn selected_audio_identity(&self) -> &StreamIdentity {
        &self.selected_audio_identity
    }
    pub fn missing_plugins(&self) -> &[String] {
        &self.missing_plugins
    }
}

#[derive(Clone, Debug)]
pub struct Runtime {
    pub(crate) _private: (),
}
impl Runtime {
    pub fn factory_available(&self, name: &str) -> bool {
        gst::ElementFactory::find(name).is_some()
    }
    pub fn initialize() -> Result<Self, MediaError> {
        gst::init().map_err(|e| MediaError::Initialization(e.to_string()))?;
        Ok(Self { _private: () })
    }
}
