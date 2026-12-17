use super::{AGAIN, CLOCK, Frame, adapter, seek};
use crate::{Error, ff, native};
use lecturejet_core::{EditPlan, TimeBase};
use std::sync::atomic::{AtomicBool, Ordering};

#[derive(Debug, PartialEq)]
pub(super) struct Display {
    pub pts: i64,
    pub duration: i64,
}

struct Timeline<'a> {
    plan: &'a EditPlan,
    audio_origin: i64,
    source: TimeBase,
}

impl Timeline<'_> {
    // Floor absolute boundaries, never successive durations. Cuts lie exactly on
    // this grid (15 ticks/sample), so each boundary and duration errs by <1 tick.
    // Sub-tick remnants with equal mapped boundaries have no representable span.
    fn select(&self, pts: i64, next: Option<i64>, duration: i64) -> Result<Option<Display>, Error> {
        let end = match next {
            Some(end) if end > pts => end,
            Some(_) => {
                return Err(Error::Invalid(
                    "non-increasing video presentation timestamps",
                ));
            }
            None if duration > 0 => pts
                .checked_add(duration)
                .ok_or(Error::Invalid("video end overflow"))?,
            None => return Err(Error::Invalid("missing final video frame duration")),
        };
        let clock = TimeBase::new(1, CLOCK).unwrap();
        let map = |t| {
            self.source
                .rescale_floor(t, clock)
                .and_then(|t| self.plan.map_presentation(t, self.audio_origin, clock))
                .ok_or(Error::Invalid("video timestamp overflow"))
        };
        let start = map(pts)?;
        let duration = map(end)?
            .checked_sub(start)
            .ok_or(Error::Invalid("video duration overflow"))?;
        // Even multiple retained pieces of the same image join after compression.
        Ok((duration > 0).then_some(Display {
            pts: start,
            duration,
        }))
    }
}

pub(super) struct Linear<'a> {
    input: ff::format::context::Input,
    index: usize,
    decoder: ff::decoder::Video,
    packet: ff::Packet,
    draining: bool,
    timeline: Timeline<'a>,
    pub frame: Frame,
    lookahead: Frame,
    next_pts: Option<i64>,
    gaps: Option<seek::Gaps>,
    pub seeks: u64,
}

impl<'a> Linear<'a> {
    pub fn new(
        input: ff::format::context::Input,
        index: usize,
        plan: &'a EditPlan,
        audio_origin: i64,
        device: Option<&crate::hw::Device>,
        seek: bool,
        cancel: &AtomicBool,
    ) -> Result<Self, Error> {
        let stream = input
            .stream(index)
            .ok_or(Error::Invalid("missing video stream"))?;
        let tb = stream.time_base();
        if tb.0 <= 0 || tb.1 <= 0 {
            return Err(Error::Invalid("invalid video time base"));
        }
        let params = stream.parameters();
        if params.medium() != ff::media::Type::Video {
            return Err(Error::Invalid("not a video stream"));
        }
        let codec = ff::decoder::find(params.id()).ok_or(ff::Error::DecoderNotFound)?;
        let mut ctx = native::context(codec)?;
        ctx.set_parameters(params)?;
        ctx.set_threading(ff::threading::Config::count(1));
        if let Some(device) = device {
            device.configure_decoder(codec, &mut ctx)?;
        }
        let mut pending = ctx.decoder();
        pending.set_packet_time_base(tb);
        let decoder = pending.open_as(codec)?.video()?;
        let mut linear = Self {
            seeks: 0,
            gaps: (seek && device.is_none() && adapter::seekable_avc(&input, index))
                .then(seek::Gaps::default),
            input,
            index,
            decoder,
            packet: ff::Packet::empty(),
            draining: false,
            timeline: Timeline {
                plan,
                audio_origin,
                source: TimeBase::new(tb.0 as u32, tb.1 as u32).unwrap(),
            },
            frame: super::adapter::empty()?,
            lookahead: super::adapter::empty()?,
            next_pts: None,
        };
        linear.next_pts = linear.decode(cancel)?;
        Ok(linear)
    }

    pub fn advance(&mut self, cancel: &AtomicBool) -> Result<Option<Display>, Error> {
        while let Some(pts) = self.next_pts {
            if cancel.load(Ordering::Relaxed) {
                return Err(Error::Cancelled);
            }
            if let Some(gaps) = &mut self.gaps
                && let Some(target) = gaps.target(
                    self.timeline.plan,
                    self.timeline.audio_origin,
                    self.timeline.source,
                    pts,
                    &mut self.input,
                    self.index,
                )
            {
                self.restart(pts, target, cancel)?;
                continue;
            }
            std::mem::swap(&mut self.frame, &mut self.lookahead);
            self.next_pts = self.decode(cancel)?;
            if let Some(display) =
                self.timeline
                    .select(pts, self.next_pts, self.frame.duration())?
            {
                return Ok(Some(display));
            }
        }
        Ok(None)
    }

