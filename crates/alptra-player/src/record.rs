//! Recording by remuxing the demuxed packets into a suitable container (TS or MKV).
//! Starts at a key frame; ends when stopped or when the player opens another source.

use std::ffi::CString;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use anyhow::{bail, Result};
use ffmpeg_sys_next as ff;

use crate::ffi::{check, error_text};

/// Codecs written to MPEG-TS; anything else goes to Matroska.
const TS_CODECS: [ff::AVCodecID; 8] = [
    ff::AVCodecID::AV_CODEC_ID_H264,
    ff::AVCodecID::AV_CODEC_ID_HEVC,
    ff::AVCodecID::AV_CODEC_ID_MPEG2VIDEO,
    ff::AVCodecID::AV_CODEC_ID_AAC,
    ff::AVCodecID::AV_CODEC_ID_MP3,
    ff::AVCodecID::AV_CODEC_ID_MP2,
    ff::AVCodecID::AV_CODEC_ID_AC3,
    ff::AVCodecID::AV_CODEC_ID_EAC3,
];
/// Consecutive write errors that end the recording.
const MOST_ERRORS: u32 = 50;

struct Remux {
    output: *mut ff::AVFormatContext,
    /// Output stream index per input stream; `None` if skipped.
    map: Vec<Option<i32>>,
    last_dts: Vec<i64>,
    errors: u32,
}

// SAFETY: only accessed behind the recording's mutex.
unsafe impl Send for Remux {}

enum State {
    /// Requested, with the path minus extension; starts at the next key frame.
    Wanted(PathBuf),
    Writing(Remux),
    Done,
}

struct Shared {
    state: Mutex<State>,
    path: Mutex<Option<PathBuf>>,
    failed: Mutex<Option<String>>,
}

/// Handle to an active recording; clones share the same recording.
#[derive(Clone)]
pub struct Recording(Arc<Shared>);

impl Recording {
    pub(crate) fn wanted(base: &Path) -> Self {
        Self(Arc::new(Shared {
            state: Mutex::new(State::Wanted(base.to_owned())),
            path: Mutex::new(None),
            failed: Mutex::new(None),
        }))
    }

    /// Output file once opened; the extension matches the container.
    pub fn path(&self) -> Option<PathBuf> {
        self.0.path.lock().unwrap().clone()
    }

    /// True while waiting for the first key frame or writing.
    pub fn is_recording(&self) -> bool {
        !matches!(*self.0.state.lock().unwrap(), State::Done)
    }

    /// Error message if writing failed.
    pub fn failed(&self) -> Option<String> {
        self.0.failed.lock().unwrap().clone()
    }

    /// Closes the file and returns its path, if one was written.
    pub fn stop(&self) -> Option<PathBuf> {
        let state = std::mem::replace(&mut *self.0.state.lock().unwrap(), State::Done);
        if let State::Writing(remux) = state {
            unsafe { remux.finish() };
        }
        self.path()
    }

    /// Feeds a packet read from `input`.
    pub(crate) unsafe fn packet(&self, input: *mut ff::AVFormatContext, packet: *mut ff::AVPacket) {
        let mut state = self.0.state.lock().unwrap();
        match &mut *state {
            State::Done => {}
            State::Wanted(base) => {
                if !starts_here(input, packet) {
                    return;
                }
                match Remux::new(input, base) {
                    Ok((remux, path)) => {
                        *self.0.path.lock().unwrap() = Some(path);
                        let mut remux = remux;
                        let _ = remux.write(input, packet);
                        *state = State::Writing(remux);
                    }
                    Err(e) => {
                        *self.0.failed.lock().unwrap() = Some(format!("{e:#}"));
                        *state = State::Done;
                    }
                }
            }
            State::Writing(remux) => {
                if remux.write(input, packet).is_err() && remux.errors > MOST_ERRORS {
                    *self.0.failed.lock().unwrap() = Some("the file could not be written".into());
                    if let State::Writing(remux) = std::mem::replace(&mut *state, State::Done) {
                        remux.finish();
                    }
                }
            }
        }
    }
}

fn kind(input: *mut ff::AVFormatContext, index: usize) -> ff::AVMediaType {
    unsafe { (*(*(*(*input).streams.add(index))).codecpar).codec_type }
}

