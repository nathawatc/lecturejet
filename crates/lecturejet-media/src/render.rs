use std::collections::VecDeque;
use std::fs::File;
use std::os::fd::AsRawFd;
use std::path::PathBuf;

use gstreamer as gst;
use gstreamer::prelude::*;
use gstreamer_app as gst_app;
use lecturejet_core::{EditPlan, SAMPLE_RATE, SampleIndex48k};

use crate::{
    AudioMode, CancelToken, Discovery, MediaError, PresentationOffset, ProgressSink, Runtime,
    TimestampMapper, discover_vaapi_devices,
};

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
    pub fn into_file(mut self) -> File {
        self.file
            .take()
            .expect("finalized media owns its output file")
    }
}

#[derive(Debug)]
struct VideoFrame {
    buffer: gst::Buffer,
    pts: gst::ClockTime,
    duration: Option<gst::ClockTime>,
}

impl Runtime {
    pub fn qualify_profile(&self, profile: RenderProfile) -> Result<RenderProfile, MediaError> {
        for factory in [
            "playbin",
            "appsink",
            "appsrc",
            "fdsink",
            "audioconvert",
            "audioresample",
            "videoconvert",
        ] {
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

    pub fn qualify_software(
        &self,
        discovery: &Discovery,
        profile: RenderProfile,
    ) -> Result<RenderProfile, MediaError> {
        if discovery.video_stream_count() == 0 {
            return Err(MediaError::NoVideoStream);
        }
        self.qualify_profile(profile)
    }

    pub fn render(
        &self,
        discovery: &Discovery,
        plan: &EditPlan,
        profile: RenderProfile,
        output: File,
        cancel: &CancelToken,
    ) -> Result<FinalizedMedia, MediaError> {
        self.render_with_progress(discovery, plan, profile, output, cancel, None)
    }

    pub fn render_with_progress(
        &self,
        discovery: &Discovery,
        plan: &EditPlan,
        profile: RenderProfile,
        output: File,
        cancel: &CancelToken,
        mut progress: Option<&mut dyn ProgressSink>,
    ) -> Result<FinalizedMedia, MediaError> {
        let profile = self.qualify_software(discovery, profile)?;
        if plan.kept_samples() == 0 {
            return Err(MediaError::ArithmeticOverflow);
        }
        let (input, audio_sink, video_sink) = build_input(discovery, profile.audio)?;
        let _input_shutdown = PipelineShutdown(input.clone());
        input
            .set_state(gst::State::Playing)
            .map_err(|e| MediaError::Pipeline(format!("input playing: {e:?}")))?;

        let (mut pending_audio, mut pending_video) =
            pull_initial_pair(&audio_sink, &video_sink, &input, cancel)?;
        let first_audio = pending_audio
            .pop_front()
            .expect("pull_initial_pair returns at least one audio sample");
        let first_video = pending_video
            .pop_front()
            .expect("pull_initial_pair returns at least one video sample");
        let audio_caps = first_audio
            .caps()
            .ok_or_else(|| MediaError::Pipeline("audio sample has no caps".into()))?;
        let video_caps = first_video
            .caps()
            .ok_or_else(|| MediaError::Pipeline("video sample has no caps".into()))?;
        let output_graph = build_output(audio_caps, video_caps, output.as_raw_fd(), &profile)?;
        let _output_shutdown = PipelineShutdown(output_graph.pipeline.clone());
        let (audio_src, video_src) = output_graph.sources;
        output_graph
            .pipeline
            .set_state(gst::State::Playing)
            .map_err(|e| MediaError::Pipeline(format!("output playing: {e:?}")))?;

        let audio_origin = first_audio
            .buffer()
            .and_then(|b| b.pts())
            .ok_or(MediaError::MissingTimestamp)?;
        let video_origin = first_video
            .buffer()
            .and_then(|b| b.pts())
            .ok_or(MediaError::MissingTimestamp)?;
        let common_origin = audio_origin.min(video_origin);
        let audio_offset = signed_delta(audio_origin, common_origin)?;
        let audio_mapper = TimestampMapper::new(PresentationOffset::from_nanos(
            audio_origin.nseconds() as i128,
        ));

        let mut audio_samples = 0u64;
        let mut next_audio_sample = 0u64;
        let mut video_frames = 0u64;
        let mut last_video_duration = first_video.buffer().and_then(|buffer| buffer.duration());
        push_audio_sample(
            &first_audio,
            &audio_src,
            plan,
            audio_mapper,
            audio_offset,
            &mut next_audio_sample,
            &mut audio_samples,
        )?;

        let mut previous = VideoFrame {
            buffer: first_video
                .buffer()
                .ok_or_else(|| MediaError::Pipeline("video sample without buffer".into()))?
                .copy(),
            pts: video_origin,
            duration: last_video_duration,
        };
        let mut input_audio_eos = false;
        let mut input_video_eos = false;
        let mut output_eos_seen = false;
        loop {
            if cancel.is_cancelled() {
                stop_pair(&input, &output_graph.pipeline);
                return Err(MediaError::Cancelled);
            }
            let pull_audio =
                !input_audio_eos && audio_src.current_level_bytes() < audio_src.max_bytes();
            let pull_video =
                !input_video_eos && video_src.current_level_bytes() < video_src.max_bytes();
            let mut progressed = false;
            if pull_audio {
                let sample = pending_audio
                    .pop_front()
                    .or_else(|| audio_sink.try_pull_sample(gst::ClockTime::from_mseconds(5)));
                if let Some(sample) = sample {
                    push_audio_sample(
                        &sample,
                        &audio_src,
                        plan,
                        audio_mapper,
                        audio_offset,
                        &mut next_audio_sample,
                        &mut audio_samples,
                    )
                    .map_err(|error| enrich_output_error(&output_graph.pipeline, error))?;
                    progressed = true;
                } else if audio_sink.is_eos() {
                    input_audio_eos = true;
                    audio_src.end_of_stream().map_err(|e| {
                        enrich_output_error(
                            &output_graph.pipeline,
                            MediaError::Pipeline(format!("audio EOS: {e:?}")),
                        )
                    })?;
                }
            }
            if pull_video {
                let sample = pending_video
                    .pop_front()
                    .or_else(|| video_sink.try_pull_sample(gst::ClockTime::from_mseconds(5)));
                if let Some(sample) = sample {
                    let buffer = sample.buffer().ok_or_else(|| {
                        MediaError::Pipeline("video sample without buffer".into())
                    })?;
                    let pts = buffer.pts().ok_or(MediaError::MissingTimestamp)?;
                    if let Some(delta) = pts.nseconds().checked_sub(previous.pts.nseconds())
                        && delta > 0
                    {
                        last_video_duration = Some(gst::ClockTime::from_nseconds(delta));
                    }
                    emit_video_interval(
                        &mut previous,
                        pts,
                        &video_src,
                        plan,
                        audio_origin,
                        common_origin,
                        &mut video_frames,
                    )
                    .map_err(|error| enrich_output_error(&output_graph.pipeline, error))?;
                    previous = VideoFrame {
                        buffer: buffer.copy(),
                        pts,
                        duration: buffer.duration(),
                    };
                    progressed = true;
                } else if video_sink.is_eos() {
                    input_video_eos = true;
                    emit_video_final(
                        &mut previous,
                        last_video_duration,
                        &video_src,
                        plan,
                        audio_origin,
                        common_origin,
                        &mut video_frames,
                    )
                    .map_err(|error| enrich_output_error(&output_graph.pipeline, error))?;
                    video_src.end_of_stream().map_err(|e| {
                        enrich_output_error(
                            &output_graph.pipeline,
                            MediaError::Pipeline(format!("video EOS: {e:?}")),
                        )
                    })?;
                }
            }
            if !pull_audio && !pull_video && !(input_audio_eos && input_video_eos) {
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            if progressed && let Some(progress) = progress.as_deref_mut() {
                progress.render_progress(next_audio_sample, audio_samples, video_frames);
            }
            match poll_bus(&output_graph.pipeline) {
                Some(BusEvent::Error(error)) => return Err(MediaError::Pipeline(error)),
                Some(BusEvent::Eos) => output_eos_seen = true,
                None => {}
            }
            if input_audio_eos && input_video_eos {
                break;
            }
            if !progressed && let Some(error) = bus_error(&input) {
                return Err(MediaError::Pipeline(error));
            }
        }
        if !output_eos_seen {
            wait_output_eos(&output_graph.pipeline, cancel)?;
        }
        stop_pair(&input, &output_graph.pipeline);
        if video_frames == 0 {
            return Err(MediaError::NoVideoStream);
        }
        output
            .sync_all()
            .map_err(|e| MediaError::Pipeline(e.to_string()))?;
        Ok(FinalizedMedia {
            file: Some(output),
            audio_samples,
            video_frames,
        })
    }
}

fn build_input(
    discovery: &Discovery,
    mode: AudioMode,
) -> Result<(gst::Pipeline, gst_app::AppSink, gst_app::AppSink), MediaError> {
    let pipeline = gst::Pipeline::new();
    let playbin = gst::ElementFactory::make("playbin")
        .property("uri", discovery.uri())
        .property("current-audio", discovery.selected_audio().ordinal as i32)
        .build()
        .map_err(|e| MediaError::Pipeline(e.to_string()))?;
    let audio = gst::ElementFactory::make("appsink")
        .name("lecturejet-render-audio")
        .property("emit-signals", false)
        .property("sync", false)
        .property("max-buffers", 8u32)
        .property("drop", false)
        .build()
        .map_err(|e| MediaError::Pipeline(e.to_string()))?
        .downcast::<gst_app::AppSink>()
        .map_err(|_| MediaError::Pipeline("audio sink type".into()))?;
    let video = gst::ElementFactory::make("appsink")
        .name("lecturejet-render-video")
        .property("emit-signals", false)
        .property("sync", false)
        .property("max-buffers", 4u32)
        .property("drop", false)
        .build()
        .map_err(|e| MediaError::Pipeline(e.to_string()))?
        .downcast::<gst_app::AppSink>()
        .map_err(|_| MediaError::Pipeline("video sink type".into()))?;
    let audio_caps = gst::Caps::builder("audio/x-raw")
        .field("format", "F32LE")
        .field("layout", "interleaved")
        .field("rate", SAMPLE_RATE as i32)
        .field("channels", 1i32)
        .build();
    audio.set_caps(Some(&audio_caps));
    let audio_filter = crate::audio::build_audio_filter_bin(mode)?;
    playbin.set_property("audio-filter", &audio_filter);
    playbin.set_property("audio-sink", &audio);
    playbin.set_property("video-sink", &video);
    pipeline
        .add(&playbin)
        .map_err(|e| MediaError::Pipeline(e.to_string()))?;
    Ok((pipeline, audio, video))
}

struct PipelineShutdown(gst::Pipeline);

impl Drop for PipelineShutdown {
    fn drop(&mut self) {
        let _ = self.0.set_state(gst::State::Null);
    }
}

struct OutputGraph {
    pipeline: gst::Pipeline,
    sources: (gst_app::AppSrc, gst_app::AppSrc),
}

fn build_output(
    audio_caps: &gst::CapsRef,
    video_caps: &gst::CapsRef,
    fd: i32,
    profile: &RenderProfile,
) -> Result<OutputGraph, MediaError> {
    let output = profile.output;
    let pipeline = gst::Pipeline::new();
    let audio_src = make_src("audio-input", audio_caps, 4_000_000)?;
    let video_src = make_src("video-input", video_caps, 32_000_000)?;
    let audio_queue = make_element("queue")?;
    audio_queue.set_property("max-size-buffers", 8u32);
    let video_queue = make_element("queue")?;
    video_queue.set_property("max-size-buffers", 4u32);
    let audio_convert = make_element("audioconvert")?;
    let video_convert = make_element("videoconvert")?;
    let va_upload = if output.is_va() {
        resolve_va_factory("postproc", profile.vaapi_device.as_deref())
            .map(|factory| make_element(&factory))
            .transpose()?
    } else {
        None
    };
    let (audio_encoder, audio_parser, video_encoder, video_parser, mux) = match output {
        SoftwareOutput::WebmVp8Opus => (
            make_element("opusenc")?,
            None,
            make_element("vp8enc")?,
            None,
            make_element(output.mux_factory())?,
        ),
        SoftwareOutput::WebmVp9Opus => (
            make_element("opusenc")?,
            None,
            make_element("vp9enc")?,
            None,
            make_element(output.mux_factory())?,
        ),
        SoftwareOutput::Mp4H264Aac | SoftwareOutput::MkvH264Aac => (
            make_element("faac")?,
            Some(make_element("aacparse")?),
            make_element("openh264enc")?,
            Some(make_element("h264parse")?),
            make_element(output.mux_factory())?,
        ),
        SoftwareOutput::VaH264Aac | SoftwareOutput::VaMkvH264Aac => {
            let factory = resolve_va_factory("h264enc", profile.vaapi_device.as_deref())
                .ok_or(MediaError::VaapiUnavailable)?;
            (
                make_element("faac")?,
                Some(make_element("aacparse")?),
                make_element(&factory)?,
                Some(make_element("h264parse")?),
                make_element(output.mux_factory())?,
            )
        }
        SoftwareOutput::VaHevcAac | SoftwareOutput::VaMkvHevcAac => {
            let factory = resolve_va_factory("h265enc", profile.vaapi_device.as_deref())
                .ok_or(MediaError::VaapiUnavailable)?;
            (
                make_element("faac")?,
                Some(make_element("aacparse")?),
                make_element(&factory)?,
                Some(make_element("h265parse")?),
                make_element(output.mux_factory())?,
            )
        }
    };
    let sink = make_element("fdsink")?;
    sink.set_property("fd", fd);
    let mut elements = vec![
        audio_src.clone().upcast::<gst::Element>(),
        video_src.clone().upcast::<gst::Element>(),
        audio_queue.clone(),
        video_queue.clone(),
        audio_convert.clone(),
        video_convert.clone(),
        audio_encoder.clone(),
        video_encoder.clone(),
        mux.clone(),
        sink.clone(),
    ];
    if let Some(parser) = &audio_parser {
        elements.push(parser.clone());
    }
    if let Some(parser) = &video_parser {
        elements.push(parser.clone());
    }
    if let Some(upload) = &va_upload {
        elements.push(upload.clone());
    }
    pipeline
        .add_many(&elements)
        .map_err(|e| MediaError::Pipeline(e.to_string()))?;
    let mut audio_chain = vec![
        audio_src.upcast_ref(),
        &audio_queue,
        &audio_convert,
        &audio_encoder,
    ];
    if let Some(parser) = &audio_parser {
        audio_chain.push(parser);
    }
    audio_chain.push(&mux);
    gst::Element::link_many(audio_chain).map_err(|e| MediaError::Pipeline(e.to_string()))?;
    let mut video_chain = vec![video_src.upcast_ref(), &video_queue, &video_convert];
    if let Some(upload) = &va_upload {
        video_chain.push(upload);
    }
    video_chain.push(&video_encoder);
    if let Some(parser) = &video_parser {
        video_chain.push(parser);
    }
    video_chain.push(&mux);
    gst::Element::link_many(video_chain).map_err(|e| MediaError::Pipeline(e.to_string()))?;
    mux.link(&sink)
        .map_err(|e| MediaError::Pipeline(e.to_string()))?;
    Ok(OutputGraph {
        pipeline,
        sources: (audio_src, video_src),
    })
}

fn make_src(
    name: &str,
    caps: &gst::CapsRef,
    max_bytes: u64,
) -> Result<gst_app::AppSrc, MediaError> {
    let source = gst::ElementFactory::make("appsrc")
        .name(name)
        .property("format", gst::Format::Time)
        .property("is-live", false)
        .property("block", false)
        .property("max-bytes", max_bytes)
        .build()
        .map_err(|e| MediaError::Pipeline(e.to_string()))?
        .downcast::<gst_app::AppSrc>()
        .map_err(|_| MediaError::Pipeline("appsrc type".into()))?;
    source.set_caps(Some(&caps.to_owned()));
    Ok(source)
}

fn push_audio_sample(
    sample: &gst::Sample,
    source: &gst_app::AppSrc,
    plan: &EditPlan,
    mapper: TimestampMapper,
    audio_offset: i128,
    next_sample: &mut u64,
    count: &mut u64,
) -> Result<(), MediaError> {
    let buffer = sample
        .buffer()
        .ok_or_else(|| MediaError::Pipeline("audio buffer".into()))?;
    let mapped = buffer
        .pts()
        .map(|pts| {
            mapper
                .sample_index(pts.nseconds() as i128)
                .ok_or(MediaError::TimestampDiscontinuity)
        })
        .transpose()?;
    let discont = *next_sample > 0 && buffer.flags().contains(gst::BufferFlags::DISCONT);
    let start = crate::audio::align_audio_sample_start(mapped, *next_sample, discont)?;
    let map = buffer
        .map_readable()
        .map_err(|_| MediaError::Pipeline("audio map".into()))?;
    let bytes = map.as_slice();
    if !bytes.len().is_multiple_of(4) {
        return Err(MediaError::UnsupportedAudio("unaligned F32 buffer".into()));
    }
    let samples = bytes.len() / 4;
    if samples == 0 {
        return Ok(());
    }
    let buffer_end = start
        .checked_add(samples as u64)
        .ok_or(MediaError::ArithmeticOverflow)?;
    *next_sample = buffer_end;
    let intervals = plan.intervals();
    let first = intervals.partition_point(|interval| interval.source().end().as_u64() <= start);
    for interval in &intervals[first..] {
        if interval.source().start().as_u64() >= buffer_end {
            break;
        }
        let begin = interval.source().start().as_u64().max(start);
        let end = interval.source().end().as_u64().min(buffer_end);
        if begin >= end {
            continue;
        }
        let from = ((begin - start) as usize) * 4;
        let to = ((end - start) as usize) * 4;
        let output_sample = SampleIndex48k::new(
            interval
                .output_start()
                .as_u64()
                .checked_add(begin - interval.source().start().as_u64())
                .ok_or(MediaError::ArithmeticOverflow)?,
        );
        let mut out = gst::Buffer::with_size(to - from)
            .map_err(|_| MediaError::Pipeline("audio buffer".into()))?;
        {
            let writable = out
                .get_mut()
                .ok_or_else(|| MediaError::Pipeline("audio writable".into()))?;
            let timestamp = audio_offset
                .checked_add(i128::from(output_nanos(output_sample)?))
                .ok_or(MediaError::ArithmeticOverflow)?;
            writable.set_pts(gst::ClockTime::from_nseconds(
                u64::try_from(timestamp).map_err(|_| MediaError::ArithmeticOverflow)?,
            ));
            writable.set_duration(gst::ClockTime::from_nseconds(output_nanos(
                SampleIndex48k::new(end - begin),
            )?));
            let mut dst = writable
                .map_writable()
                .map_err(|_| MediaError::Pipeline("audio output map".into()))?;
            dst.as_mut_slice().copy_from_slice(&bytes[from..to]);
        }
        source
            .push_buffer(out)
            .map_err(|e| MediaError::Pipeline(format!("audio push: {e:?}")))?;
        *count = count
            .checked_add(end - begin)
            .ok_or(MediaError::ArithmeticOverflow)?;
    }
    Ok(())
}

fn map_video_interval_timing(
    start: u64,
    end: u64,
    plan: &EditPlan,
    audio_origin: gst::ClockTime,
    common_origin: gst::ClockTime,
) -> Result<Option<(u64, u64)>, MediaError> {
    if end <= start {
        return Err(MediaError::TimestampDiscontinuity);
    }
    let audio_origin_ns = audio_origin.nseconds();
    // Video may legitimately begin before the first audio sample. It is outside the
    // audio edit coordinate space, so any portion before `audio_origin` is preserved verbatim.
    if end <= audio_origin_ns {
        let pts = signed_nanos(start, common_origin)?;
        let duration = end
            .checked_sub(start)
            .ok_or(MediaError::ArithmeticOverflow)?;
        let pts = u64::try_from(pts).map_err(|_| MediaError::TimestampDiscontinuity)?;
        return Ok(Some((pts, duration)));
    }
    let pre_audio_nanos = audio_origin_ns.saturating_sub(start);
    let audio_start = signed_nanos(start, audio_origin)?;
    let audio_end = signed_nanos(end, audio_origin)?;
    let begin = sample_floor(audio_start)?;
    let finish = sample_ceil(audio_end)?;
    let (removed, post_audio_nanos) = if finish > begin {
        let mapped_start = map_video_sample(plan, begin)?;
        let mapped_end = map_video_sample(plan, finish)?;
        let removed = i128::from(output_nanos(SampleIndex48k::new(begin))?)
            .checked_sub(i128::from(output_nanos(mapped_start)?))
            .ok_or(MediaError::ArithmeticOverflow)?;
        let post = output_nanos(mapped_end)?
            .checked_sub(output_nanos(mapped_start)?)
            .ok_or(MediaError::ArithmeticOverflow)?;
        (removed, post)
    } else {
        (0, 0)
    };
    let duration = pre_audio_nanos
        .checked_add(post_audio_nanos)
        .ok_or(MediaError::ArithmeticOverflow)?;
    if duration == 0 {
        return Ok(None);
    }
    let shifted = signed_nanos(start, common_origin)?;
    let pts = shifted
        .checked_sub(removed)
        .ok_or(MediaError::ArithmeticOverflow)?;
    if pts < 0 {
        return Err(MediaError::TimestampDiscontinuity);
    }
    let pts = u64::try_from(pts).map_err(|_| MediaError::ArithmeticOverflow)?;
    Ok(Some((pts, duration)))
}

fn emit_video_interval(
    frame: &mut VideoFrame,
    next_pts: gst::ClockTime,
    source: &gst_app::AppSrc,
    plan: &EditPlan,
    audio_origin: gst::ClockTime,
    common_origin: gst::ClockTime,
    count: &mut u64,
) -> Result<(), MediaError> {
    let Some((pts, duration)) = map_video_interval_timing(
        frame.pts.nseconds(),
        next_pts.nseconds(),
        plan,
        audio_origin,
        common_origin,
    )?
    else {
        return Ok(());
    };
    let mut out = frame.buffer.copy();
    let writable = out
        .get_mut()
        .ok_or_else(|| MediaError::Pipeline("video writable".into()))?;
    writable.set_pts(gst::ClockTime::from_nseconds(pts));
    writable.set_duration(gst::ClockTime::from_nseconds(duration));
    source
        .push_buffer(out)
        .map_err(|e| MediaError::Pipeline(format!("video push: {e:?}")))?;
    *count = count.checked_add(1).ok_or(MediaError::ArithmeticOverflow)?;
    Ok(())
}

fn emit_video_final(
    frame: &mut VideoFrame,
    fallback_duration: Option<gst::ClockTime>,
    source: &gst_app::AppSrc,
    plan: &EditPlan,
    audio_origin: gst::ClockTime,
    common_origin: gst::ClockTime,
    count: &mut u64,
) -> Result<(), MediaError> {
    let duration = frame
        .duration
        .or(fallback_duration)
        .ok_or(MediaError::MissingTimestamp)?;
    let end = frame
        .pts
        .nseconds()
        .checked_add(duration.nseconds())
        .ok_or(MediaError::ArithmeticOverflow)?;
    emit_video_interval(
        frame,
        gst::ClockTime::from_nseconds(end),
        source,
        plan,
        audio_origin,
        common_origin,
        count,
    )
}

fn map_video_sample(plan: &EditPlan, sample: u64) -> Result<SampleIndex48k, MediaError> {
    if sample <= plan.source_end().as_u64() {
        return plan
            .source_to_output(SampleIndex48k::new(sample))
            .ok_or(MediaError::ArithmeticOverflow);
    }
    let tail = sample
        .checked_sub(plan.source_end().as_u64())
        .ok_or(MediaError::ArithmeticOverflow)?;
    plan.kept_samples()
        .checked_add(tail)
        .map(SampleIndex48k::new)
        .ok_or(MediaError::ArithmeticOverflow)
}

fn output_nanos(samples: SampleIndex48k) -> Result<u64, MediaError> {
    let nanos = (samples.as_u64() as u128 * 1_000_000_000u128) / SAMPLE_RATE as u128;
    u64::try_from(nanos).map_err(|_| MediaError::ArithmeticOverflow)
}

fn signed_delta(value: gst::ClockTime, origin: gst::ClockTime) -> Result<i128, MediaError> {
    signed_nanos(value.nseconds(), origin)
}

fn signed_nanos(value: u64, origin: gst::ClockTime) -> Result<i128, MediaError> {
    i128::from(value)
        .checked_sub(i128::from(origin.nseconds()))
        .ok_or(MediaError::ArithmeticOverflow)
}

fn sample_floor(nanos: i128) -> Result<u64, MediaError> {
    if nanos <= 0 {
        return Ok(0);
    }
    u64::try_from(
        (nanos as u128)
            .checked_mul(SAMPLE_RATE as u128)
            .ok_or(MediaError::ArithmeticOverflow)?
            / 1_000_000_000,
    )
    .map_err(|_| MediaError::ArithmeticOverflow)
}

fn sample_ceil(nanos: i128) -> Result<u64, MediaError> {
    if nanos <= 0 {
        return Ok(0);
    }
    u64::try_from(
        (nanos as u128)
            .checked_mul(SAMPLE_RATE as u128)
            .ok_or(MediaError::ArithmeticOverflow)?
            .checked_add(999_999_999)
            .ok_or(MediaError::ArithmeticOverflow)?
            / 1_000_000_000,
    )
    .map_err(|_| MediaError::ArithmeticOverflow)
}

const MAX_STARTUP_AUDIO_SAMPLES: usize = 256;
const MAX_STARTUP_VIDEO_SAMPLES: usize = 128;

/// Pulls until both audio and video have produced at least one sample without letting
/// the earlier stream fill its `appsink` and stall the demuxer.
fn pull_initial_pair(
    audio_sink: &gst_app::AppSink,
    video_sink: &gst_app::AppSink,
    pipeline: &gst::Pipeline,
    cancel: &CancelToken,
) -> Result<(VecDeque<gst::Sample>, VecDeque<gst::Sample>), MediaError> {
    let mut audio = VecDeque::new();
    let mut video = VecDeque::new();
    loop {
        if cancel.is_cancelled() {
            return Err(MediaError::Cancelled);
        }
        if audio.len() < MAX_STARTUP_AUDIO_SAMPLES
            && let Some(sample) = audio_sink.try_pull_sample(gst::ClockTime::from_mseconds(5))
        {
            audio.push_back(sample);
        }
        if video.len() < MAX_STARTUP_VIDEO_SAMPLES
            && let Some(sample) = video_sink.try_pull_sample(gst::ClockTime::from_mseconds(5))
        {
            video.push_back(sample);
        }
        if !audio.is_empty() && !video.is_empty() {
            return Ok((audio, video));
        }
        if let Some(error) = bus_error(pipeline) {
            return Err(MediaError::Pipeline(error));
        }
        if (audio.is_empty() && audio_sink.is_eos()) || (video.is_empty() && video_sink.is_eos()) {
            return Err(MediaError::EndOfStream);
        }
        if audio.len() >= MAX_STARTUP_AUDIO_SAMPLES || video.len() >= MAX_STARTUP_VIDEO_SAMPLES {
            return Err(MediaError::Pipeline(
                "initial A/V offset exceeded bounded startup queue".into(),
            ));
        }
    }
}

fn wait_output_eos(pipeline: &gst::Pipeline, cancel: &CancelToken) -> Result<(), MediaError> {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    loop {
        if cancel.is_cancelled() {
            return Err(MediaError::Cancelled);
        }
        if std::time::Instant::now() >= deadline {
            return Err(MediaError::Pipeline("output EOS timeout".into()));
        }
        if let Some(bus) = pipeline.bus()
            && let Some(message) = bus.timed_pop(gst::ClockTime::from_mseconds(100))
        {
            match message.view() {
                gst::MessageView::Eos(..) => return Ok(()),
                gst::MessageView::Error(error) => {
                    return Err(MediaError::Pipeline(error.error().to_string()));
                }
                _ => {}
            }
        }
    }
}

enum BusEvent {
    Error(String),
    Eos,
}

fn poll_bus(pipeline: &gst::Pipeline) -> Option<BusEvent> {
    let bus = pipeline.bus()?;
    while let Some(message) = bus.timed_pop(gst::ClockTime::ZERO) {
        match message.view() {
            gst::MessageView::Error(error) => {
                return Some(BusEvent::Error(error.error().to_string()));
            }
            gst::MessageView::Eos(..) => return Some(BusEvent::Eos),
            _ => {}
        }
    }
    None
}

fn bus_error(pipeline: &gst::Pipeline) -> Option<String> {
    let bus = pipeline.bus()?;
    while let Some(message) = bus.timed_pop(gst::ClockTime::ZERO) {
        if let gst::MessageView::Error(error) = message.view() {
            return Some(error.error().to_string());
        }
    }
    None
}

fn enrich_output_error(pipeline: &gst::Pipeline, err: MediaError) -> MediaError {
    if matches!(err, MediaError::Pipeline(_))
        && let Some(bus_err) = bus_error(pipeline)
    {
        return MediaError::Pipeline(bus_err);
    }
    err
}

fn stop_pair(input: &gst::Pipeline, output: &gst::Pipeline) {
    let _ = input.set_state(gst::State::Null);
    let _ = output.set_state(gst::State::Null);
}

fn make_element(factory: &str) -> Result<gst::Element, MediaError> {
    gst::ElementFactory::make(factory)
        .build()
        .map_err(|e| MediaError::Pipeline(e.to_string()))
}

/// Resolve the GStreamer `va` plugin factory for a given suffix (`"h264enc"`, `"h265enc"`,
/// `"postproc"`) and optional DRM render node. Modern GStreamer VA elements bind their
/// device at plugin registration time: the primary node uses `va<suffix>` (verified via its
/// read-only `device-path` property), while secondary nodes register `va<renderD...><suffix>`.
fn resolve_va_factory(suffix: &str, device: Option<&std::path::Path>) -> Option<String> {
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
    (std::path::Path::new(&actual) == device).then_some(default_name)
}

#[cfg(test)]
mod tests {
    use super::*;
    use lecturejet_core::{SampleIndex48k, SampleSpan};

    #[test]
    fn va_factory_resolution_rejects_mismatched_render_node() {
        gst::init().unwrap();
        assert_eq!(
            resolve_va_factory("h264enc", Some(std::path::Path::new("/dev/dri/renderD999"))),
            None
        );
        if gst::ElementFactory::find("vah264enc").is_some()
            && let Some(first_node) = discover_vaapi_devices().first()
        {
            assert!(resolve_va_factory("h264enc", Some(first_node)).is_some());
        }
    }

    #[test]
    fn bus_error_drains_preceding_messages_and_returns_error() {
        gst::init().unwrap();
        let pipeline = gst::Pipeline::new();
        let bus = pipeline.bus().unwrap();
        let tag = gst::TagList::new();
        bus.post(gst::message::Tag::new(tag)).unwrap();
        bus.post(gst::message::Error::new(
            gst::CoreError::Failed,
            "simulated pipeline failure",
        ))
        .unwrap();
        let err = bus_error(&pipeline).expect("error behind tag message must be found");
        assert!(err.contains("simulated pipeline failure"), "got: {err}");
        assert!(bus_error(&pipeline).is_none());
    }

    #[test]
    fn mux_factory_matches_container_for_va_and_software_outputs() {
        assert_eq!(SoftwareOutput::WebmVp8Opus.mux_factory(), "webmmux");
        assert_eq!(SoftwareOutput::WebmVp9Opus.mux_factory(), "webmmux");
        assert_eq!(SoftwareOutput::Mp4H264Aac.mux_factory(), "mp4mux");
        assert_eq!(SoftwareOutput::MkvH264Aac.mux_factory(), "matroskamux");
        assert_eq!(SoftwareOutput::VaH264Aac.mux_factory(), "mp4mux");
        assert_eq!(SoftwareOutput::VaMkvH264Aac.mux_factory(), "matroskamux");
        assert_eq!(SoftwareOutput::VaHevcAac.mux_factory(), "mp4mux");
        assert_eq!(SoftwareOutput::VaMkvHevcAac.mux_factory(), "matroskamux");
    }

    #[test]
    fn rnnoise_render_handles_stereo_44k_and_missing_intermediate_pts() {
        if std::env::var_os("LECTUREJET_RENDER").is_none() {
            eprintln!("skipping RNNoise render qualification; set LECTUREJET_RENDER=1");
            return;
        }
        let runtime = Runtime::initialize().unwrap();
        if !runtime.factory_available("audiornnoise") {
            eprintln!("skipping RNNoise render qualification; audiornnoise unavailable");
            return;
        }
        let root = std::env::temp_dir().join(format!("lecturejet-rnnoise-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let input = root.join("stereo44k.webm");
        let output = root.join("denoised.webm");
        let status = std::process::Command::new("gst-launch-1.0")
            .args(["-q", "-e", "webmmux", "name=mux", "!", "filesink"])
            .arg(format!("location={}", input.display()))
            .args([
                "videotestsrc",
                "num-buffers=24",
                "!",
                "video/x-raw,framerate=24/1,width=160,height=120",
                "!",
                "videoconvert",
                "!",
                "vp8enc",
                "deadline=1",
                "!",
                "queue",
                "!",
                "mux.",
            ])
            .args([
                "audiotestsrc",
                "num-buffers=44",
                "!",
                "audio/x-raw,rate=44100,channels=2",
                "!",
                "audioconvert",
                "!",
                "audioresample",
                "!",
                "opusenc",
                "!",
                "queue",
                "!",
                "mux.",
            ])
            .status()
            .unwrap();
        assert!(status.success());
        let discovery = runtime.discover(&input).unwrap();
        let plan = EditPlan::from_detected_cuts(SampleIndex48k::new(48_000), &[]).unwrap();
        let file = File::create(&output).unwrap();
        let finalized = runtime
            .render(
                &discovery,
                &plan,
                RenderProfile {
                    output: SoftwareOutput::WebmVp8Opus,
                    audio: AudioMode::DenoisedMono,
                    vaapi_device: None,
                },
                file,
                &CancelToken::new(),
            )
            .unwrap_or_else(|error| panic!("RNNoise render failed: {error:?}"));
        assert!(finalized.audio_samples > 0);
        assert!(finalized.video_frames > 0);
        let _file = finalized.into_file();
        assert!(std::fs::metadata(&output).unwrap().len() > 0);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn signed_track_offsets_preserve_early_video_and_late_audio() {
        let audio = gst::ClockTime::from_nseconds(2_000_000_000);
        let common = gst::ClockTime::from_nseconds(1_000_000_000);
        assert_eq!(signed_delta(audio, common).unwrap(), 1_000_000_000);
        assert_eq!(signed_nanos(500_000_000, audio).unwrap(), -1_500_000_000);
        assert_eq!(sample_floor(-1), Ok(0));
        assert_eq!(sample_ceil(1_000_000_000).unwrap(), 48_000);
    }

    #[test]
    fn video_frame_straddling_audio_origin_keeps_pre_audio_duration() {
        let audio_origin = gst::ClockTime::from_nseconds(100_000_000);
        let common_origin = gst::ClockTime::ZERO;
        // No cuts: [80ms, 120ms) spans 20ms before audio_origin + 20ms after.
        let plan_no_cut = EditPlan::from_detected_cuts(SampleIndex48k::new(48_000), &[]).unwrap();
        assert_eq!(
            map_video_interval_timing(
                80_000_000,
                120_000_000,
                &plan_no_cut,
                audio_origin,
                common_origin
            ),
            Ok(Some((80_000_000, 40_000_000)))
        );
        // Leading audio cut [0ms, 50ms): pre-audio 20ms must still be emitted, not dropped.
        let cut = SampleSpan::new(SampleIndex48k::new(0), SampleIndex48k::new(2_400)).unwrap();
        let plan_cut = EditPlan::from_detected_cuts(SampleIndex48k::new(48_000), &[cut]).unwrap();
        assert_eq!(
            map_video_interval_timing(
                80_000_000,
                120_000_000,
                &plan_cut,
                audio_origin,
                common_origin
            ),
            Ok(Some((80_000_000, 20_000_000)))
        );
        // Following frame [120ms, 160ms) lands seamlessly at 100ms for the kept [50ms, 60ms) tail.
        assert_eq!(
            map_video_interval_timing(
                120_000_000,
                160_000_000,
                &plan_cut,
                audio_origin,
                common_origin
            ),
            Ok(Some((100_000_000, 10_000_000)))
        );
    }

    #[test]
    fn software_webm_render_finishes_with_real_eos() {
        if std::env::var_os("LECTUREJET_RENDER").is_none() {
            eprintln!("skipping software render qualification; set LECTUREJET_RENDER=1");
            return;
        }
        let root = std::env::temp_dir().join(format!("lecturejet-render-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let input = root.join("input.webm");
        let output = root.join("output.webm");
        let status = std::process::Command::new("gst-launch-1.0")
            .args(["-q", "-e", "webmmux", "name=mux", "!", "filesink"])
            .arg(format!("location={}", input.display()))
            .args([
                "videotestsrc",
                "num-buffers=30",
                "!",
                "video/x-raw,framerate=30/1,width=160,height=120",
                "!",
                "videoconvert",
                "!",
                "vp8enc",
                "deadline=1",
                "!",
                "queue",
                "!",
                "mux.",
            ])
            .args([
                "audiotestsrc",
                "num-buffers=48",
                "!",
                "audioconvert",
                "!",
                "audioresample",
                "!",
                "audio/x-raw,rate=48000,channels=1",
                "!",
                "opusenc",
                "!",
                "queue",
                "!",
                "mux.",
            ])
            .status()
            .unwrap();
        assert!(status.success());
        let runtime = Runtime::initialize().unwrap();
        let discovery = runtime.discover(&input).unwrap();
        let cut =
            SampleSpan::new(SampleIndex48k::new(16_000), SampleIndex48k::new(24_000)).unwrap();
        let plan = EditPlan::from_detected_cuts(SampleIndex48k::new(48_000), &[cut]).unwrap();
        let file = File::create(&output).unwrap();
        let result = runtime.render(
            &discovery,
            &plan,
            RenderProfile {
                output: SoftwareOutput::WebmVp8Opus,
                audio: AudioMode::Mono,
                vaapi_device: None,
            },
            file,
            &CancelToken::new(),
        );
        let finalized = result.unwrap_or_else(|error| panic!("render failed: {error:?}"));
        assert_eq!(finalized.audio_samples, 40_000);
        assert!(finalized.video_frames > 0);
        let _file = finalized.into_file();
        assert!(std::fs::metadata(&output).unwrap().len() > 0);

        let mp4_plugins = ["openh264enc", "h264parse", "faac", "aacparse", "mp4mux"];
        if mp4_plugins
            .iter()
            .all(|factory| gst::ElementFactory::find(factory).is_some())
        {
            let mp4 = root.join("output.mp4");
            let mp4_file = File::create(&mp4).unwrap();
            let finalized = runtime
                .render(
                    &discovery,
                    &plan,
                    RenderProfile {
                        output: SoftwareOutput::Mp4H264Aac,
                        audio: AudioMode::Mono,
                        vaapi_device: None,
                    },
                    mp4_file,
                    &CancelToken::new(),
                )
                .unwrap_or_else(|error| panic!("MP4 render failed: {error:?}"));
            assert!(finalized.audio_samples > 0);
            assert!(finalized.video_frames > 0);
            let _file = finalized.into_file();
            assert!(std::fs::metadata(&mp4).unwrap().len() > 0);
        }
        let _ = std::fs::remove_dir_all(root);
    }
}
