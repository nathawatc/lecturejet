use crate::{Error, ff};
use ff::{
    ffi::{
        self,
        AVHWDeviceType::AV_HWDEVICE_TYPE_VAAPI,
        AVPixelFormat::{AV_PIX_FMT_NV12, AV_PIX_FMT_VAAPI},
    },
    frame::Video,
};
use std::{ffi::CString, os::unix::ffi::OsStrExt, path::Path, ptr};

fn check(status: i32) -> Result<(), Error> {
    if status < 0 {
        return Err(ff::Error::from(status).into());
    }
    Ok(())
}

// One owning AVBufferRef, never a borrowed pointer into a codec or frame.
struct Buffer(*mut ffi::AVBufferRef);

impl Buffer {
    fn owned(raw: *mut ffi::AVBufferRef) -> Result<Self, Error> {
        if raw.is_null() {
            return Err(Error::Invalid("VAAPI buffer reference allocation failed"));
        }
        Ok(Self(raw))
    }

    // Immediately transfer the new reference to an owning frame pool or codec.
    fn retain(&self) -> Result<*mut ffi::AVBufferRef, Error> {
        let raw = unsafe { ffi::av_buffer_ref(self.0) };
        if raw.is_null() {
            return Err(Error::Invalid("VAAPI buffer reference failed"));
        }
        Ok(raw)
    }
}

impl Drop for Buffer {
    fn drop(&mut self) {
        unsafe { ffi::av_buffer_unref(&mut self.0) };
    }
}

pub(crate) struct Device {
    buffer: Buffer,
}
pub(crate) struct Pool {
    buffer: Buffer,
}

// FFmpeg supplies a NONE-terminated array for the duration of the callback.
// Do not accept a software format even on a repeated call after VAAPI failure.
unsafe extern "C" fn vaapi_only(
    ctx: *mut ffi::AVCodecContext,
    mut formats: *const ffi::AVPixelFormat,
) -> ffi::AVPixelFormat {
    use ffi::AVPixelFormat::AV_PIX_FMT_NONE;
    while !formats.is_null() {
        match unsafe { *formats } {
            AV_PIX_FMT_VAAPI => {
                // Only legal inside get_format, with a format actually offered.
                // FFmpeg resets hw_frames_ctx before each negotiation. Use the
                // decoder's alignment and layout, but never a grow-on-demand pool.
                unsafe {
                    let mut frames = ptr::null_mut();
                    if ffi::avcodec_get_hw_frames_parameters(
                        ctx,
                        (*ctx).hw_device_ctx,
                        AV_PIX_FMT_VAAPI,
                        &mut frames,
                    ) < 0
                        || frames.is_null()
                    {
                        return AV_PIX_FMT_NONE;
                    }
                    let pool = &mut *(*frames).data.cast::<ffi::AVHWFramesContext>();
                    // Dynamic default: budget 20 decoder surfaces. Add 12 for
                    // lookahead, async submissions and encoder references.
                    let count = pool.initial_pool_size.max(20).saturating_add(12);
                    pool.initial_pool_size = count;
                    if count > 64
                        || pool.sw_format != AV_PIX_FMT_NV12
                        || ffi::av_hwframe_ctx_init(frames) < 0
                    {
                        ffi::av_buffer_unref(&mut frames);
                        return AV_PIX_FMT_NONE;
                    }
                    (*ctx).hw_frames_ctx = frames;
                }
                return AV_PIX_FMT_VAAPI;
            }
            AV_PIX_FMT_NONE => break,
            _ => formats = unsafe { formats.add(1) },
        }
    }
    AV_PIX_FMT_NONE
}

impl Device {
    pub(crate) fn open(path: &Path) -> Result<Self, Error> {
        let name = CString::new(path.as_os_str().as_bytes())
            .map_err(|_| Error::Invalid("invalid VAAPI device path"))?;
        if name.as_bytes().is_empty() {
            return Err(Error::Invalid("empty VAAPI device path"));
        }
        let mut raw = ptr::null_mut();
        // Explicit node only: never let FFmpeg select a different default GPU.
        check(unsafe {
            ffi::av_hwdevice_ctx_create(
                &mut raw,
                AV_HWDEVICE_TYPE_VAAPI,
                name.as_ptr(),
                ptr::null_mut(),
                0,
            )
        })
        .map_err(|e| {
            std::io::Error::other(format!("cannot open VAAPI device {}: {e}", path.display()))
        })?;
        Ok(Self {
            buffer: Buffer::owned(raw)?,
        })
    }

    pub(crate) fn configure_decoder(
        &self,
        codec: ff::Codec,
        ctx: &mut ff::codec::Context,
    ) -> Result<(), Error> {
        // FFmpeg owns the static configuration list, terminated by NULL.
        let required = ffi::AV_CODEC_HW_CONFIG_METHOD_HW_DEVICE_CTX as i32
            | ffi::AV_CODEC_HW_CONFIG_METHOD_HW_FRAMES_CTX as i32;
        let mut index = 0;
        loop {
            let config = unsafe { ffi::avcodec_get_hw_config(codec.as_ptr(), index).as_ref() }
                .ok_or(Error::Invalid(
                    "decoder does not support a VAAPI device context",
                ))?;
            if config.device_type == AV_HWDEVICE_TYPE_VAAPI
                && config.pix_fmt == AV_PIX_FMT_VAAPI
                && config.methods & required == required
            {
                break;
            }
            index += 1;
        }
        // Decoder takes ownership of this reference before avcodec_open2.
        unsafe {
            let raw = &mut *ctx.as_mut_ptr();
            raw.hw_device_ctx = self.buffer.retain()?;
            raw.get_format = Some(vaapi_only);
        }
        Ok(())
    }

