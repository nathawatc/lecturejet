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
            loop {
                let tail = native::convert(&mut swr, None, &mut self.buffer)?;
                if tail.is_empty() {
                    break;
                }
                consume(Chunk::Samples(tail))?;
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
        let tick = i128::from(tb.0) * i128::from(rate);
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
                Ok(()) if packet.is_corrupt() => return Err(Error::Invalid("corrupt packet")),
                Ok(()) if packet.stream() != stream => {
                    native::release(&mut packet);
                    continue;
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
