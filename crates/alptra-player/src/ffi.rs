//! Small owned wrappers over FFmpeg objects that cross threads.

use std::ffi::CStr;
use std::ptr::null;

use anyhow::{bail, Result};
use ffmpeg_sys_next as ff;

pub fn check(code: i32, what: &str) -> Result<i32> {
    if code < 0 {
        bail!("{what}: {}", error_text(code));
    }
    Ok(code)
}

pub fn error_text(code: i32) -> String {
    let mut buffer = [0i8; 256];
    unsafe { ff::av_strerror(code, buffer.as_mut_ptr(), buffer.len()) };
    unsafe { CStr::from_ptr(buffer.as_ptr()) }.to_string_lossy().into_owned()
}

pub fn seconds(ticks: i64, time_base: ff::AVRational) -> Option<f64> {
    (ticks != ff::AV_NOPTS_VALUE && time_base.den != 0)
        .then(|| ticks as f64 * time_base.num as f64 / time_base.den as f64)
}

/// A demuxed packet.
pub struct Packet(*mut ff::AVPacket);

unsafe impl Send for Packet {}

impl Packet {
    /// Takes the contents of `source`, leaving it blank.
    pub fn take(source: *mut ff::AVPacket) -> Self {
        unsafe {
            let packet = ff::av_packet_alloc();
            ff::av_packet_move_ref(packet, source);
            Self(packet)
        }
    }

    pub fn as_ptr(&self) -> *mut ff::AVPacket {
        self.0
    }

    pub fn size(&self) -> usize {
        unsafe { (*self.0).size.max(0) as usize }
    }

    pub fn pts(&self) -> i64 {
        unsafe { (*self.0).pts }
    }

    /// DTS, falling back to PTS.
    pub fn dts(&self) -> i64 {
        unsafe {
            if (*self.0).dts != ff::AV_NOPTS_VALUE {
                (*self.0).dts
            } else {
                (*self.0).pts
            }
        }
    }

    pub fn duration(&self) -> i64 {
        unsafe { (*self.0).duration.max(0) }
    }
}

impl Drop for Packet {
    fn drop(&mut self) {
        unsafe { ff::av_packet_free(&mut self.0) };
    }
}

/// Owned copy of a stream's codec parameters, so decoders can be opened off the demux thread.
pub struct Params(*mut ff::AVCodecParameters);

unsafe impl Send for Params {}
unsafe impl Sync for Params {}

impl Params {
    pub fn copy(source: *const ff::AVCodecParameters) -> Self {
        unsafe {
            let params = ff::avcodec_parameters_alloc();
            ff::avcodec_parameters_copy(params, source);
            Self(params)
        }
    }

    pub fn as_ptr(&self) -> *const ff::AVCodecParameters {
        self.0
    }
}

impl Drop for Params {
    fn drop(&mut self) {
        unsafe { ff::avcodec_parameters_free(&mut self.0) };
    }
}

pub fn dict_get(dict: *const ff::AVDictionary, key: &CStr) -> Option<String> {
    unsafe {
        let entry = ff::av_dict_get(dict, key.as_ptr(), null(), 0);
        if entry.is_null() || (*entry).value.is_null() {
            return None;
        }
        let value = CStr::from_ptr((*entry).value).to_string_lossy().trim().to_owned();
        (!value.is_empty()).then_some(value)
    }
}

/// A decoded frame.
pub struct Frame(pub *mut ff::AVFrame);

unsafe impl Send for Frame {}

impl Frame {
    pub fn new() -> Self {
        Self(unsafe { ff::av_frame_alloc() })
    }
}

impl Drop for Frame {
    fn drop(&mut self) {
        unsafe { ff::av_frame_free(&mut self.0) };
    }
}

/// A decoder context.
pub struct Decoder(pub *mut ff::AVCodecContext);

unsafe impl Send for Decoder {}

impl Decoder {
    /// Allocates a decoder for `params`; `setup` runs before it is opened.
    pub fn open(params: &Params, setup: impl FnOnce(*mut ff::AVCodecContext)) -> Result<Self> {
        unsafe {
            let codec = ff::avcodec_find_decoder((*params.as_ptr()).codec_id);
            if codec.is_null() {
                bail!("no decoder for {}", codec_name((*params.as_ptr()).codec_id));
            }
            let decoder = Self(ff::avcodec_alloc_context3(codec));
            check(ff::avcodec_parameters_to_context(decoder.0, params.as_ptr()), "parameters")?;
            setup(decoder.0);
            check(ff::avcodec_open2(decoder.0, codec, std::ptr::null_mut()), "codec")?;
            Ok(decoder)
        }
    }
}

impl Drop for Decoder {
    fn drop(&mut self) {
        unsafe { ff::avcodec_free_context(&mut self.0) };
    }
}

pub fn codec_name(id: ff::AVCodecID) -> String {
    unsafe {
        let name = ff::avcodec_get_name(id);
        if name.is_null() {
            return String::new();
        }
        CStr::from_ptr(name).to_string_lossy().into_owned()
    }
}
