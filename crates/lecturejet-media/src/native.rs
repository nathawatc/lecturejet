use crate::{Error, ff};
use ff::{codec, ffi, frame::Audio, packet::Mut, software::resampling};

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

pub fn release(packet: &mut ff::Packet) {
    // Packet::read requires an empty packet; unref leaves it reusable.
    unsafe { ffi::av_packet_unref(packet.as_mut_ptr()) };
}

pub fn check_io(input: &ff::format::context::Input) -> Result<(), Error> {
    // This context owns a live custom AVIO until after the packet loop.
    let status = unsafe { (*(*input.as_ptr()).pb).error };
    if status < 0 && ff::Error::from(status) != ff::Error::Eof {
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
    let input = frame.map_or(std::ptr::null(), |f| unsafe {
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
    let output = buffer.as_mut_ptr().cast();
    // swr_convert writes at most capacity mono samples, without retaining pointers.
    let n = unsafe { ffi::swr_convert(swr.as_mut_ptr(), &output, capacity, input, count) };
    if n < 0 {
        return Err(ff::Error::from(n).into());
    }
    Ok(&buffer[..n as usize])
}
