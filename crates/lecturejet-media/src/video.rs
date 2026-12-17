//! Shared linear and opt-in seeking pipeline. Fixed even-sized progressive video at source dimensions.
//! VAAPI: NV12, CQP 28, one reference, no B frames, async depth 4, ~4 s GOP.
//! Software: YUV420P, one thread, 120-frame GOP, no B frames or alt refs.
//! x264: veryfast CRF 20, no lookahead (avoid zerolatency's force-cfr).
//! VP8: constrained quality 10 / 2 Mbps; VP9: constant quality 30. Both use
//! good deadline, cpu-used 4, zero lag. Require one ordered packet per image.
//! All times including packet durations use 1/720000 s until mux rescaling.

#[allow(unsafe_code)]
mod adapter;
mod linear;
mod seek;
#[cfg(test)]
pub(crate) mod seek_tests;

use crate::{Error, ff, hw, native};
use ff::{
    Rescale, encoder::video::Encoder, format::Pixel, frame::Video as Frame, software::scaling,
};
use lecturejet_core::EditPlan;
use linear::{Display, Linear};
use std::{
    collections::VecDeque,
    path::Path,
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

/// Exact profile for one attempt. Hardware decode requires a pinned VAAPI
/// encoder. Retry with a fresh input and `hardware_decode: false` for upload.
pub(crate) struct Config<'a> {
    pub(crate) encoder_name: &'a str,
    pub(crate) global_header: bool,
    pub(crate) device: Option<&'a Path>,
    pub(crate) hardware_decode: bool,
    pub(crate) seek: bool,
}

enum Feed {
    Resident { pool: hw::Pool, size: (u32, u32) },
    Convert(Conversion),
}

struct Conversion {
    scaler: scaling::Context,
    converted: Frame,
    upload: Option<(hw::Pool, Frame)>,
}

impl Feed {
    fn convert(frame: &Frame, device: Option<&hw::Device>) -> Result<Self, Error> {
        let (w, h) = (frame.width(), frame.height());
        if frame.format() == Pixel::VAAPI {
            return Err(Error::Invalid(
                "unexpected hardware input to software scaler",
            ));
        }
        let (format, upload) = match device {
            Some(device) => (
                Pixel::NV12,
                Some((device.upload_pool(w, h)?, adapter::empty()?)),
            ),
            None => (Pixel::YUV420P, None),
        };
        let scaler =
            scaling::Context::get(frame.format(), w, h, format, w, h, scaling::Flags::BILINEAR)?;
        Ok(Self::Convert(Conversion {
            scaler,
            converted: adapter::output(w, h, format)?,
            upload,
        }))
    }

    fn pool(&self) -> Option<&hw::Pool> {
        match self {
            Self::Resident { pool, .. } => Some(pool),
            Self::Convert(cpu) => cpu.upload.as_ref().map(|(pool, _)| pool),
        }
    }

    fn prepare<'a>(
        &'a mut self,
        frame: &'a mut Frame,
        display: &Display,
    ) -> Result<&'a Frame, Error> {
        match self {
            Self::Resident { pool, size } => {
                if (frame.width(), frame.height()) != *size {
                    return Err(ff::Error::InputChanged.into());
                }
                pool.prepare_resident(frame, display.duration)?;
                frame.set_pts(Some(display.pts));
                Ok(frame)
            }
            Self::Convert(cpu) => cpu.prepare(frame, display),
        }
    }
}

impl Conversion {
    fn prepare(&mut self, frame: &Frame, display: &Display) -> Result<&Frame, Error> {
        adapter::convert(
            &mut self.scaler,
            frame,
            &mut self.converted,
            display.duration,
        )?;
        let output = match &mut self.upload {
            Some((pool, surface)) => {
                pool.upload(&self.converted, surface)?;
                surface
            }
            None => &mut self.converted,
        };
        output.set_pts(Some(display.pts));
        Ok(output)
    }
}

pub(crate) struct Video<'a> {
    source: Linear<'a>,
    feed: Feed,
    encoder: Encoder,
    first_pts: i64,
    pending: Option<Display>,
    submitted: VecDeque<Display>,
    draining: bool,
    cancel: Arc<AtomicBool>,
}

