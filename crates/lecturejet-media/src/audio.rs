use crate::{Error, ff, native};
use ff::{
    ChannelLayout,
    format::{Sample, sample::Type},
    frame::Audio,
    software::resampling::Context,
};
use lecturejet_core::RATE;
use std::sync::atomic::{AtomicBool, Ordering};

const AGAIN: ff::Error = ff::Error::Other {
    errno: ff::error::EAGAIN,
};

pub enum Chunk<'a> {
    Samples(&'a [f32]),
    Boundary(u64),
}
#[derive(Default)]
struct Pcm {
    first: Option<i64>,
    segment: i64,
    samples: i128,
    emitted: i128,
    format: Option<(Sample, ChannelLayout, u32)>,
    swr: Option<Context>,
    buffer: Vec<f32>,
}

impl Pcm {
    fn drain(
        &mut self,
        consume: &mut impl FnMut(Chunk<'_>) -> Result<(), Error>,
    ) -> Result<(), Error> {
        if let Some(mut swr) = self.swr.take() {
            let rate = i128::from(swr.input().rate);
            let expected = (self.samples * i128::from(RATE) + rate / 2) / rate;
            // A NULL flush alone may lose short segments before filter startup.
            // Only this case needs synthetic context and an exact output cap.
            let padded = self.emitted == 0 && expected > 0;
            if padded {
                native::prime_short_tail(&mut swr)?;
            }
            loop {
                let mut tail = native::convert(&mut swr, None, &mut self.buffer)?;
                if padded {
                    let remaining = (expected - self.emitted).min(tail.len() as i128);
                    tail = &tail[..remaining as usize];
                }
                if tail.is_empty() {
                    break;
                }
                self.emitted += tail.len() as i128;
                consume(Chunk::Samples(tail))?;
            }
            if self.emitted < expected {
                return Err(Error::Invalid("incomplete resampler drain"));
            }
        }
        Ok(())
    }

    fn normalize(
        &mut self,
        frame: &Audio,
        tb: ff::Rational,
        consume: &mut impl FnMut(Chunk<'_>) -> Result<(), Error>,
    ) -> Result<(), Error> {
        let rate = frame.rate();
        if native::has_custom_channel_layout(frame) {
            return Err(Error::Invalid("unsupported custom audio channel layout"));
        }
        let layout = frame.channel_layout();
        // Older decoders can provide a channel count but no speaker mask.
        let layout = if layout.is_empty() && matches!(frame.channels(), 1 | 2) {
            ChannelLayout::default(i32::from(frame.channels()))
        } else {
            layout
        };
        let format = frame.format();
        if frame.is_corrupt()
            || frame.samples() == 0
            || frame.planes() == 0
            || rate == 0
            || tb.0 <= 0
            || tb.1 <= 0
        {
            return Err(Error::Invalid("invalid decoded audio frame"));
        }
        let pts = frame
            .timestamp()
            .or_else(|| frame.pts())
            .ok_or(Error::Invalid("missing audio timestamp"))?;
        if self.first.is_none() {
            self.segment = pts;
        }
        let first = *self.first.get_or_insert(pts);
        // Anchor each segment to its first PTS. Two rounded timestamps can
        // differ by less than one tick; a full tick is a real discontinuity.
        // Accumulated samples belong to the segment, not the incoming frame.
        let segment_rate = self.format.map_or(rate, |(_, _, rate)| rate);
        let tick = i128::from(tb.0) * i128::from(segment_rate);
        let den = i128::from(tb.1);
        let delta = (i128::from(pts) - i128::from(self.segment)) * tick - self.samples * den;
        if delta <= -tick {
            return Err(Error::Invalid("overlapping audio timestamps"));
        }
        if delta >= tick {
            self.drain(consume)?;
            let scaled =
                (i128::from(pts) - i128::from(first)) * i128::from(tb.0) * i128::from(RATE);
            // Round a gap endpoint up so the detector never starts before it.
            let next = u64::try_from((scaled + den - 1) / den)
                .map_err(|_| Error::Invalid("audio timestamp overflow"))?;
            consume(Chunk::Boundary(next))?;
            self.segment = pts;
            self.samples = 0;
            self.emitted = 0;
            self.format = None;
        }
        self.samples += frame.samples() as i128;
        let spec = (format, layout, rate);
        if let Some(previous) = self.format {
            if previous != spec {
                return Err(Error::Invalid("audio format changed"));
            }
        } else {
            self.format = Some(spec);
            if !(frame.channels() == 1 && rate == RATE && matches!(format, Sample::F32(_))) {
                self.swr = Some(Context::get(
                    format,
                    layout,
                    rate,
                    Sample::F32(Type::Packed),
                    ChannelLayout::MONO,
                    RATE,
                )?);
            }
        }
        let samples = match &mut self.swr {
            Some(swr) => native::convert(swr, Some(frame), &mut self.buffer)?,
            None => frame.plane::<f32>(0),
        };
        self.emitted += samples.len() as i128;
        consume(Chunk::Samples(samples))
    }
}

pub fn decode(
    input: &mut ff::format::context::Input,
    stream: usize,
    tb: ff::Rational,
    decoder: &mut ff::decoder::Audio,
    edit: Option<crate::input::Edit>,
    cancel: &AtomicBool,
    mut consume: impl FnMut(Chunk<'_>) -> Result<(), Error>,
) -> Result<i64, Error> {
    let mut packet = ff::Packet::empty();
    let mut frame = native::frame()?;
    let mut pcm = Pcm::default();
    let mut eof = false;
    let mut retry = false;
    loop {
        if cancel.load(Ordering::Relaxed) {
            return Err(Error::Cancelled);
        }
        if !retry {
            match packet.read(input) {
                Ok(()) if packet.stream() != stream => {
                    native::release(&mut packet);
                    continue;
                }
                Ok(()) if packet.is_corrupt() => {
                    return Err(Error::Invalid("corrupt audio packet"));
                }
                Ok(()) => (),
                Err(ff::Error::Eof) => {
                    native::check_io(input)?;
                    eof = true;
                }
                Err(AGAIN) => return Err(Error::Invalid("regular file demux stalled")),
                Err(e) => return Err(e.into()),
            }
        }
        let sent = if eof {
            decoder.send_eof()
        } else {
            decoder.send_packet(&packet)
        };
        retry = match sent {
            Ok(()) => {
                native::release(&mut packet);
                false
            }
            Err(AGAIN) => true,
            Err(e) => return Err(e.into()),
        };
        let mut progress = false;
        loop {
            if cancel.load(Ordering::Relaxed) {
                return Err(Error::Cancelled);
            }
            match decoder.receive_frame(&mut frame) {
                Ok(()) => {
                    if let Some(edit) = edit {
                        let pts = frame
                            .timestamp()
                            .or_else(|| frame.pts())
                            .ok_or(Error::Invalid("missing MOV audio timestamp"))?;
                        let count = edit.retained(
                            pcm.first.unwrap_or(pts),
                            pts,
                            tb,
                            frame.rate(),
                            frame.samples(),
                        )?;
                        frame.set_samples(count);
                    }
                    pcm.normalize(&frame, tb, &mut consume)?;
                    progress = true;
                }
                Err(AGAIN) if retry && progress => break,
                Err(AGAIN) if !retry && !eof => break,
                Err(AGAIN) => return Err(Error::Invalid("audio decoder stalled")),
                Err(ff::Error::Eof) if eof && !retry => {
                    pcm.drain(&mut consume)?;
                    return pcm.first.ok_or(Error::Invalid("no decoded audio frames"));
                }
                Err(e) => return Err(e.into()),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TB: ff::Rational = ff::Rational(1, RATE as i32);

    fn ten_ms(rate: u32, pts: i64) -> Audio {
        let mut frame = native::frame().unwrap();
        frame.set_format(Sample::F32(Type::Packed));
        frame.set_channel_layout(ChannelLayout::MONO);
        frame.set_rate(rate);
        frame.set_samples((rate / 100) as usize);
        frame.set_pts(Some(pts));
        native::allocate_pcm(&mut frame).unwrap();
        frame.data_mut(0).fill(0);
        frame
    }

    #[test]
    fn contiguous_rate_changes_are_format_errors() {
        for (from, to) in [(48_000, 96_000), (96_000, 48_000)] {
            let mut pcm = Pcm::default();
            pcm.normalize(&ten_ms(from, 0), TB, &mut |_| Ok(()))
                .unwrap();
            let result = pcm.normalize(&ten_ms(to, 480), TB, &mut |_| {
                panic!("contiguous rate change produced output")
            });
            assert!(matches!(
                result,
                Err(Error::Invalid("audio format changed"))
            ));
        }
    }

    #[test]
    fn gap_drains_previous_rate_before_starting_new_segment() {
        let mut pcm = Pcm::default();
        let mut samples = 0;
        let mut boundaries = Vec::new();
        let mut consume = |chunk: Chunk<'_>| {
            match chunk {
                Chunk::Samples(data) => samples += data.len(),
                Chunk::Boundary(next) => boundaries.push((samples, next)),
            }
            Ok(())
        };
        pcm.normalize(&ten_ms(96_000, 0), TB, &mut consume).unwrap();
        pcm.normalize(&ten_ms(48_000, 481), TB, &mut consume)
            .unwrap();
        pcm.normalize(&ten_ms(48_000, 961), TB, &mut consume)
            .unwrap();
        pcm.drain(&mut consume).unwrap();
        assert_eq!(boundaries, [(480, 481)]);
        assert_eq!(samples, 1440);
    }

    #[test]
    fn unchanged_rate_accepts_continuity_and_rejects_one_tick_overlap() {
        let mut pcm = Pcm::default();
        for pts in [0, 480] {
            pcm.normalize(&ten_ms(RATE, pts), TB, &mut |chunk| {
                assert!(matches!(chunk, Chunk::Samples(data) if data.len() == 480));
                Ok(())
            })
            .unwrap();
        }
        assert!(matches!(
            pcm.normalize(&ten_ms(RATE, 959), TB, &mut |_| Ok(())),
            Err(Error::Invalid("overlapping audio timestamps"))
        ));
    }

    #[allow(unsafe_code)]
    fn custom_frame(pts: i64) -> Audio {
        let mut frame = native::frame().unwrap();
        // Reversed stereo forces a custom map. Each fresh frame owns its
        // allocation and frees it on drop.
        let status = unsafe {
            ff::ffi::av_channel_layout_from_string(
                &mut (*frame.as_mut_ptr()).ch_layout,
                c"FR+FL".as_ptr(),
            )
        };
        assert_eq!(status, 0);
        frame.set_format(Sample::F32(Type::Packed));
        frame.set_rate(RATE);
        frame.set_samples(480);
        frame.set_pts(Some(pts));
        native::allocate_pcm(&mut frame).unwrap();
        frame.data_mut(0).fill(0);
        frame
    }

    #[test]
    fn rejects_consecutive_custom_layouts_before_retention() {
        let mut pcm = Pcm::default();
        for frame in [custom_frame(0), custom_frame(480)] {
            let result = pcm.normalize(&frame, ff::Rational(1, RATE as i32), &mut |_| {
                panic!("custom layout produced output")
            });
            drop(frame);
            assert!(matches!(
                result,
                Err(Error::Invalid("unsupported custom audio channel layout"))
            ));
            assert!(pcm.format.is_none() && pcm.swr.is_none());
            assert!(pcm.first.is_none() && pcm.samples == 0);
        }
    }
}