    pub(crate) fn decoded_pool(&self, frame: &Video) -> Result<Pool, Error> {
        if frame.format() != ff::format::Pixel::VAAPI {
            return Err(Error::Invalid("expected VAAPI decoder surface"));
        }
        // The decoded frame pins the complete reference chain during inspection.
        // The pool may be aligned to coded dimensions larger than the visible image.
        unsafe {
            let raw = (*frame.as_ptr()).hw_frames_ctx;
            let reference = raw
                .as_ref()
                .ok_or(Error::Invalid("missing VAAPI decoder pool"))?;
            let pool = &*reference.data.cast::<ffi::AVHWFramesContext>();
            if pool.device_ctx != (*self.buffer.0).data.cast()
                || pool.format != AV_PIX_FMT_VAAPI
                || pool.sw_format != AV_PIX_FMT_NV12
                || pool.width < frame.width() as i32
                || pool.height < frame.height() as i32
                || !(32..=64).contains(&pool.initial_pool_size)
            {
                return Err(Error::Invalid("incompatible VAAPI decoded frame pool"));
            }
            Ok(Pool {
                buffer: Buffer::owned(ffi::av_buffer_ref(raw))?,
            })
        }
    }

    pub(crate) fn upload_pool(&self, width: u32, height: u32) -> Result<Pool, Error> {
        // av_hwframe_ctx_alloc retains the device. Only mutate the uninitialized
        // context here, before exposing it to the encoder or allocating frames.
        let pool = Buffer::owned(unsafe { ffi::av_hwframe_ctx_alloc(self.buffer.0) })?;
        unsafe {
            let ctx = &mut *(*pool.0).data.cast::<ffi::AVHWFramesContext>();
            ctx.format = AV_PIX_FMT_VAAPI;
            ctx.sw_format = AV_PIX_FMT_NV12;
            ctx.width = width as i32;
            ctx.height = height as i32;
            ctx.initial_pool_size = 16;
            check(ffi::av_hwframe_ctx_init(pool.0))?;
        }
        Ok(Pool { buffer: pool })
    }
}

impl Pool {
    pub(crate) fn configure(&self, ctx: &mut ff::codec::Context) -> Result<(), Error> {
        // The codec owns both references even if a later option/open fails.
        unsafe {
            let raw = &mut *ctx.as_mut_ptr();
            raw.hw_frames_ctx = self.buffer.retain()?;
            let frames = &*(*self.buffer.0).data.cast::<ffi::AVHWFramesContext>();
            raw.hw_device_ctx = ffi::av_buffer_ref(frames.device_ref);
            if raw.hw_device_ctx.is_null() {
                return Err(Error::Invalid("VAAPI encoder device reference failed"));
            }
            raw.refs = 1;
            let flags = ffi::AV_OPT_SEARCH_CHILDREN;
            check(ffi::av_opt_set(
                ctx.as_mut_ptr().cast(),
                c"rc_mode".as_ptr(),
                c"CQP".as_ptr(),
                flags,
            ))?;
            check(ffi::av_opt_set_int(
                ctx.as_mut_ptr().cast(),
                c"async_depth".as_ptr(),
                4,
                flags,
            ))?;
        }
        Ok(())
    }

    pub(crate) fn prepare_resident(&self, frame: &mut Video, duration: i64) -> Result<(), Error> {
        // Only edit this owned header. The decoder's DPB and encoder have their
        // own references to the surface; no mapping, download or plane access.
        unsafe {
            let raw = &mut *frame.as_mut_ptr();
            if raw.format != AV_PIX_FMT_VAAPI as i32
                || raw.hw_frames_ctx.is_null()
                || (*raw.hw_frames_ctx).data != (*self.buffer.0).data
            {
                return Err(Error::Invalid("VAAPI decoder changed frame pool"));
            }
            raw.duration = duration;
            raw.pict_type = ffi::AVPictureType::AV_PICTURE_TYPE_NONE;
            raw.flags &= !ffi::AV_FRAME_FLAG_KEY;
        }
        Ok(())
    }

    pub(crate) fn upload(&self, src: &Video, dst: &mut Video) -> Result<(), Error> {
        // Reuse the frame header, not a surface still in the async encoder.
        unsafe {
            ffi::av_frame_unref(dst.as_mut_ptr());
            check(ffi::av_hwframe_get_buffer(
                self.buffer.0,
                dst.as_mut_ptr(),
                0,
            ))?;
            check(ffi::av_hwframe_transfer_data(
                dst.as_mut_ptr(),
                src.as_ptr(),
                0,
            ))?;
            (*dst.as_mut_ptr()).duration = src.duration();
        }
        Ok(())
    }
}
