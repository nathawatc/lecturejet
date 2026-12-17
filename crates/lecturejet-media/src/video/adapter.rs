use super::Frame;
use crate::{Error, ff};
use ff::{ffi, software::scaling};

use ff::format::context::Input;

// Only AVC with out-of-band configuration and four-byte NAL lengths. The
// stream and its extradata are borrowed from this live demuxer, never cached.
pub(super) fn seekable_avc(input: &Input, index: usize) -> bool {
    let Some(stream) = input.stream(index) else {
        return false;
    };
    let params = stream.parameters();
    if !input.format().name().split(',').any(|name| name == "mov")
        || params.id() != ff::codec::Id::H264
    {
        return false;
    }
    unsafe {
        let p = &*params.as_ptr();
        let io = (*input.as_ptr()).pb;
        !io.is_null()
            && (*io).seekable & ffi::AVIO_SEEKABLE_NORMAL != 0
            && p.codec_tag == u32::from_le_bytes(*b"avc1")
            && p.extradata_size >= 7
            && !p.extradata.is_null()
            && *p.extradata == 1
            && *p.extradata.add(4) & 3 == 3
    }
}

pub(super) fn backward_key(input: &mut Input, index: usize, target: i64) -> Option<i64> {
    let mut stream = input.stream_mut(index)?;
    // Index entries can be invalidated by the next demux call. Copy only DTS.
    unsafe {
        let entry = ffi::avformat_index_get_entry_from_timestamp(
            stream.as_mut_ptr(),
            target,
            ffi::AVSEEK_FLAG_BACKWARD,
        )
        .as_ref()?;
        (entry.flags() == ffi::AVINDEX_KEYFRAME && entry.timestamp != ffi::AV_NOPTS_VALUE)
            .then_some(entry.timestamp)
    }
}

pub(super) fn seek_backward(input: &mut Input, index: usize, target: i64) -> Result<(), Error> {
    let index = i32::try_from(index).map_err(|_| Error::Invalid("video stream index overflow"))?;
    // Exclusive video demuxer; target is in this stream's native time base.
    let status =
        unsafe { ffi::av_seek_frame(input.as_mut_ptr(), index, target, ffi::AVSEEK_FLAG_BACKWARD) };
    if status < 0 {
        return Err(ff::Error::from(status).into());
    }
    crate::native::check_io(input)
}

pub(super) fn empty() -> Result<Frame, Error> {
    let frame = Frame::empty();
    // The binding does not check av_frame_alloc before accessing fields.
    if unsafe { frame.as_ptr().is_null() } {
        return Err(Error::Invalid("video frame allocation failed"));
    }
    Ok(frame)
}

pub(super) fn output(width: u32, height: u32, format: ff::format::Pixel) -> Result<Frame, Error> {
    let mut frame = empty()?;
    frame.set_width(width);
    frame.set_height(height);
    frame.set_format(format);
    // Fresh, configured frame; unlike Video::alloc, propagate allocation errors.
    let status = unsafe { ffi::av_frame_get_buffer(frame.as_mut_ptr(), 32) };
    if status < 0 {
        return Err(ff::Error::from(status).into());
    }
    Ok(frame)
}

pub(super) fn convert(
    scaler: &mut scaling::Context,
    src: &Frame,
    dst: &mut Frame,
    duration: i64,
) -> Result<(), Error> {
    let input = scaler.input();
    if (src.format(), src.width(), src.height()) != (input.format, input.width, input.height) {
        return Err(ff::Error::InputChanged.into());
    }
    let output = scaler.output();
    if (dst.format(), dst.width(), dst.height()) != (output.format, output.width, output.height) {
        return Err(ff::Error::OutputChanged.into());
    }
    // Both frames own their planes and match the fixed scaler configuration.
    // Detach any encoder references before writing. Context::run discards the
    // conversion result, so check the number of output rows here instead.
    let rows = unsafe {
        let status = ffi::av_frame_make_writable(dst.as_mut_ptr());
        if status < 0 {
            return Err(ff::Error::from(status).into());
        }
        let src = &*src.as_ptr();
        let dst = &mut *dst.as_mut_ptr();
        dst.duration = duration;
        ffi::sws_scale(
            scaler.as_mut_ptr(),
            src.data.as_ptr().cast(),
            src.linesize.as_ptr(),
            0,
            src.height,
            dst.data.as_ptr(),
            dst.linesize.as_ptr(),
        )
    };
    if rows < 0 {
        return Err(ff::Error::from(rows).into());
    }
    if rows as u32 != dst.height() {
        return Err(Error::Invalid("incomplete video conversion"));
    }
    Ok(())
}
