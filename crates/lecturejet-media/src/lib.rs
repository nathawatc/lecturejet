#![doc = "The sole owner of GStreamer and native media integration."]

use std::any::TypeId;
#[cfg(unix)]
use std::os::fd::AsRawFd;
#[cfg(unix)]
use std::os::unix::fs::FileTypeExt;
use std::path::Path;

use gstreamer as gst;
use gstreamer::prelude::*;
use gstreamer_app as gst_app;
use gstreamer_pbutils::{self as pbutils, prelude::DiscovererStreamInfoExt};
use lecturejet_core::{SAMPLE_RATE, SampleIndex48k, SourceTime};

mod render;
pub use lecturejet_core::CancelToken;
pub use render::{FinalizedMedia, RenderProfile, SoftwareOutput};

/// Sorted DRM render nodes. Discovery is deliberately conservative: a node is only
/// a candidate until a matching VA encoder factory accepts the negotiated graph.
pub fn discover_vaapi_devices() -> Vec<std::path::PathBuf> {
    let mut devices = std::fs::read_dir("/dev/dri")
        .ok()
        .into_iter()
        .flat_map(|entries| entries.flatten())
        .filter_map(|entry| {
            let name = entry.file_name();
            let name = name.to_str()?;
            (name.starts_with("renderD")
                && std::fs::symlink_metadata(entry.path())
                    .map(|metadata| metadata.file_type().is_char_device())
                    .unwrap_or(false))
            .then_some(entry.path())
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

/// A bounded, normalized audio buffer. `start` is a per-channel 48 kHz index.
#[derive(Clone, Debug)]
pub struct AudioChunk {
    start: SampleIndex48k,
    samples: Vec<f32>,
    pts: Option<SourceTime>,
    discont: bool,
}
impl AudioChunk {
    pub fn start(&self) -> SampleIndex48k {
        self.start
    }
    pub fn samples(&self) -> &[f32] {
        &self.samples
    }
    pub fn pts(&self) -> Option<SourceTime> {
        self.pts
    }
    pub fn is_discontinuous(&self) -> bool {
        self.discont
    }
}

/// The media crate owns the native graph; consumers only see domain PCM chunks.
pub trait PcmConsumer {
    fn consume(&mut self, chunk: AudioChunk) -> Result<(), MediaError>;
}

/// Progress is reported only at bounded appsink buffer boundaries.
pub trait ProgressSink {
    fn audio_samples(&mut self, decoded_samples: u64);
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct StreamInfo {
    pub ordinal: usize,
    pub stream_id: Option<String>,
    pub caps: String,
    pub channels: Option<u32>,
    pub rate: Option<u32>,
}

/// Stable identity bound during discovery and required by every later media pass.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct StreamIdentity {
    ordinal: usize,
    stream_id: String,
    caps: String,
}

impl StreamIdentity {
    fn from_info(info: &StreamInfo) -> Result<Self, MediaError> {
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

/// Signed source-to-common-origin offset. Keeping this signed avoids clamping an early track.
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

/// Timestamp conversion used by both analysis and render readers.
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
    uri: String,
    duration: Option<SourceTime>,
    seekable: bool,
    audio: Vec<StreamInfo>,
    video_streams: usize,
    selected_audio: usize,
    selected_audio_identity: StreamIdentity,
    missing_plugins: Vec<String>,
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
    pub fn verify_audio_identity(&self, identity: &StreamIdentity) -> Result<(), MediaError> {
        (identity == &self.selected_audio_identity)
            .then_some(())
            .ok_or(MediaError::AmbiguousStreamBinding)
    }
    pub fn missing_plugins(&self) -> &[String] {
        &self.missing_plugins
    }
}

#[derive(Clone, Debug)]
pub struct Runtime {
    _private: (),
}

impl Runtime {
    pub fn factory_available(&self, name: &str) -> bool {
        gst::ElementFactory::find(name).is_some()
    }

    pub fn initialize() -> Result<Self, MediaError> {
        gst::init().map_err(|e| MediaError::Initialization(e.to_string()))?;
        Ok(Self { _private: () })
    }

    pub fn discover(&self, path: &Path) -> Result<Discovery, MediaError> {
        let metadata = std::fs::metadata(path).map_err(|e| MediaError::Discovery(e.to_string()))?;
        if !metadata.is_file() {
            return Err(MediaError::NotRegularFile);
        }
        let uri = gst::glib::filename_to_uri(path, None)
            .map_err(|e| MediaError::Discovery(e.to_string()))?
            .to_string();
        self.discover_uri(uri)
    }

    /// Discovers through the already-open input descriptor, so pathname replacement cannot
    /// redirect a later media pass to a different inode.
    #[cfg(unix)]
    pub fn discover_file(&self, file: &std::fs::File) -> Result<Discovery, MediaError> {
        let metadata = file
            .metadata()
            .map_err(|e| MediaError::Discovery(e.to_string()))?;
        if !metadata.is_file() {
            return Err(MediaError::NotRegularFile);
        }
        let fd_path = Path::new(&format!("/proc/self/fd/{}", file.as_raw_fd())).to_owned();
        let uri = gst::glib::filename_to_uri(&fd_path, None)
            .map_err(|e| MediaError::Discovery(e.to_string()))?
            .to_string();
        self.discover_uri(uri)
    }

    fn discover_uri(&self, uri: String) -> Result<Discovery, MediaError> {
        let discoverer = pbutils::Discoverer::new(gst::ClockTime::from_seconds(30))
            .map_err(|e| MediaError::Discovery(e.to_string()))?;
        let info = discoverer
            .discover_uri(&uri)
            .map_err(|e| MediaError::Discovery(e.to_string()))?;
        let missing_plugins = info
            .missing_elements_installer_details()
            .into_iter()
            .map(|v| v.to_string())
            .collect::<Vec<_>>();
        let audio = info
            .audio_streams()
            .into_iter()
            .enumerate()
            .map(|(ordinal, stream)| {
                let caps = stream.caps().map(|c| c.to_string()).unwrap_or_default();
                StreamInfo {
                    ordinal,
                    stream_id: stream.stream_id().map(|v| v.to_string()),
                    channels: Some(stream.channels()),
                    rate: Some(stream.sample_rate()),
                    caps,
                }
            })
            .collect::<Vec<_>>();
        if audio.is_empty() {
            return Err(MediaError::NoAudioStream);
        }
        let mut stream_ids = std::collections::HashSet::with_capacity(audio.len());
        for stream in &audio {
            let Some(stream_id) = &stream.stream_id else {
                return Err(MediaError::AmbiguousStreamBinding);
            };
            if !stream_ids.insert(stream_id) {
                return Err(MediaError::AmbiguousStreamBinding);
            }
            if stream.channels.unwrap_or(0) == 0 {
                return Err(MediaError::UnsupportedAudio(
                    "audio stream has no channels".into(),
                ));
            }
            if stream.rate.unwrap_or(0) == 0 {
                return Err(MediaError::UnsupportedAudio(
                    "audio stream has no sample rate".into(),
                ));
            }
        }
        let duration = info
            .duration()
            .and_then(|d| SourceTime::from_nanos(d.nseconds()));
        let selected_audio_identity = StreamIdentity::from_info(&audio[0])?;
        Ok(Discovery {
            uri,
            duration,
            seekable: info.is_seekable(),
            audio,
            video_streams: info.video_streams().len(),
            selected_audio: 0,
            selected_audio_identity,
            missing_plugins,
        })
    }

    pub fn scan_audio<C: PcmConsumer>(
        &self,
        discovery: &Discovery,
        mode: AudioMode,
        cancel: &CancelToken,
        consumer: &mut C,
    ) -> Result<ScanReceipt, MediaError> {
        self.scan_audio_with_progress(discovery, mode, cancel, consumer, None)
    }

    pub fn scan_audio_with_progress<C: PcmConsumer>(
        &self,
        discovery: &Discovery,
        mode: AudioMode,
        cancel: &CancelToken,
        consumer: &mut C,
        progress: Option<&mut dyn ProgressSink>,
    ) -> Result<ScanReceipt, MediaError> {
        if mode == AudioMode::DenoisedMono && gst::ElementFactory::find("audiornnoise").is_none() {
            return Err(MediaError::RequestedDenoiserUnavailable);
        }
        let (pipeline, appsink) =
            build_audio_pipeline(&discovery.uri, discovery.selected_audio, mode)?;
        pipeline
            .set_state(gst::State::Playing)
            .map_err(|e| MediaError::Pipeline(format!("playing: {e:?}")))?;
        let result = scan_samples(&pipeline, &appsink, cancel, consumer, progress);
        let _ = pipeline.set_state(gst::State::Null);
        result
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ScanReceipt {
    pub samples: u64,
    pub buffers: u64,
}

fn build_audio_pipeline(
    uri: &str,
    selected_audio: usize,
    mode: AudioMode,
) -> Result<(gst::Pipeline, gst_app::AppSink), MediaError> {
    let pipeline = gst::Pipeline::new();
    let playbin = gst::ElementFactory::make("playbin")
        .property("uri", uri)
        .property("current-audio", selected_audio as i32)
        .build()
        .map_err(|e| MediaError::Pipeline(e.to_string()))?;
    // playbin's flags type belongs to the plugin and is not generated by the Rust bindings.
    // Construct the typed GLib value from its registered flags class, keeping only AUDIO.
    let flags = playbin.property_value("flags");
    let flags_class = gst::glib::FlagsClass::with_type(flags.type_())
        .ok_or_else(|| MediaError::Pipeline("playbin flags type is not a flags class".into()))?;
    let audio_flag = flags_class
        .value(0x0000_0002)
        .ok_or_else(|| MediaError::Pipeline("playbin AUDIO flag is unavailable".into()))?
        .to_value(&flags_class);
    playbin.set_property("flags", &audio_flag);
    let filter = gst::Bin::new();
    let convert = gst::ElementFactory::make("audioconvert")
        .build()
        .map_err(|e| MediaError::Pipeline(e.to_string()))?;
    let resample = gst::ElementFactory::make("audioresample")
        .build()
        .map_err(|e| MediaError::Pipeline(e.to_string()))?;
    let caps = gst::Caps::builder("audio/x-raw")
        .field("format", "F32LE")
        .field("layout", "interleaved")
        .field("rate", SAMPLE_RATE as i32)
        .field("channels", 1i32)
        .build();
    let capsfilter = gst::ElementFactory::make("capsfilter")
        .property("caps", &caps)
        .build()
        .map_err(|e| MediaError::Pipeline(e.to_string()))?;
    let sink = gst::ElementFactory::make("appsink")
        .name("lecturejet-audio-sink")
        .property("emit-signals", false)
        .property("sync", false)
        .property("max-buffers", 8u32)
        .property("drop", false)
        .property("wait-on-eos", false)
        .build()
        .map_err(|e| MediaError::Pipeline(e.to_string()))?;
    let noise = if mode == AudioMode::DenoisedMono {
        Some(
            gst::ElementFactory::make("audiornnoise")
                .property("voice-activity-threshold", 0.0f32)
                .build()
                .map_err(|e| MediaError::Pipeline(e.to_string()))?,
        )
    } else {
        None
    };
    filter
        .add_many([&convert, &resample, &capsfilter])
        .map_err(|e| MediaError::Pipeline(e.to_string()))?;
    if let Some(noise) = &noise {
        filter
            .add(noise)
            .map_err(|e| MediaError::Pipeline(e.to_string()))?;
    }
    convert
        .link(&resample)
        .map_err(|e| MediaError::Pipeline(e.to_string()))?;
    resample
        .link(&capsfilter)
        .map_err(|e| MediaError::Pipeline(e.to_string()))?;
    if let Some(noise) = &noise {
        capsfilter
            .link(noise)
            .map_err(|e| MediaError::Pipeline(e.to_string()))?;
    }
    let convert_sink = convert
        .static_pad("sink")
        .ok_or_else(|| MediaError::Pipeline("converter sink missing".into()))?;
    let tail_src = noise
        .as_ref()
        .map_or_else(
            || capsfilter.static_pad("src"),
            |element| element.static_pad("src"),
        )
        .ok_or_else(|| MediaError::Pipeline("audio filter source pad missing".into()))?;
    let ghost_sink = gst::GhostPad::with_target(&convert_sink)
        .map_err(|e| MediaError::Pipeline(e.to_string()))?;
    let ghost_src =
        gst::GhostPad::with_target(&tail_src).map_err(|e| MediaError::Pipeline(e.to_string()))?;
    filter
        .add_pad(&ghost_sink)
        .and_then(|_| filter.add_pad(&ghost_src))
        .map_err(|e| MediaError::Pipeline(e.to_string()))?;
    playbin.set_property("audio-filter", &filter);
    playbin.set_property("audio-sink", &sink);
    pipeline
        .add(&playbin)
        .map_err(|e| MediaError::Pipeline(e.to_string()))?;
    let appsink = sink
        .downcast::<gst_app::AppSink>()
        .map_err(|_| MediaError::Pipeline("audio sink has wrong type".into()))?;
    Ok((pipeline, appsink))
}

fn scan_samples<C: PcmConsumer>(
    pipeline: &gst::Pipeline,
    sink: &gst_app::AppSink,
    cancel: &CancelToken,
    consumer: &mut C,
    mut progress: Option<&mut dyn ProgressSink>,
) -> Result<ScanReceipt, MediaError> {
    let mut next = 0u64;
    let mut origin_nanos = None;
    let mut buffers = 0u64;
    loop {
        if cancel.is_cancelled() {
            return Err(MediaError::Cancelled);
        }
        if let Some(sample) = sink.try_pull_sample(gst::ClockTime::from_mseconds(100)) {
            let buffer = sample
                .buffer()
                .ok_or_else(|| MediaError::Pipeline("sample without buffer".into()))?;
            let map = buffer
                .map_readable()
                .map_err(|_| MediaError::Pipeline("audio buffer is not readable".into()))?;
            let bytes = map.as_slice();
            let (words, remainder) = bytes.as_chunks::<4>();
            if !remainder.is_empty() {
                return Err(MediaError::UnsupportedAudio("unaligned F32 buffer".into()));
            }
            let values = words
                .iter()
                .map(|b| f32::from_le_bytes(*b))
                .collect::<Vec<_>>();
            if values.iter().any(|v| !v.is_finite()) {
                return Err(MediaError::NonFiniteSample);
            }
            if buffers == 0 && buffer.pts().is_none() {
                return Err(MediaError::MissingTimestamp);
            }
            let relative_nanos = buffer
                .pts()
                .map(|pts| {
                    let nanos = pts.nseconds();
                    let origin = *origin_nanos.get_or_insert(nanos);
                    nanos
                        .checked_sub(origin)
                        .ok_or(MediaError::TimestampDiscontinuity)
                })
                .transpose()?;
            let start = relative_nanos
                .map(|nanos| {
                    // Round to nearest sample; an exact half rounds toward the later sample.
                    ((nanos as u128 * SAMPLE_RATE as u128 + 500_000_000) / 1_000_000_000) as u64
                })
                .unwrap_or(next);
            if start < next {
                return Err(MediaError::TimestampDiscontinuity);
            }
            let discont = buffer.flags().contains(gst::BufferFlags::DISCONT) || start > next;
            let chunk = AudioChunk {
                start: SampleIndex48k::new(start),
                samples: values,
                pts: relative_nanos.and_then(SourceTime::from_nanos),
                discont,
            };
            next = start
                .checked_add(chunk.samples.len() as u64)
                .ok_or(MediaError::ArithmeticOverflow)?;
            consumer.consume(chunk)?;
            buffers += 1;
            if let Some(progress) = progress.as_deref_mut() {
                progress.audio_samples(next);
            }
        } else {
            let mut saw_eos = false;
            while let Some(msg) = pipeline
                .bus()
                .and_then(|b| b.timed_pop(gst::ClockTime::ZERO))
            {
                match msg.view() {
                    gst::MessageView::Eos(..) => {
                        saw_eos = true;
                        break;
                    }
                    gst::MessageView::Error(e) => {
                        return Err(MediaError::Pipeline(e.error().to_string()));
                    }
                    _ => {}
                }
            }
            if saw_eos {
                return Ok(ScanReceipt {
                    samples: next,
                    buffers,
                });
            }
            if pipeline.current_state() == gst::State::Null {
                return Err(MediaError::EndOfStream);
            }
        }
    }
}

/// Kept as a compatibility marker for architecture tests; no binding escapes this crate.
pub fn binding_owner_marker() -> usize {
    let _ = TypeId::of::<gst::Element>();
    let _ = TypeId::of::<gst_app::AppSink>();
    let _ = TypeId::of::<gstreamer_audio::AudioInfo>();
    let _ = TypeId::of::<gstreamer_video::VideoInfo>();
    let _ = TypeId::of::<pbutils::Discoverer>();
    let _ = TypeId::of::<gstreamer_allocators::DmaBufAllocator>();
    0
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn timestamp_mapping_preserves_offsets_and_rounds_later_on_ties() {
        let mapper = TimestampMapper::new(PresentationOffset::from_nanos(1_000_000_000));
        assert_eq!(mapper.map(1_250_000_000), Some(250_000_000));
        assert_eq!(mapper.sample_index(1_250_000_000), Some(12_000));
        assert_eq!(mapper.sample_index(999_999_999), None);
        assert_eq!(
            TimestampMapper::new(PresentationOffset::from_nanos(0)).sample_index(10_416_666),
            Some(500)
        );
    }

    #[test]
    fn cancel_token_is_signal_only() {
        let token = CancelToken::new();
        assert!(!token.is_cancelled());
        token.cancel();
        assert!(token.is_cancelled());
    }

    #[derive(Default)]
    struct Collector {
        chunks: Vec<AudioChunk>,
    }
    impl PcmConsumer for Collector {
        fn consume(&mut self, chunk: AudioChunk) -> Result<(), MediaError> {
            self.chunks.push(chunk);
            Ok(())
        }
    }

    #[test]
    fn real_wav_discovery_and_bounded_scan_preserve_sample_identity() {
        let path =
            std::env::temp_dir().join(format!("lecturejet-media-{}.wav", std::process::id()));
        let mut bytes = Vec::new();
        bytes.extend_from_slice(b"RIFF");
        bytes.extend_from_slice(&(36u32 + 960).to_le_bytes());
        bytes.extend_from_slice(b"WAVEfmt ");
        bytes.extend_from_slice(&16u32.to_le_bytes());
        bytes.extend_from_slice(&1u16.to_le_bytes());
        bytes.extend_from_slice(&1u16.to_le_bytes());
        bytes.extend_from_slice(&48_000u32.to_le_bytes());
        bytes.extend_from_slice(&96_000u32.to_le_bytes());
        bytes.extend_from_slice(&2u16.to_le_bytes());
        bytes.extend_from_slice(&16u16.to_le_bytes());
        bytes.extend_from_slice(b"data");
        bytes.extend_from_slice(&960u32.to_le_bytes());
        for i in 0..480u16 {
            bytes.extend_from_slice(&i.to_le_bytes());
        }
        std::fs::write(&path, bytes).unwrap();
        let runtime = Runtime::initialize().unwrap();
        let discovery = runtime.discover(&path).unwrap();
        assert_eq!(discovery.audio.len(), 1);
        assert_eq!(discovery.video_streams, 0);
        let token = CancelToken::new();
        let mut collector = Collector::default();
        let receipt = runtime
            .scan_audio(&discovery, AudioMode::Mono, &token, &mut collector)
            .unwrap();
        assert_eq!(receipt.samples, 480);
        assert!(receipt.buffers > 0);
        assert_eq!(collector.chunks.first().unwrap().start().as_u64(), 0);
        assert_eq!(
            collector
                .chunks
                .iter()
                .map(|c| c.samples().len() as u64)
                .sum::<u64>(),
            480
        );

        let token = CancelToken::new();
        let mut denoised = Collector::default();
        let denoise =
            runtime.scan_audio(&discovery, AudioMode::DenoisedMono, &token, &mut denoised);
        if gst::ElementFactory::find("audiornnoise").is_some() {
            let receipt = denoise.unwrap();
            assert_eq!(receipt.samples, 480);
            assert_eq!(
                denoised
                    .chunks
                    .iter()
                    .map(|c| c.samples().len() as u64)
                    .sum::<u64>(),
                480
            );
            assert_eq!(denoised.chunks.first().unwrap().start().as_u64(), 0);
        } else {
            assert_eq!(denoise, Err(MediaError::RequestedDenoiserUnavailable));
        }
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn normalized_gap_is_reported_without_joining_sample_runs() {
        gst::init().unwrap();
        let pipeline = gst::Pipeline::new();
        let source = gst::ElementFactory::make("appsrc")
            .property("format", gst::Format::Time)
            .build()
            .unwrap();
        let sink = gst::ElementFactory::make("appsink")
            .property("emit-signals", false)
            .property("max-buffers", 8u32)
            .property("drop", false)
            .build()
            .unwrap();
        let caps = gst::Caps::builder("audio/x-raw")
            .field("format", "F32LE")
            .field("layout", "interleaved")
            .field("rate", SAMPLE_RATE as i32)
            .field("channels", 1i32)
            .build();
        source.set_property("caps", &caps);
        pipeline.add_many([&source, &sink]).unwrap();
        source.link(&sink).unwrap();
        let appsrc = source.downcast::<gst_app::AppSrc>().unwrap();
        let appsink = sink.downcast::<gst_app::AppSink>().unwrap();
        pipeline.set_state(gst::State::Playing).unwrap();
        for (pts, discont) in [(0u64, false), (20_000_000, true)] {
            let mut buffer = gst::Buffer::with_size(480 * 4).unwrap();
            {
                let buffer = buffer.get_mut().unwrap();
                buffer.set_pts(gst::ClockTime::from_nseconds(pts));
                if discont {
                    buffer.set_flags(gst::BufferFlags::DISCONT);
                }
                let mut map = buffer.map_writable().unwrap();
                map.as_mut_slice().fill(0);
            }
            appsrc.push_buffer(buffer).unwrap();
        }
        appsrc.end_of_stream().unwrap();
        let mut collector = Collector::default();
        let receipt = scan_samples(
            &pipeline,
            &appsink,
            &CancelToken::new(),
            &mut collector,
            None,
        )
        .unwrap();
        assert_eq!(receipt.samples, 1_440);
        assert_eq!(collector.chunks.len(), 2);
        assert_eq!(collector.chunks[0].start().as_u64(), 0);
        assert!(collector.chunks[1].is_discontinuous());
        assert_eq!(collector.chunks[1].start().as_u64(), 960);
        let _ = pipeline.set_state(gst::State::Null);
    }
}
