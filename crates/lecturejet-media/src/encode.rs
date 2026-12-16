use crate::{Error, audio::Chunk, ff, native};
use ff::{
    ChannelLayout, Packet,
    format::{Sample, sample::Type},
};
use lecturejet_core::{EditPlan, RATE};
use std::sync::atomic::{AtomicBool, Ordering};

pub struct Audio {
    pub encoder: ff::encoder::audio::Encoder,
    frame: ff::frame::Audio,
    size: usize,
    filled: usize,
    pts: i64,
    pub sent: u64,
}

impl Audio {
    pub fn new(name: &str, pts: i64) -> Result<Self, Error> {
        let codec = ff::encoder::find_by_name(name).ok_or(ff::Error::EncoderNotFound)?;
        let mut ctx = native::context(codec)?.encoder().audio()?;
        let layout = ChannelLayout::MONO;
        let format = Sample::F32(if name == "aac" {
            Type::Planar
        } else {
            Type::Packed
        });
        ctx.set_format(format);
        ctx.set_channel_layout(layout);
        ctx.set_time_base((1, RATE as i32));
        ctx.set_rate(RATE as i32);
        ctx.set_bit_rate(if name == "aac" { 96_000 } else { 64_000 });
        ctx.set_flags(ff::codec::Flags::GLOBAL_HEADER);
        let encoder = ctx.open_as(codec)?;
        let size = encoder.frame_size() as usize;
        if !(1..=5760).contains(&size)
            || encoder.format() != format
            || encoder.rate() != RATE
            || encoder.channels() != 1
        {
            return Err(Error::Invalid("unsupported audio encoder parameters"));
        }
        let mut frame = native::frame()?;
        frame.set_samples(size);
        frame.set_format(format);
        frame.set_channel_layout(layout);
        frame.set_rate(RATE);
        native::allocate_pcm(&mut frame)?;
        Ok(Self {
            encoder,
            frame,
            size,
            filled: 0,
            pts,
            sent: 0,
        })
    }

    pub fn push(
        &mut self,
        mut samples: &[f32],
        emit: &mut impl FnMut(Packet) -> Result<(), Error>,
    ) -> Result<(), Error> {
        while !samples.is_empty() {
            if self.filled == 0 {
                native::writable(&mut self.frame)?;
            }
            let n = (self.size - self.filled).min(samples.len());
            self.frame.plane_mut::<f32>(0)[self.filled..self.filled + n]
                .copy_from_slice(&samples[..n]);
            self.filled += n;
            samples = &samples[n..];
            if self.filled == self.size {
                self.submit(false, emit)?;
            }
        }
        Ok(())
    }

    pub fn finish(
        &mut self,
        emit: &mut impl FnMut(Packet) -> Result<(), Error>,
    ) -> Result<(), Error> {
        if self.filled > 0 {
            self.submit(false, emit)?;
        }
        self.submit(true, emit)
    }

    fn submit(
        &mut self,
        flush: bool,
        emit: &mut impl FnMut(Packet) -> Result<(), Error>,
    ) -> Result<(), Error> {
        const AGAIN: ff::Error = ff::Error::Other {
            errno: ff::error::EAGAIN,
        };
        if !flush {
            self.frame.set_samples(self.filled);
            self.frame.set_pts(Some(self.pts));
        }
        loop {
            let result = if flush {
                self.encoder.send_eof()
            } else {
                self.encoder.send_frame(&self.frame)
            };
            let retry = result == Err(AGAIN);
            if !retry {
                result?;
            }
            let mut progress = false;
            loop {
                let mut packet = Packet::empty();
                match self.encoder.receive_packet(&mut packet) {
                    Ok(()) => {
                        emit(packet)?;
                        progress = true;
                    }
                    Err(ff::Error::Eof) if flush && !retry => return Ok(()),
                    Err(AGAIN) if retry && progress => break,
                    Err(AGAIN) if !retry && !flush => {
                        self.sent += self.filled as u64;
                        self.pts = self
                            .pts
                            .checked_add(self.filled as i64)
                            .ok_or(Error::Invalid("audio PTS overflow"))?;
                        self.filled = 0;
                        return Ok(());
                    }
                    Err(e) => return Err(e.into()),
                }
            }
        }
    }
}

#[derive(Default)]
pub struct Trim {
    pub position: u64,
    pub observed: u64,
    interval: usize,
}

impl Trim {
    pub fn consume(
        &mut self,
        plan: &EditPlan,
        chunk: Chunk<'_>,
        cancel: &AtomicBool,
        mut write: impl FnMut(&[f32]) -> Result<(), Error>,
    ) -> Result<(), Error> {
        let samples = match chunk {
            Chunk::Boundary(next) => {
                if next < self.position || next > plan.source_end().as_u64() {
                    return Err(Error::Invalid("invalid gap in render"));
                }
                // Gaps were never scored by the detector. Retain their duration only here.
                const ZERO: [f32; 1024] = [0.; 1024];
                while self.position < next {
                    if cancel.load(Ordering::Relaxed) {
                        return Err(Error::Cancelled);
                    }
                    let n = (next - self.position).min(ZERO.len() as u64);
                    write(&ZERO[..n as usize])?;
                    self.position += n;
                }
                return Ok(());
            }
            Chunk::Samples(s) => s,
        };
        let end = self.position + samples.len() as u64;
        if end > plan.source_end().as_u64() {
            return Err(Error::Invalid("audio exceeds analyzed extent"));
        }
        while let Some(keep) = plan.intervals().get(self.interval) {
            let span = keep.source();
            let from = span.start().as_u64().max(self.position);
            let to = span.end().as_u64().min(end);
            if from < to {
                write(&samples[(from - self.position) as usize..(to - self.position) as usize])?;
            }
            if span.end().as_u64() > end {
                break;
            }
            self.interval += 1;
        }
        self.position = end;
        self.observed += samples.len() as u64;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lecturejet_core::{SampleIndex48k, SampleSpan};
    #[test]
    fn trim_across_frames_and_keep_gap() {
        let at = |s| SampleIndex48k::new(s).unwrap();
        let cut = |a, b| SampleSpan::new(at(a), at(b)).unwrap();
        let plan = EditPlan::from_detected_cuts(at(12), &[cut(2, 5), cut(9, 11)]).unwrap();
        let mut trim = Trim::default();
        let mut pcm = Vec::new();
        for part in [
            Chunk::Samples(&[1., 2., 3.]),
            Chunk::Samples(&[4., 5., 6.]),
            Chunk::Boundary(8),
            Chunk::Samples(&[9., 10., 11., 12.]),
        ] {
            trim.consume(&plan, part, &AtomicBool::new(false), |s| {
                pcm.extend_from_slice(s);
                Ok(())
            })
            .unwrap();
        }
        assert_eq!(pcm, [1., 2., 6., 0., 0., 9., 12.]);
        assert_eq!(trim.observed, 10);
    }
}
