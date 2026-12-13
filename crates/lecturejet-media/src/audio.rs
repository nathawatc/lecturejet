use crate::{
    AudioChunk, AudioMode, CancelToken, Discovery, MediaError, PcmConsumer, ProgressSink, Runtime,
};
use gstreamer as gst;
use gstreamer::prelude::*;
use gstreamer_app as gst_app;
use lecturejet_core::{SAMPLE_RATE, SampleIndex48k};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ScanReceipt {
    pub samples: u64,
    pub buffers: u64,
}
impl Runtime {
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
pub(crate) fn mono_f32_caps() -> gst::Caps {
    gst::Caps::builder("audio/x-raw")
        .field("format", "F32LE")
        .field("layout", "interleaved")
        .field("rate", SAMPLE_RATE as i32)
        .field("channels", 1i32)
        .build()
}

pub(crate) fn build_audio_filter_bin(mode: AudioMode) -> Result<gst::Bin, MediaError> {
    let filter = gst::Bin::new();
    let convert = gst::ElementFactory::make("audioconvert")
        .build()
        .map_err(|e| MediaError::Pipeline(e.to_string()))?;
    let resample = gst::ElementFactory::make("audioresample")
        .build()
        .map_err(|e| MediaError::Pipeline(e.to_string()))?;
    let caps = mono_f32_caps();
    let capsfilter = gst::ElementFactory::make("capsfilter")
        .property("caps", &caps)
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
    Ok(filter)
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
    let flags = playbin.property_value("flags");
    let flags_class = gst::glib::FlagsClass::with_type(flags.type_())
        .ok_or_else(|| MediaError::Pipeline("playbin flags type is not a flags class".into()))?;
    let audio_flag = flags_class
        .value(0x0000_0002)
        .ok_or_else(|| MediaError::Pipeline("playbin AUDIO flag is unavailable".into()))?
        .to_value(&flags_class);
    playbin.set_property("flags", &audio_flag);
    let video_sink = gst::ElementFactory::make("fakesink")
        .name("lecturejet-audio-video-sink")
        .property("async", false)
        .property("sync", false)
        .property("enable-last-sample", false)
        .build()
        .map_err(|e| MediaError::Pipeline(e.to_string()))?;
    let filter = build_audio_filter_bin(mode)?;
    let sink = gst::ElementFactory::make("appsink")
        .name("lecturejet-audio-sink")
        .property("emit-signals", false)
        .property("sync", false)
        .property("max-buffers", 8u32)
        .property("max-bytes", MAX_AUDIO_APPSINK_BYTES)
        .property("drop", false)
        .property("wait-on-eos", false)
        .build()
        .map_err(|e| MediaError::Pipeline(e.to_string()))?;
    playbin.set_property("audio-filter", &filter);
    playbin.set_property("audio-sink", &sink);
    playbin.set_property("video-sink", &video_sink);
    pipeline
        .add(&playbin)
        .map_err(|e| MediaError::Pipeline(e.to_string()))?;
    let appsink = sink
        .downcast::<gst_app::AppSink>()
        .map_err(|_| MediaError::Pipeline("audio sink has wrong type".into()))?;
    Ok((pipeline, appsink))
}
/// Maximum PTS quantization jitter (2 ms at 48 kHz) tolerated on contiguous
/// (non-DISCONT) audio buffers from millisecond-quantized containers like Matroska.
const CONTIGUOUS_PTS_JITTER_SAMPLES: u64 = 96;
const MAX_AUDIO_APPSINK_BYTES: u64 = 4 * 1024 * 1024;

pub(crate) fn align_audio_sample_start(
    mapped: Option<u64>,
    next: u64,
    discont: bool,
) -> Result<u64, MediaError> {
    let Some(mapped) = mapped else {
        return Ok(next);
    };
    if !discont && mapped.abs_diff(next) <= CONTIGUOUS_PTS_JITTER_SAMPLES {
        return Ok(next);
    }
    if mapped < next {
        return Err(MediaError::TimestampDiscontinuity);
    }
    Ok(mapped)
}

pub(crate) fn scan_samples<C: PcmConsumer>(
    pipeline: &gst::Pipeline,
    sink: &gst_app::AppSink,
    cancel: &CancelToken,
    consumer: &mut C,
    mut progress: Option<&mut dyn ProgressSink>,
) -> Result<ScanReceipt, MediaError> {
    let mut next = 0u64;
    let mut origin_nanos = None;
    let mut buffers = 0u64;
    let mut scratch = Vec::new();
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
            scratch.clear();
            scratch.reserve(words.len());
            for word in words {
                let value = f32::from_le_bytes(*word);
                if !value.is_finite() {
                    return Err(MediaError::NonFiniteSample);
                }
                scratch.push(value);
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
            let mapped = relative_nanos.map(|nanos| {
                ((nanos as u128 * SAMPLE_RATE as u128 + 500_000_000) / 1_000_000_000) as u64
            });
            let buffer_discont = buffers > 0 && buffer.flags().contains(gst::BufferFlags::DISCONT);
            let start = align_audio_sample_start(mapped, next, buffer_discont)?;
            let discont = buffer.flags().contains(gst::BufferFlags::DISCONT) || start > next;
            let chunk = AudioChunk {
                start: SampleIndex48k::new(start),
                samples: &scratch,
                discont,
            };
            next = start
                .checked_add(chunk.samples().len() as u64)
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
