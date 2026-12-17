use crate::{Error, ff};
use ff::{
    Rescale,
    format::context::{Output, StreamIo},
};
use std::{
    fs::File,
    os::unix::fs::MetadataExt,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

struct Lane {
    index: usize,
    encoder: ff::Rational,
    stream: ff::Rational,
}

/// The caller schedules packets in decode order and drains both encoders before finish.
pub(crate) struct Mux {
    output: Output,
    stage: File,
    video: Lane,
    audio: Lane,
    cancel: Arc<AtomicBool>,
    failed: bool,
    mp4_priming: Option<i64>,
    matroska_frame_size: Option<u32>,
}

impl Mux {
    pub(crate) fn new(
        file: File,
        profile: &crate::ResolvedProfile,
        video: &ff::encoder::video::Encoder,
        audio: &ff::encoder::audio::Encoder,
        cancel: Arc<AtomicBool>,
    ) -> Result<Self, Error> {
        check_cancel(&cancel)?;
        let format = profile.format;
        if !matches!(format, "mp4" | "matroska" | "webm") {
            return Err(Error::Invalid("unsupported output muxer"));
        }
        let io = StreamIo::from_write_seek(file.try_clone()?)?;
        let mut output = ff::format::output_to_stream(io, None, Some(format))?;
        native::bound_interleave(&mut output);

        // Copy codec parameters (including extradata and initial padding) from the
        // opened encoders. The muxer may replace either requested time base.
        let mut add = |encoder: &ff::codec::Context| -> Result<usize, Error> {
            let mut stream = output.add_stream_with(encoder)?;
            stream.set_time_base(time_base(encoder.time_base())?);
            Ok(stream.index())
        };
        let video_index = add(video)?;
        let audio_index = add(audio)?;
        if let Some(tag) = profile.tag {
            native::configure_hevc_mp4(&mut output, video_index, tag)?;
        }
        // The millisecond default in older movenc rounds partial audio tails.
        let mut options = ff::Dictionary::new();
        if format == "mp4" {
            options.set("movie_timescale", "720000");
        }
        let header = output
            .write_header_with(options)
            .map(|unused| unused.iter().next().is_none());
        check_cancel(&cancel)?;
        native::check_io(&mut output, false)?;
        if !header? {
            return Err(Error::Invalid("MP4 muxer rejected movie timescale"));
        }
        let lane = |index, encoder| -> Result<Lane, Error> {
            let stream = output
                .stream(index)
                .ok_or(Error::Invalid("missing mux stream"))?;
            Ok(Lane {
                index,
                encoder,
                stream: time_base(stream.time_base())?,
            })
        };
        Ok(Self {
            video: lane(video_index, video.time_base())?,
            audio: lane(audio_index, audio.time_base())?,
            output,
            stage: file,
            cancel,
            failed: false,
            mp4_priming: (format == "mp4").then(|| native::priming(audio)),
            matroska_frame_size: (format == "matroska").then(|| audio.frame_size()),
        })
    }

    pub(crate) fn video_time_base(&self) -> ff::Rational {
        self.video.stream
    }

    pub(crate) fn write(&mut self, video: bool, mut packet: ff::Packet) -> Result<(), Error> {
        self.check_active()?;
        // A rejected packet must not be followed by a successful receipt, even
        // for a muxer error that does not set AVIOContext.error.
        self.failed = true;
        if packet.size() == 0 && packet.side_data().len() == 0 {
            return Err(ff::Error::InvalidData.into());
        }
        let lane = if video { &self.video } else { &self.audio };
        if !video && let Some(size) = self.matroska_frame_size {
            native::preserve_tail(&mut packet, size)?;
        }
        packet.set_stream(lane.index);
        if !video && let Some(padding) = self.mp4_priming.take() {
            let pts = packet.pts().ok_or(Error::Invalid("missing audio PTS"))?;
            let onset = pts
                .checked_add(padding)
                .ok_or(Error::Invalid("priming overflow"))?;
            // movenc derives the empty edit from first PTS and the media
            // trim from first PTS - DTS when audio starts after video.
            if onset > 0 {
                packet.set_pts(Some(onset));
            }
        }
        // Round absolute video boundaries, not durations: adjacent images must
        // still share a boundary on the clock negotiated by the muxer.
        if video {
            let end = packet
                .pts()
                .and_then(|pts| pts.checked_add(packet.duration()))
                .ok_or(Error::Invalid("invalid video packet end"))?
                .rescale(lane.encoder, lane.stream);
            packet.rescale_ts(lane.encoder, lane.stream);
            let duration = packet
                .pts()
                .and_then(|pts| end.checked_sub(pts))
                .filter(|&d| d > 0)
                .ok_or(Error::Invalid("unrepresentable video interval"))?;
            packet.set_duration(duration);
        } else {
            // Keep negative priming timestamps and skip/discard side data intact.
            packet.rescale_ts(lane.encoder, lane.stream);
        }
        let result = native::interleave(&mut self.output, &mut packet);
        check_cancel(&self.cancel)?;
        native::check_io(&mut self.output, false)?;
        result?;
        self.failed = false;
        Ok(())
    }

    fn check_active(&self) -> Result<(), Error> {
        check_cancel(&self.cancel)?;
        if self.failed {
            return Err(Error::Invalid("previous mux write failed"));
        }
        Ok(())
    }

    /// The publication layer retains its own pinned handle for checked sync.
    pub(crate) fn finish(mut self) -> Result<(u64, u64, u64), Error> {
        self.check_active()?;
        let trailer = self.output.write_trailer();
        let flushed = native::check_io(&mut self.output, true);
        drop(self.output);
        check_cancel(&self.cancel)?;
        flushed?;
        trailer?;
        let meta = self.stage.metadata()?;
        Ok((meta.dev(), meta.ino(), meta.len()))
    }
}

fn check_cancel(cancel: &AtomicBool) -> Result<(), Error> {
    if cancel.load(Ordering::Relaxed) {
        return Err(Error::Cancelled);
    }
    Ok(())
}

fn time_base(base: ff::Rational) -> Result<ff::Rational, Error> {
    if base.0 <= 0 || base.1 <= 0 {
        return Err(Error::Invalid("invalid mux time base"));
    }
    Ok(base)
}

#[allow(unsafe_code)]
mod native {
    use super::*;
    use ff::{ffi, packet::Mut};

    pub(super) fn configure_hevc_mp4(
        output: &mut Output,
        index: usize,
        tag: crate::HevcTag,
    ) -> Result<(), Error> {
        let mut stream = output
            .stream_mut(index)
            .ok_or(Error::Invalid("missing video stream"))?;
        let value = match tag {
            crate::HevcTag::Hev1 => *b"hev1",
            crate::HevcTag::Hvc1 => *b"hvc1",
        };
        // hevc_vaapi can synthesize SPS/PPS that disagree with the packets. Let
        // movenc build hvcC from those packets before it strips hvc1 parameter sets.
        // add_stream_with made a stream-owned copy; free and null only that copy
        // before writing the header, leaving the live encoder untouched.
        unsafe {
            let params = &mut *(*stream.as_mut_ptr()).codecpar;
            ffi::av_freep((&raw mut params.extradata).cast());
            params.extradata_size = 0;
            params.codec_tag = u32::from_le_bytes(value);
        }
        Ok(())
    }

    // Matroska's fixed-frame AAC profile needs DiscardPadding. Older encoders
    // report a short final duration in samples but omit the packet side data.
    pub(super) fn preserve_tail(packet: &mut ff::Packet, size: u32) -> Result<(), Error> {
        let duration = packet.duration();
        if !(1..i64::from(size)).contains(&duration) {
            return Ok(());
        }
        let skip = ff::packet::side_data::Type::SkipSamples;
        if packet.side_data().any(|side| side.kind() == skip) {
            return Ok(());
        }
        let mut data = [0_u8; 10];
        data[4..8].copy_from_slice(&(size - duration as u32).to_le_bytes());
        // The packet owns the new side data; initialize all ten bytes before muxing.
        let dst =
            unsafe { ffi::av_packet_new_side_data(packet.as_mut_ptr(), skip.into(), data.len()) };
        if dst.is_null() {
            return Err(ff::Error::Other {
                errno: ff::error::ENOMEM,
            }
            .into());
        }
        unsafe { dst.copy_from_nonoverlapping(data.as_ptr(), data.len()) };
        Ok(())
    }

    pub(super) fn priming(audio: &ff::encoder::audio::Encoder) -> i64 {
        // Encoder delay is finalized at open and expressed in audio samples.
        i64::from(unsafe { (*audio.as_ptr()).initial_padding })
    }

    pub(super) fn bound_interleave(output: &mut Output) {
        // One second of DTS skew for sparse lanes. Zero disables the limit.
        // The caller separately bounds packet lookahead and checks progress.
        unsafe { (*output.as_mut_ptr()).max_interleave_delta = 1_000_000 };
    }

    pub(super) fn interleave(output: &mut Output, packet: &mut ff::Packet) -> Result<(), Error> {
        // FFmpeg consumes and blanks the packet. Use a mutable pointer rather
        // than 9.1.0's write_interleaved(&self) cast from a shared reference.
        let status =
            unsafe { ffi::av_interleaved_write_frame(output.as_mut_ptr(), packet.as_mut_ptr()) };
        if status < 0 {
            return Err(ff::Error::from(status).into());
        }
        Ok(())
    }

    pub(super) fn check_io(output: &mut Output, flush: bool) -> Result<(), Error> {
        // Output owns the custom StreamIo until drop. avio_flush returns void;
        // an earlier callback error also remains sticky across an empty flush.
        let status = unsafe {
            let io = (*output.as_mut_ptr()).pb;
            if io.is_null() {
                return Err(Error::Invalid("missing mux AVIO context"));
            }
            if flush {
                ffi::avio_flush(io);
            }
            (*io).error
        };
        if status < 0 {
            return Err(ff::Error::from(status).into());
        }
        Ok(())
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        fn failing_output() -> Output {
            let file = File::options().write(true).open("/dev/full").unwrap();
            let io = StreamIo::from_write_seek_with_capacity(file, 32).unwrap();
            ff::format::output_to_stream(io, None, Some("mp4")).unwrap()
        }

        fn write_bytes(output: &mut Output, bytes: &[u8]) {
            // Synchronous copy into the live custom AVIO buffer.
            unsafe {
                ffi::avio_write(
                    (*output.as_mut_ptr()).pb,
                    bytes.as_ptr(),
                    bytes.len() as i32,
                )
            };
        }

        fn assert_full(result: Result<(), Error>) {
            assert!(matches!(
                result,
                Err(Error::Native(ff::Error::Other { errno: ffi::ENOSPC }))
            ));
        }

        #[test]
        fn writer_failure_survives_flush() {
            let mut output = failing_output();
            write_bytes(&mut output, &[1; 64]);
            assert_full(check_io(&mut output, false));
            assert_full(check_io(&mut output, true));
        }

        #[test]
        fn buffered_tail_failure_is_sticky() {
            let mut output = failing_output();
            write_bytes(&mut output, &[1]);
            check_io(&mut output, false).unwrap();
            assert_full(check_io(&mut output, true));
            assert_full(check_io(&mut output, true));
        }
    }
}
