//! Windows video output: D3D11VA on a private device (software fallback), drawn to a shared D3D11 texture.

use std::ptr::null_mut;

use anyhow::{bail, Context, Result};
use ffmpeg_sys_next as ff;
use windows::core::Interface;
use windows::Win32::Graphics::Direct3D11::ID3D11Texture2D;

use super::display_size;
use crate::convert::{Converter, InputFormat};
use crate::d3d::{Device, SharedSurface};
use crate::ffi::{Decoder, Params};
use crate::player::SurfaceInfo;

/// `SWS_BILINEAR` from libswscale.
const SWS_BILINEAR: i32 = 2;

/// `AVD3D11VADeviceContext` from libavutil/hwcontext_d3d11va.h.
#[repr(C)]
struct D3d11vaDeviceContext {
    device: *mut std::ffi::c_void,
    device_context: *mut std::ffi::c_void,
    video_device: *mut std::ffi::c_void,
    video_context: *mut std::ffi::c_void,
    lock: Option<unsafe extern "C" fn(*mut std::ffi::c_void)>,
    unlock: Option<unsafe extern "C" fn(*mut std::ffi::c_void)>,
    lock_ctx: *mut std::ffi::c_void,
}

unsafe extern "C" fn get_format(_: *mut ff::AVCodecContext, formats: *const ff::AVPixelFormat) -> ff::AVPixelFormat {
    let mut at = formats;
    while *at != ff::AVPixelFormat::AV_PIX_FMT_NONE {
        if *at == ff::AVPixelFormat::AV_PIX_FMT_D3D11 {
            return *at;
        }
        at = at.add(1);
    }
    *formats
}

pub(super) struct Output {
    device: Device,
    surface: Option<SharedSurface>,
    converter: Option<Converter>,
    sws: *mut ff::SwsContext,
}

impl Drop for Output {
    fn drop(&mut self) {
        unsafe { ff::sws_freeContext(self.sws) };
    }
}

impl Output {
    pub(super) fn new() -> Result<Self> {
        Ok(Self { device: Device::create()?, surface: None, converter: None, sws: null_mut() })
    }
}

pub(super) fn hardware(format: i32) -> bool {
    format == ff::AVPixelFormat::AV_PIX_FMT_D3D11 as i32
}

pub(super) fn open_decoder(params: &Params, output: &Output, hardware: bool) -> Result<Decoder> {
    Decoder::open(params, |codec| unsafe {
        if !hardware {
            return;
        }
        let hw = ff::av_hwdevice_ctx_alloc(ff::AVHWDeviceType::AV_HWDEVICE_TYPE_D3D11VA);
        if hw.is_null() {
            return;
        }
        let context = (*hw).data as *mut ff::AVHWDeviceContext;
        let d3d = (*context).hwctx as *mut D3d11vaDeviceContext;
        (*d3d).device = output.device.device.clone().into_raw();
        let mut hw = hw;
        if ff::av_hwdevice_ctx_init(hw) >= 0 {
            (*codec).hw_device_ctx = ff::av_buffer_ref(hw);
            (*codec).get_format = Some(get_format);
            // The converter holds a view per pool slice; extra frames keep the decoder ahead.
            (*codec).extra_hw_frames = 4;
            // Some channels signal Main 10 over 8-bit pictures; the Main decoder handles them.
            (*codec).hwaccel_flags |= ff::AV_HWACCEL_FLAG_ALLOW_PROFILE_MISMATCH;
        }
        ff::av_buffer_unref(&mut hw);
    })
}

/// Draws the frame to the shared surface; returns its info when a new surface was created.
pub(super) unsafe fn show(output: &mut Output, frame: *mut ff::AVFrame) -> Result<Option<SurfaceInfo>> {
    let (width, height) = ((*frame).width as u32, (*frame).height as u32);
    let size = display_size(frame);
    let mut made = None;
    if output.surface.as_ref().is_none_or(|s| (s.width, s.height) != size) {
        let surface = SharedSurface::create(&output.device.device, size.0, size.1)?;
        made = Some(SurfaceInfo { handle: surface.handle.0 as isize, id: surface.id, width: size.0, height: size.1 });
        output.surface = Some(surface);
    }
    let target = output.surface.as_ref().expect("surface");
    if (*frame).format == ff::AVPixelFormat::AV_PIX_FMT_D3D11 as i32 {
        let flags = (*frame).flags;
        let format = InputFormat {
            width,
            height,
            interlaced: flags & ff::AV_FRAME_FLAG_INTERLACED != 0,
            top_field_first: flags & ff::AV_FRAME_FLAG_TOP_FIELD_FIRST != 0,
            bt709: height >= 720,
        };
        if output.converter.as_ref().is_none_or(|c| !c.matches(&format, size)) {
            output.converter =
                Some(Converter::new(&output.device.device, &output.device.context, format, size)?);
        }
        let texture = ID3D11Texture2D::from_raw_borrowed(&(*frame).data[0].cast()).context("frame texture")?.clone();
        let slice = (*frame).data[1] as usize as u32;
        output.converter.as_mut().expect("converter").blit(&texture, slice, target)?;
    } else {
        upload_software(&mut output.sws, frame, &output.device, target)?;
    }
    Ok(made)
}

unsafe fn upload_software(
    sws: &mut *mut ff::SwsContext,
    frame: *mut ff::AVFrame,
    device: &Device,
    target: &SharedSurface,
) -> Result<()> {
    let (w, h) = ((*frame).width, (*frame).height);
    *sws = ff::sws_getCachedContext(
        *sws,
        w,
        h,
        std::mem::transmute::<i32, ff::AVPixelFormat>((*frame).format),
        target.width as i32,
        target.height as i32,
        ff::AVPixelFormat::AV_PIX_FMT_BGRA,
        SWS_BILINEAR,
        null_mut(),
        null_mut(),
        std::ptr::null(),
    );
    if sws.is_null() {
        bail!("no scaler");
    }
    let stride = target.width as usize * 4;
    let mut pixels = vec![0u8; stride * target.height as usize];
    let destination = [pixels.as_mut_ptr(), null_mut(), null_mut(), null_mut()];
    let strides = [stride as i32, 0, 0, 0];
    ff::sws_scale(*sws, (*frame).data.as_ptr() as _, (*frame).linesize.as_ptr(), 0, h, destination.as_ptr(), strides.as_ptr());
    target.write(|| {
        device.context.UpdateSubresource(&target.texture, 0, None, pixels.as_ptr().cast(), stride as u32, 0);
        device.context.Flush();
        Ok(())
    })
}
