use crate::{Error, ff};
use ff::{codec, ffi, frame::Audio, packet::Mut, software::resampling};

pub fn ffmpeg_version() -> String {
    // libavutil returns a static NUL-terminated version string.
    unsafe { std::ffi::CStr::from_ptr(ffi::av_version_info()) }
        .to_string_lossy()
        .into_owned()
}

pub fn context(codec: ff::Codec) -> Result<codec::Context, Error> {
    let ctx = codec::Context::new_with_codec(codec);
    // The wrapper does not check avcodec_alloc_context3 before set_parameters.
    if unsafe { ctx.as_ptr().is_null() } {
        return Err(Error::Invalid("codec allocation failed"));
    }
    Ok(ctx)
}

pub fn frame() -> Result<Audio, Error> {
    let frame = Audio::empty();
    // Inspect only the pointer until av_frame_alloc is known to have succeeded.
    if unsafe { frame.as_ptr().is_null() } {
        return Err(Error::Invalid("frame allocation failed"));
    }
    Ok(frame)
}

pub fn has_custom_channel_layout(frame: &Audio) -> bool {
    // Inspect the live frame's order without retaining its map. The legacy
    // ChannelLayout wrapper exposes only a mask, not the native order.
    unsafe { (*frame.as_ptr()).ch_layout.order == ffi::AVChannelOrder::AV_CHANNEL_ORDER_CUSTOM }
}

pub fn allocate_pcm(frame: &mut Audio) -> Result<(), Error> {
    // Newly allocated audio frame with a validated format, layout and frame size.
    let status = unsafe { ffi::av_frame_get_buffer(frame.as_mut_ptr(), 0) };
    if status < 0 {
        return Err(ff::Error::from(status).into());
    }
    Ok(())
}

pub fn writable(frame: &mut Audio) -> Result<(), Error> {
    // The encoder can still reference the preceding frame's planes.
    let status = unsafe { ffi::av_frame_make_writable(frame.as_mut_ptr()) };
    if status < 0 {
        return Err(ff::Error::from(status).into());
    }
    Ok(())
}

pub fn release(packet: &mut ff::Packet) {
    // Packet::read requires an empty packet; unref leaves it reusable.
    unsafe { ffi::av_packet_unref(packet.as_mut_ptr()) };
}

#[cfg(test)]
pub fn read_byte(io: &mut ff::format::context::StreamIo) -> Result<u8, ff::Error> {
    let mut byte = 0;
    // StreamIo owns the live AVIO context and the byte is writable for this call.
    let status = unsafe { ffi::avio_read(io.as_mut_ptr(), &mut byte, 1) };
    if status < 0 {
        return Err(ff::Error::from(status));
    }
    assert_eq!(status, 1);
    Ok(byte)
}

pub fn check_io(input: &ff::format::context::Input) -> Result<(), Error> {
    // This context owns a live custom AVIO until after the packet loop.
    let status = unsafe { (*(*input.as_ptr()).pb).error };
    if status < 0 && ff::Error::from(status) != ff::Error::Eof {
        return Err(ff::Error::from(status).into());
    }
    Ok(())
}

pub fn prime_short_tail(swr: &mut resampling::Context) -> Result<(), Error> {
    // Supply two default 32-tap filter widths, scaled for downsampling.
    // The live context owns this padding; the caller discards its output.
    let count = 64 * swr.input().rate.div_ceil(swr.output().rate);
    if count > 4096 {
        return Err(Error::Invalid("excessive resampler padding"));
    }
    let status = unsafe { ffi::swr_inject_silence(swr.as_mut_ptr(), count as i32) };
    if status < 0 {
        return Err(ff::Error::from(status).into());
    }
    Ok(())
}

pub fn convert<'a>(
    swr: &mut resampling::Context,
    frame: Option<&Audio>,
    buffer: &'a mut Vec<f32>,
) -> Result<&'a [f32], Error> {
    let count = frame.map_or(0, |f| f.samples() as i32);
    // The live decoder frame owns all input planes for this synchronous call.
    // NULL input drains delay. Output is a single packed mono float plane.
    let input: *mut *const u8 = frame.map_or(std::ptr::null_mut(), |f| unsafe {
        (*f.as_ptr()).extended_data.cast()
    });
    let capacity = unsafe { ffi::swr_get_out_samples(swr.as_mut_ptr(), count) };
    if capacity < 0 {
        return Err(ff::Error::from(capacity).into());
    }
    let capacity = capacity.max(1);
    if capacity > 1_048_576 {
        return Err(Error::Invalid("excessive resampler output bound"));
    }
    buffer.resize(capacity as usize, 0.0);
    let mut output = buffer.as_mut_ptr().cast();
    // swr_convert writes at most capacity mono samples, without retaining pointers.
    let n = unsafe { ffi::swr_convert(swr.as_mut_ptr(), &raw mut output, capacity, input, count) };
    if n < 0 {
        return Err(ff::Error::from(n).into());
    }
    Ok(&buffer[..n as usize])
}
