//! Linear software reference. Fixed, even-sized progressive video converted to
//! 8-bit YUV420P at source size; no HDR processing, deinterlace or resizing.
//! Single-thread, 120-frame GOP ceiling, no B frames or alternate references.
//! x264: veryfast CRF 20, no lookahead (avoid zerolatency's force-cfr).
//! VP8: constrained quality 10 / 2 Mbps; VP9: constant quality 30. Both use
//! good deadline, cpu-used 4, zero lag. Require one ordered packet per image.
//! All times including packet durations use 1/720000 s until mux rescaling.

#[allow(unsafe_code)]
mod adapter;
mod linear;

use crate::{Error, ff, native};
use ff::{encoder::video::Encoder, frame::Video as Frame, software::scaling};
use lecturejet_core::EditPlan;
use linear::{Display, Linear};
use std::{
    collections::VecDeque,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

const CLOCK: u32 = 720_000;
const AGAIN: ff::Error = ff::Error::Other {
    errno: ff::error::EAGAIN,
};
const MAX_DELAY: usize = 16;

pub(crate) struct Video<'a> {
    source: Linear<'a>,
    scaler: scaling::Context,
    converted: Frame,
    encoder: Encoder,
    first_pts: i64,
    origin: Option<i64>,
    pending: Option<Display>,
    submitted: VecDeque<Display>,
    draining: bool,
    cancel: Arc<AtomicBool>,
}

impl<'a> Video<'a> {
    pub(crate) fn new(
        input: ff::format::context::Input,
        index: usize,
        plan: &'a EditPlan,
        audio_origin: i64,
        encoder_name: &str,
        global_header: bool,
        cancel: Arc<AtomicBool>,
    ) -> Result<Self, Error> {
        if cancel.load(Ordering::Relaxed) {
            return Err(Error::Cancelled);
        }
        if !matches!(encoder_name, "libx264" | "libvpx" | "libvpx-vp9") {
            return Err(Error::Invalid("unsupported software video encoder"));
        }
        let rate_hint = input.stream(index).map(|stream| stream.avg_frame_rate());
        let mut source = Linear::new(input, index, plan, audio_origin, &cancel)?;
        let first = source
            .advance(&cancel)?
            .ok_or(Error::Invalid("no retained video frames"))?;
        let frame = &source.frame;
        let (w, h) = (frame.width(), frame.height());
        if w == 0 || h == 0 || w % 2 != 0 || h % 2 != 0 || frame.is_interlaced() {
            return Err(Error::Invalid("expected even-sized progressive video"));
        }
        let scaler = scaling::Context::get(
            frame.format(),
            w,
            h,
            ff::format::Pixel::YUV420P,
            w,
            h,
            scaling::Flags::BILINEAR,
        )?;
        let converted = adapter::output(w, h)?;
        let encoder = open_encoder(frame, encoder_name, global_header, rate_hint)?;
        Ok(Self {
            source,
            scaler,
            converted,
            encoder,
            first_pts: first.pts,
            origin: None,
            pending: Some(first),
            submitted: VecDeque::with_capacity(MAX_DELAY),
            draining: false,
            cancel,
        })
    }

    pub(crate) fn first_pts(&self) -> i64 {
        self.first_pts
    }
    pub(crate) fn set_origin(&mut self, origin: i64) {
        self.origin = Some(origin);
    }
    pub(crate) fn encoder(&self) -> &Encoder {
        &self.encoder
    }

