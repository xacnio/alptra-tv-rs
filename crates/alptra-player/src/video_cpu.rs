//! Non-Windows video output: hardware decode (VA-API, VideoToolbox) with readback, or software decode,
//! then scaled to a CPU BGRA frame for the UI to upload.

use std::ptr::null_mut;
use std::sync::Arc;

use alptra_frames::Frame as Picture;
use anyhow::{bail, Result};
use ffmpeg_sys_next as ff;

use super::display_size;
use crate::ffi::{Decoder, Frame, Params};
use crate::player::SurfaceInfo;

/// `SWS_BILINEAR` from libswscale.
const SWS_BILINEAR: i32 = 2;

#[cfg(target_os = "macos")]
const HW_DEVICE: ff::AVHWDeviceType = ff::AVHWDeviceType::AV_HWDEVICE_TYPE_VIDEOTOOLBOX;
#[cfg(target_os = "macos")]
const HW_FORMAT: ff::AVPixelFormat = ff::AVPixelFormat::AV_PIX_FMT_VIDEOTOOLBOX;
#[cfg(not(target_os = "macos"))]
const HW_DEVICE: ff::AVHWDeviceType = ff::AVHWDeviceType::AV_HWDEVICE_TYPE_VAAPI;
#[cfg(not(target_os = "macos"))]
const HW_FORMAT: ff::AVPixelFormat = ff::AVPixelFormat::AV_PIX_FMT_VAAPI;

unsafe extern "C" fn get_format(_: *mut ff::AVCodecContext, formats: *const ff::AVPixelFormat) -> ff::AVPixelFormat {
    let mut at = formats;
    while *at != ff::AVPixelFormat::AV_PIX_FMT_NONE {
        if *at == HW_FORMAT {
            return *at;
        }
        at = at.add(1);
    }
    *formats
}

pub(super) struct Output {
    picture: Option<Arc<Picture>>,
    sws: *mut ff::SwsContext,
    /// Hardware frame read back to system memory.
    copy: Frame,
}

impl Drop for Output {
    fn drop(&mut self) {
        unsafe { ff::sws_freeContext(self.sws) };
    }
}

impl Output {
    pub(super) fn new() -> Result<Self> {
        Ok(Self { picture: None, sws: null_mut(), copy: Frame::new() })
    }
}

pub(super) fn hardware(format: i32) -> bool {
    format == HW_FORMAT as i32
}

pub(super) fn open_decoder(params: &Params, _: &Output, hardware: bool) -> Result<Decoder> {
    Decoder::open(params, |codec| unsafe {
        if !hardware {
            return;
        }
        let mut hw = null_mut();
        if ff::av_hwdevice_ctx_create(&mut hw, HW_DEVICE, std::ptr::null(), null_mut(), 0) >= 0 {
            (*codec).hw_device_ctx = ff::av_buffer_ref(hw);
            (*codec).get_format = Some(get_format);
            (*codec).hwaccel_flags |= ff::AV_HWACCEL_FLAG_ALLOW_PROFILE_MISMATCH;
            ff::av_buffer_unref(&mut hw);
        }
    })
}

/// Writes the frame to the output picture; returns its info when a new picture was created.
pub(super) unsafe fn show(output: &mut Output, frame: *mut ff::AVFrame) -> Result<Option<SurfaceInfo>> {
    let size = display_size(frame);
    let mut made = None;
    if output.picture.as_ref().is_none_or(|p| (p.width, p.height) != size) {
        let picture = Picture::create(size.0, size.1);
        made = Some(SurfaceInfo { handle: 0, id: picture.id, width: size.0, height: size.1 });
        output.picture = Some(picture);
    }
    let mut source = frame;
    if hardware((*frame).format) {
        ff::av_frame_unref(output.copy.0);
        if ff::av_hwframe_transfer_data(output.copy.0, frame, 0) < 0 {
            bail!("reading the frame back");
        }
        source = output.copy.0;
    }
    let target = output.picture.as_ref().expect("picture");
    let (w, h) = ((*source).width, (*source).height);
    output.sws = ff::sws_getCachedContext(
        output.sws,
        w,
        h,
        std::mem::transmute::<i32, ff::AVPixelFormat>((*source).format),
        target.width as i32,
        target.height as i32,
        ff::AVPixelFormat::AV_PIX_FMT_BGRA,
        SWS_BILINEAR,
        null_mut(),
        null_mut(),
        std::ptr::null(),
    );
    if output.sws.is_null() {
        bail!("no scaler");
    }
    let stride = target.width as i32 * 4;
    let sws = output.sws;
    target.write(|pixels| {
        let destination = [pixels.as_mut_ptr(), null_mut(), null_mut(), null_mut()];
        let strides = [stride, 0, 0, 0];
        ff::sws_scale(sws, (*source).data.as_ptr() as _, (*source).linesize.as_ptr(), 0, h, destination.as_ptr(), strides.as_ptr());
    });
    Ok(made)
}