/// Recording starts at a video key frame, or immediately for audio-only input.
unsafe fn starts_here(input: *mut ff::AVFormatContext, packet: *mut ff::AVPacket) -> bool {
    let count = (*input).nb_streams as usize;
    let has_video = (0..count).any(|i| kind(input, i) == ff::AVMediaType::AVMEDIA_TYPE_VIDEO);
    if !has_video {
        return true;
    }
    let index = (*packet).stream_index as usize;
    index < count
        && kind(input, index) == ff::AVMediaType::AVMEDIA_TYPE_VIDEO
        && (*packet).flags & ff::AV_PKT_FLAG_KEY as i32 != 0
}

impl Remux {
    unsafe fn new(input: *mut ff::AVFormatContext, base: &Path) -> Result<(Self, PathBuf)> {
        let count = (*input).nb_streams as usize;
        let kept: Vec<usize> = (0..count)
            .filter(|&i| matches!(kind(input, i), ff::AVMediaType::AVMEDIA_TYPE_VIDEO | ff::AVMediaType::AVMEDIA_TYPE_AUDIO))
            .collect();
        if kept.is_empty() {
            bail!("nothing to record");
        }
        let fits_ts = kept.iter().all(|&i| {
            let id = (*(*(*(*input).streams.add(i))).codecpar).codec_id;
            TS_CODECS.contains(&id)
        });
        let (muxer, extension) = if fits_ts { ("mpegts", "ts") } else { ("matroska", "mkv") };
        let path = base.with_extension(extension);
        if let Some(folder) = path.parent() {
            std::fs::create_dir_all(folder)?;
        }
        let name = CString::new(path.to_string_lossy().as_bytes())?;
        let muxer_name = CString::new(muxer)?;
        let mut output: *mut ff::AVFormatContext = std::ptr::null_mut();
        check(
            ff::avformat_alloc_output_context2(&mut output, std::ptr::null(), muxer_name.as_ptr(), name.as_ptr()),
            "record: output",
        )?;
        let mut remux = Remux { output, map: vec![None; count], last_dts: Vec::new(), errors: 0 };
        for &i in &kept {
            let from = *(*input).streams.add(i);
            let to = ff::avformat_new_stream(output, std::ptr::null());
            if to.is_null() {
                bail!("record: no stream");
            }
            check(ff::avcodec_parameters_copy((*to).codecpar, (*from).codecpar), "record: stream")?;
            (*(*to).codecpar).codec_tag = 0;
            (*to).time_base = (*from).time_base;
            remux.map[i] = Some((*to).index);
            remux.last_dts.push(i64::MIN);
        }
        check(ff::avio_open(&mut (*output).pb, name.as_ptr(), ff::AVIO_FLAG_WRITE as i32), "record: open")?;
        check(ff::avformat_write_header(output, std::ptr::null_mut()), "record: header")?;
        Ok((remux, path))
    }

    unsafe fn write(&mut self, input: *mut ff::AVFormatContext, packet: *mut ff::AVPacket) -> Result<()> {
        let index = (*packet).stream_index as usize;
        let Some(Some(out)) = self.map.get(index).copied() else { return Ok(()) };
        // Muxers reject non-monotonic DTS; skip such packets.
        let dts = (*packet).dts;
        if dts != ff::AV_NOPTS_VALUE {
            let from = *(*input).streams.add(index);
            let to = *(*self.output).streams.add(out as usize);
            let at = ff::av_rescale_q(dts, (*from).time_base, (*to).time_base);
            if at <= self.last_dts[out as usize] {
                return Ok(());
            }
            self.last_dts[out as usize] = at;
        }
        let mut copy = ff::av_packet_clone(packet);
        if copy.is_null() {
            bail!("record: no packet");
        }
        let from = *(*input).streams.add(index);
        let to = *(*self.output).streams.add(out as usize);
        (*copy).stream_index = out;
        (*copy).pos = -1;
        ff::av_packet_rescale_ts(copy, (*from).time_base, (*to).time_base);
        let written = ff::av_interleaved_write_frame(self.output, copy);
        ff::av_packet_free(&mut copy);
        if written < 0 {
            self.errors += 1;
            bail!("record: write: {}", error_text(written));
        }
        self.errors = 0;
        Ok(())
    }

    unsafe fn finish(mut self) {
        ff::av_write_trailer(self.output);
        ff::avio_closep(&mut (*self.output).pb);
        ff::avformat_free_context(self.output);
        self.output = std::ptr::null_mut();
    }
}