    pub(crate) fn next_packet(&mut self) -> Result<Option<ff::Packet>, Error> {
        let origin = self
            .origin
            .ok_or(Error::Invalid("missing shared video origin"))?;
        let mut packet = ff::Packet::empty();
        loop {
            if self.cancel.load(Ordering::Relaxed) {
                return Err(Error::Cancelled);
            }
            // Poll before feeding, including across calls: sending after receive
            // EAGAIN must progress, and no new input is legal after flush.
            match self.encoder.receive_packet(&mut packet) {
                Ok(()) => {
                    let display = self
                        .submitted
                        .pop_front()
                        .ok_or(Error::Invalid("unexpected video packet"))?;
                    if packet.pts() != Some(display.pts) {
                        return Err(Error::Invalid("unexpected encoded video timestamp"));
                    }
                    // Not all encoders propagate AVFrame.duration, especially at EOF.
                    packet.set_duration(display.duration);
                    return Ok(Some(packet));
                }
                Err(ff::Error::Eof) if self.draining && self.submitted.is_empty() => {
                    return Ok(None);
                }
                Err(ff::Error::Eof) => return Err(Error::Invalid("premature video encoder EOF")),
                Err(AGAIN) if !self.draining => (),
                Err(e) => return Err(e.into()),
            }
            let next = match self.pending.take() {
                Some(first) => Some(first),
                None => self.source.advance(&self.cancel)?,
            };
            let Some(mut display) = next else {
                self.encoder.send_eof()?;
                self.draining = true;
                continue;
            };
            if self.submitted.len() == MAX_DELAY {
                return Err(Error::Invalid("excessive video encoder delay"));
            }
            display.pts = display
                .pts
                .checked_sub(origin)
                .filter(|&pts| pts >= 0 && pts.checked_add(display.duration).is_some())
                .ok_or(Error::Invalid("invalid video output interval"))?;
            if self.source.frame.is_interlaced() {
                return Err(Error::Invalid("interlaced video unsupported"));
            }
            adapter::convert(
                &mut self.scaler,
                &self.source.frame,
                &mut self.converted,
                display.duration,
            )?;
            self.converted.set_pts(Some(display.pts));
            self.encoder.send_frame(&self.converted)?;
            self.submitted.push_back(display);
        }
    }
}

fn open_encoder(
    frame: &Frame,
    name: &str,
    global_header: bool,
    rate_hint: Option<ff::Rational>,
) -> Result<Encoder, Error> {
    let codec = ff::encoder::find_by_name(name).ok_or(ff::Error::EncoderNotFound)?;
    let mut video = native::context(codec)?.encoder().video()?;
    video.set_threading(ff::threading::Config::count(1));
    let mut flags = ff::codec::Flags::from_bits_retain(ff::ffi::AV_CODEC_FLAG_FRAME_DURATION);
    if global_header {
        flags |= ff::codec::Flags::GLOBAL_HEADER;
    }
    video.set_flags(flags);
    video.set_width(frame.width());
    video.set_height(frame.height());
    video.set_format(ff::format::Pixel::YUV420P);
    video.set_time_base((1, CLOCK as i32));
    video.set_gop(120);
    video.set_max_b_frames(0);
    video.set_aspect_ratio(frame.aspect_ratio());
    video.set_colorspace(frame.color_space());
    video.set_color_range(frame.color_range());
    video.set_color_primaries(frame.color_primaries());
    video.set_color_transfer_characteristic(frame.color_transfer_characteristic());
    let mut opts = ff::Dictionary::new();
    if name == "libx264" {
        // Without a rate hint x264 sizes its level for 720000 frames/s.
        // Budget for 60 fps if unknown; never use this for timing or force CFR.
        let rate = rate_hint
            .filter(|r| r.0 > 0 && r.1 > 0)
            .unwrap_or(ff::Rational(60, 1));
        video.set_frame_rate(Some(rate));
        opts.set("preset", "veryfast");
        opts.set("crf", "20");
        opts.set("rc-lookahead", "0");
        opts.set("mbtree", "0");
    } else {
        opts.set("deadline", "good");
        opts.set("cpu-used", "4");
        opts.set("lag-in-frames", "0");
        opts.set("auto-alt-ref", "0");
        if name == "libvpx" {
            video.set_bit_rate(2_000_000);
            opts.set("crf", "10");
        } else {
            video.set_bit_rate(0);
            opts.set("crf", "30");
        }
    }
    Ok(video.open_as_with(codec, opts)?)
}