    fn restart(&mut self, prior: i64, target: i64, cancel: &AtomicBool) -> Result<(), Error> {
        // Even a failed native seek may have moved the cursor. All failures
        // from here abort this attempt, never resume with stale lookahead.
        native::check_io(&self.input)?;
        let result = adapter::seek_backward(&mut self.input, self.index, target);
        if cancel.load(Ordering::Relaxed) {
            return Err(Error::Cancelled);
        }
        result?;
        self.decoder.flush();
        self.draining = false;
        self.next_pts = None;
        self.frame = adapter::empty()?;
        self.lookahead = adapter::empty()?;
        native::release(&mut self.packet);
        if !self.read_packet(cancel)?
            || !self.packet.is_key()
            || !self.packet.data().is_some_and(seek::idr)
        {
            return Err(Error::Invalid("video seek did not land on an IDR"));
        }
        let pts = self
            .packet
            .pts()
            .filter(|&t| prior < t && t <= target)
            .ok_or(Error::Invalid("insufficient video seek preroll"))?;
        self.decoder.send_packet(&self.packet)?;
        native::release(&mut self.packet);
        self.next_pts = self.decode(cancel)?;
        if self.next_pts != Some(pts)
            || !self.lookahead.is_key()
            || self.lookahead.pts() != Some(pts)
        {
            return Err(Error::Invalid("unverified video seek landing"));
        }
        self.seeks += 1;
        Ok(())
    }

    fn decode(&mut self, cancel: &AtomicBool) -> Result<Option<i64>, Error> {
        loop {
            if cancel.load(Ordering::Relaxed) {
                return Err(Error::Cancelled);
            }
            match self.decoder.receive_frame(&mut self.lookahead) {
                Ok(()) => {
                    let frame = &self.lookahead;
                    if frame.is_corrupt() {
                        return Err(Error::Invalid("corrupt video frame"));
                    }
                    return frame
                        .timestamp()
                        .or_else(|| frame.pts())
                        .map(Some)
                        .ok_or(Error::Invalid("missing video presentation timestamp"));
                }
                Err(ff::Error::Eof) if self.draining => return Ok(None),
                Err(AGAIN) if !self.draining => (),
                Err(e) => return Err(e.into()),
            }
            // Receive first: after EAGAIN the codec must accept input. Never
            // advance the demuxer over an unaccepted packet or ignore a failure.
            if self.read_packet(cancel)? {
                self.decoder.send_packet(&self.packet)?;
                native::release(&mut self.packet);
            } else {
                self.decoder.send_eof()?;
                self.draining = true;
            }
        }
    }

    fn read_packet(&mut self, cancel: &AtomicBool) -> Result<bool, Error> {
        loop {
            if cancel.load(Ordering::Relaxed) {
                return Err(Error::Cancelled);
            }
            let result = self.packet.read(&mut self.input);
            if cancel.load(Ordering::Relaxed) {
                return Err(Error::Cancelled);
            }
            match result {
                Ok(()) if self.packet.stream() != self.index => native::release(&mut self.packet),
                Ok(()) if self.packet.is_corrupt() => {
                    return Err(Error::Invalid("corrupt video packet"));
                }
                Ok(()) => return Ok(true),
                Err(ff::Error::Eof) => {
                    native::check_io(&self.input)?;
                    return Ok(false);
                }
                Err(e) => return Err(e.into()),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lecturejet_core::{SampleIndex48k, SampleSpan};

    fn plan() -> EditPlan {
        let at = |n| SampleIndex48k::new(n).unwrap();
        EditPlan::from_detected_cuts(
            at(100),
            &[
                SampleSpan::new(at(10), at(20)).unwrap(),
                SampleSpan::new(at(30), at(40)).unwrap(),
            ],
        )
        .unwrap()
    }

    #[test]
    fn keeps_partial_images_and_offsets() {
        let t = Timeline {
            plan: &plan(),
            audio_origin: 100,
            source: TimeBase::new(1, CLOCK).unwrap(),
        };
        let span = |a, b| {
            t.select(a, Some(b), 999)
                .unwrap()
                .map(|d| (d.pts, d.duration))
        };
        assert_eq!(span(-20, 250), Some((-20, 270)));
        assert_eq!(span(250, 400), None);
        assert_eq!(span(300, 450), Some((250, 50)));
        assert_eq!(span(200, 750), Some((200, 250)));
        assert_eq!(span(1600, 1700), Some((1300, 100)));
    }

    #[test]
    fn floor_signed_boundaries_and_require_explicit_tail() {
        let t = Timeline {
            plan: &plan(),
            audio_origin: 100,
            source: TimeBase::new(1, 1_000_000).unwrap(),
        };
        assert_eq!(
            t.select(-2, Some(2), 0).unwrap(),
            Some(Display {
                pts: -2,
                duration: 3
            })
        );
        assert_eq!(
            t.select(2, None, 2).unwrap(),
            Some(Display {
                pts: 1,
                duration: 1
            })
        );
        assert_eq!(t.select(0, Some(1), 1).unwrap(), None);
        assert!(t.select(2, None, 0).is_err());
        assert!(t.select(2, Some(2), 1).is_err());
        assert!(t.select(2, Some(1), 1).is_err());
        assert!(t.select(i64::MAX, None, 1).is_err());
    }
}
