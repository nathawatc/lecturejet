mod pipeline;
mod profile;
#[cfg(test)]
mod tests;
mod timing;

use std::fs::File;
use std::os::fd::AsRawFd;

use gstreamer as gst;
use gstreamer::prelude::*;
use lecturejet_core::EditPlan;

use crate::domain::{PresentationOffset, TimestampMapper};
use crate::{CancelToken, Discovery, MediaError, ProgressSink, Runtime};
use pipeline::{
    BusEvent, PipelineShutdown, build_input, build_output, bus_error, enrich_output_error,
    poll_bus, pull_initial_pair, stop_pair, wait_output_eos,
};
use timing::{VideoFrame, emit_video_final, emit_video_interval, push_audio_sample, signed_delta};

pub use profile::{FinalizedMedia, RenderProfile, SoftwareOutput};

impl Runtime {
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
        Ok(FinalizedMedia::new(output, audio_samples, video_frames))
    }
}
