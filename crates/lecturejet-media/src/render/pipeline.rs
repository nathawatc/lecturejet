use std::collections::VecDeque;

use gstreamer as gst;
use gstreamer::prelude::*;
use gstreamer_app as gst_app;

use crate::render::profile::{RenderProfile, SoftwareOutput, resolve_va_factory};
use crate::{AudioMode, CancelToken, Discovery, MediaError};

const MAX_STARTUP_AUDIO_SAMPLES: usize = 256;
const MAX_STARTUP_VIDEO_SAMPLES: usize = 128;
const MAX_AUDIO_APPSINK_BYTES: u64 = 4 * 1024 * 1024;
const MAX_VIDEO_APPSINK_BYTES: u64 = 32 * 1024 * 1024;

pub(crate) struct PipelineShutdown(pub(crate) gst::Pipeline);

impl Drop for PipelineShutdown {
    fn drop(&mut self) {
        let _ = self.0.set_state(gst::State::Null);
    }
}

pub(crate) struct OutputGraph {
    pub(crate) pipeline: gst::Pipeline,
    pub(crate) sources: (gst_app::AppSrc, gst_app::AppSrc),
}

pub(crate) enum BusEvent {
    Error(String),
    Eos,
}

pub(crate) fn build_input(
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
        .property("max-bytes", MAX_AUDIO_APPSINK_BYTES)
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
        .property("max-bytes", MAX_VIDEO_APPSINK_BYTES)
        .property("drop", false)
        .build()
        .map_err(|e| MediaError::Pipeline(e.to_string()))?
        .downcast::<gst_app::AppSink>()
        .map_err(|_| MediaError::Pipeline("video sink type".into()))?;
    let audio_caps = crate::audio::mono_f32_caps();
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

pub(crate) fn build_output(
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

fn make_element(factory: &str) -> Result<gst::Element, MediaError> {
    gst::ElementFactory::make(factory)
        .build()
        .map_err(|e| MediaError::Pipeline(e.to_string()))
}

/// Pulls until both audio and video have produced at least one sample without letting
/// the earlier stream fill its `appsink` and stall the demuxer.
pub(crate) fn pull_initial_pair(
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

pub(crate) fn wait_output_eos(
    pipeline: &gst::Pipeline,
    cancel: &CancelToken,
) -> Result<(), MediaError> {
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

pub(crate) fn poll_bus(pipeline: &gst::Pipeline) -> Option<BusEvent> {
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

pub(crate) fn bus_error(pipeline: &gst::Pipeline) -> Option<String> {
    let bus = pipeline.bus()?;
    while let Some(message) = bus.timed_pop(gst::ClockTime::ZERO) {
        if let gst::MessageView::Error(error) = message.view() {
            return Some(error.error().to_string());
        }
    }
    None
}

pub(crate) fn enrich_output_error(pipeline: &gst::Pipeline, err: MediaError) -> MediaError {
    if matches!(err, MediaError::Pipeline(_))
        && let Some(bus_err) = bus_error(pipeline)
    {
        return MediaError::Pipeline(bus_err);
    }
    err
}

pub(crate) fn stop_pair(input: &gst::Pipeline, output: &gst::Pipeline) {
    let _ = input.set_state(gst::State::Null);
    let _ = output.set_state(gst::State::Null);
}