impl<'a> Video<'a> {
    pub(crate) fn seeks(&self) -> u64 {
        self.source.seeks
    }
    pub(crate) fn new(
        input: ff::format::context::Input,
        index: usize,
        plan: &'a EditPlan,
        audio_origin: i64,
        config: Config<'_>,
        cancel: Arc<AtomicBool>,
    ) -> Result<Self, Error> {
        if cancel.load(Ordering::Relaxed) {
            return Err(Error::Cancelled);
        }
        let device = match (config.encoder_name, config.device) {
            ("libx264" | "libvpx" | "libvpx-vp9", None) => None,
            ("h264_vaapi" | "hevc_vaapi", Some(path)) => Some(hw::Device::open(path)?),
            _ => {
                return Err(Error::Invalid(
                    "unsupported video encoder/device combination",
                ));
            }
        };
        let decoder_device = if config.hardware_decode {
            Some(
                device
                    .as_ref()
                    .ok_or(Error::Invalid("hardware decode needs a VAAPI encoder"))?,
            )
        } else {
            None
        };
        let rate_hint = input.stream(index).map(|stream| stream.avg_frame_rate());
        let mut source = Linear::new(
            input,
            index,
            plan,
            audio_origin,
            decoder_device,
            config.seek,
            &cancel,
        )?;
        let first = source
            .advance(&cancel)?
            .ok_or(Error::Invalid("no retained video frames"))?;
        let frame = &source.frame;
        let (w, h) = (frame.width(), frame.height());
        if w == 0 || h == 0 || w % 2 != 0 || h % 2 != 0 || frame.is_interlaced() {
            return Err(Error::Invalid("expected even-sized progressive video"));
        }
        let feed = match decoder_device {
            Some(device) => Feed::Resident {
                pool: device.decoded_pool(frame)?,
                size: (w, h),
            },
            None => Feed::convert(frame, device.as_ref())?,
        };
        let encoder = open_encoder(frame, &config, feed.pool(), rate_hint)?;
        Ok(Self {
            source,
            feed,
            encoder,
            first_pts: first.pts,
            pending: Some(first),
            submitted: VecDeque::with_capacity(MAX_DELAY),
            draining: false,
            cancel,
        })
    }

    /// Decoder and encoder share a verified VAAPI pool without CPU transfer.
    pub(crate) fn resident(&self) -> bool {
        matches!(self.feed, Feed::Resident { .. })
    }

    pub(crate) fn first_pts(&self) -> i64 {
        self.first_pts
    }

    pub(crate) fn encoder(&self) -> &Encoder {
        &self.encoder
    }

    pub(crate) fn next_packet(
        &mut self,
        origin: i64,
        stream: ff::Rational,
    ) -> Result<Option<ff::Packet>, Error> {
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
            // Omit sub-tick remnants before encoding, never by dropping a packet
            // that subsequent images may reference. Keep scheduling on the original clock.
            let clock = self.encoder.time_base();
            if display.pts.rescale(clock, stream)
                == (display.pts + display.duration).rescale(clock, stream)
            {
                continue;
            }
            #[cfg(test)]
            seek_tests::observe_video(&self.source.frame, display.pts, display.duration);
            let frame = self.feed.prepare(&mut self.source.frame, &display)?;
            self.encoder.send_frame(frame)?;
            self.submitted.push_back(display);
        }
    }
}

fn open_encoder(
    frame: &Frame,
    config: &Config<'_>,
    pool: Option<&hw::Pool>,
    rate_hint: Option<ff::Rational>,
) -> Result<Encoder, Error> {
    let name = config.encoder_name;
    let codec = ff::encoder::find_by_name(name).ok_or(ff::Error::EncoderNotFound)?;
    let mut video = native::context(codec)?.encoder().video()?;
    video.set_threading(ff::threading::Config::count(1));
    let mut flags = ff::codec::Flags::from_bits_retain(ff::ffi::AV_CODEC_FLAG_FRAME_DURATION);
    flags.set(ff::codec::Flags::GLOBAL_HEADER, config.global_header);
    video.set_flags(flags);
    video.set_width(frame.width());
    video.set_height(frame.height());
    video.set_format(if pool.is_some() {
        Pixel::VAAPI
    } else {
        Pixel::YUV420P
    });
    video.set_time_base((1, CLOCK as i32));
    video.set_gop(120);
    video.set_max_b_frames(0);
    video.set_aspect_ratio(frame.aspect_ratio());
    video.set_colorspace(frame.color_space());
    video.set_color_range(frame.color_range());
    video.set_color_primaries(frame.color_primaries());
    video.set_color_transfer_characteristic(frame.color_transfer_characteristic());
    if let Some(pool) = pool {
        // Rate only sizes the GOP and codec metadata, never the display clock.
        let rate = rate_hint
            .filter(|r| r.0 > 0 && r.1 > 0)
            .unwrap_or(ff::Rational(30, 1));
        let fps = (i64::from(rate.0) + i64::from(rate.1) / 2) / i64::from(rate.1);
        let gop = if fps == 0 { 120 } else { fps * 4 };
        if gop > i64::from(i32::MAX) {
            return Err(Error::Invalid("VAAPI GOP overflow"));
        }
        video.set_frame_rate(Some(rate));
        video.set_gop(gop as u32);
        video.set_quality(28);
        pool.configure(&mut video)?;
        return Ok(video.open_as(codec)?);
    }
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
