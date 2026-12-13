use gstreamer as gst;
use gstreamer_app as gst_app;
use lecturejet_core::{EditPlan, SAMPLE_RATE, SampleIndex48k};

use crate::MediaError;
use crate::domain::TimestampMapper;

#[derive(Debug)]
pub(crate) struct VideoFrame {
    pub(crate) buffer: gst::Buffer,
    pub(crate) pts: gst::ClockTime,
    pub(crate) duration: Option<gst::ClockTime>,
}

pub(crate) fn push_audio_sample(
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

pub(crate) fn map_video_interval_timing(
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
    // With no cuts, the shared clock must preserve decoded display intervals
    // exactly. Quantizing both endpoints to 48 kHz is only needed when the
    // audio edit plan changes the timeline.
    if plan.intervals().len() == 1
        && plan.intervals()[0].source().start().as_u64() == 0
        && plan.intervals()[0].source().end() == plan.source_end()
    {
        let pts = u64::try_from(signed_nanos(start, common_origin)?)
            .map_err(|_| MediaError::TimestampDiscontinuity)?;
        let duration = end
            .checked_sub(start)
            .ok_or(MediaError::ArithmeticOverflow)?;
        return Ok(Some((pts, duration)));
    }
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

pub(crate) fn emit_video_interval(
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

pub(crate) fn emit_video_final(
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

pub(crate) fn signed_delta(
    value: gst::ClockTime,
    origin: gst::ClockTime,
) -> Result<i128, MediaError> {
    signed_nanos(value.nseconds(), origin)
}

pub(crate) fn signed_nanos(value: u64, origin: gst::ClockTime) -> Result<i128, MediaError> {
    i128::from(value)
        .checked_sub(i128::from(origin.nseconds()))
        .ok_or(MediaError::ArithmeticOverflow)
}

pub(crate) fn sample_floor(nanos: i128) -> Result<u64, MediaError> {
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

pub(crate) fn sample_ceil(nanos: i128) -> Result<u64, MediaError> {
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
