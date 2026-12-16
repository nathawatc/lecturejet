use super::Frame;
use crate::{Error, ff};
use ff::{ffi, software::scaling};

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
