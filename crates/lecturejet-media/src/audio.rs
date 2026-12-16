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

// Gate 0 qualifies contiguous tracks only. Compare against the first PTS,
// not a sum of rounded packet durations (notably for millisecond WebM ticks).
#[derive(Default)]
struct Pcm {
    first: Option<i64>,
    samples: i128,
    format: Option<(Sample, ChannelLayout, u32)>,
    swr: Option<Context>,
    buffer: Vec<f32>,
}

impl Pcm {
    fn normalize<'a>(&'a mut self, frame: &'a Audio, tb: ff::Rational) -> Result<&'a [f32], Error> {
        let rate = frame.rate();
        let layout = frame.channel_layout();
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
        let first = *self.first.get_or_insert(pts);
        let tick = i128::from(tb.0) * i128::from(rate);
        let delta = (i128::from(pts) - i128::from(first)) * tick - self.samples * i128::from(tb.1);
        if delta.abs() > tick {
            return Err(Error::Invalid("discontinuous audio timestamps"));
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
        match &mut self.swr {
            Some(swr) => native::convert(swr, Some(frame), &mut self.buffer),
            None => Ok(frame.plane::<f32>(0)),
        }
    }
}

pub fn decode(
    input: &mut ff::format::context::Input,
    stream: usize,
    tb: ff::Rational,
    decoder: &mut ff::decoder::Audio,
    cancel: &AtomicBool,
    mut consume: impl FnMut(&[f32]) -> Result<(), Error>,
) -> Result<(), Error> {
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
                    consume(pcm.normalize(&frame, tb)?)?;
                    progress = true;
                }
                Err(AGAIN) if retry && progress => break,
                Err(AGAIN) if !retry && !eof => break,
                Err(AGAIN) => return Err(Error::Invalid("audio decoder stalled")),
                Err(ff::Error::Eof) if eof && !retry => {
                    if let Some(swr) = &mut pcm.swr {
                        loop {
                            let tail = native::convert(swr, None, &mut pcm.buffer)?;
                            if tail.is_empty() {
                                break;
                            }
                            consume(tail)?;
                        }
                    }
                    return Ok(());
                }
                Err(e) => return Err(e.into()),
            }
        }
    }
}
