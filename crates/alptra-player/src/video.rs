//! Video decode thread: presents each frame when the clock reaches it, drops late ones.
//! Decoding and drawing are platform-specific (`out`).

use std::ptr::null_mut;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use anyhow::Result;
use ffmpeg_sys_next as ff;

use crate::demux::VideoSource;
use crate::ffi::{seconds, Frame};
use crate::player::{Session, LEAD_LIMIT};
use crate::queue::Item;

#[cfg(windows)]
#[path = "video_d3d.rs"]
mod out;
#[cfg(not(windows))]
#[path = "video_cpu.rs"]
mod out;
use out::{open_decoder, show, Output};

/// Frames later than this are dropped.
const LATE: f64 = 0.05;
/// Show at least one frame this often, even when late.
const SHOW_EVERY: Duration = Duration::from_millis(500);
/// A PTS jump this large re-anchors the clock when audio is not driving it.
const JUMP: f64 = 2.0;
/// How long video waits for audio to set the clock.
const AUDIO_GRACE: Duration = Duration::from_secs(1);

pub(crate) fn run(session: &Session, source: &VideoSource) -> Result<()> {
    let inner = session.inner;
    let shared = &inner.shared;
    let mut output = Output::new()?;
    let decoder = open_decoder(&source.params, &output, session.hardware)?;
    let frame = Frame::new();
    let time_base = source.queue.time_base;
    let frame_time = source.frame_rate.map_or(0.04, |r| 1.0 / r);

    let mut serial = inner.serial.load(Ordering::SeqCst);
    let mut target: Option<f64> = None;
    let mut first = true;
    let mut ended = false;
    let mut last_shown = Instant::now();
    let mut unanchored: Option<Instant> = None;

    while !session.quit() {
        if !ended {
            let got = unsafe { ff::avcodec_receive_frame(decoder.0, frame.0) };
            if got == 0 {
                let pts = seconds(unsafe { (*frame.0).best_effort_timestamp }, time_base);
                let skip = inner.serial.load(Ordering::SeqCst) != serial
                    || matches!((target, pts), (Some(t), Some(p)) if p < t - frame_time / 2.0);
                if !skip {
                    target = None;
                    if let Some(due) = wait(session, pts, serial, first, last_shown, &mut unanchored) {
                        match unsafe { show(&mut output, frame.0) } {
                            Ok(info) => {
                                if info.is_some() {
                                    *shared.surface.lock().unwrap() = info;
                                }
                                shared.frames.fetch_add(1, Ordering::Relaxed);
                                let hardware = out::hardware(unsafe { (*frame.0).format });
                                shared.hardware.store(hardware, Ordering::Relaxed);
                                if let Some(early) = due {
                                    shared.drift_us.store((early * 1e6) as i64, Ordering::Relaxed);
                                }
                            }
                            Err(e) => inner.report(format!("video: {e:#}")),
                        }
                        if first {
                            // A short probe may not have seen the picture's size; the first frame has it.
                            let mut info = shared.info.lock().unwrap();
                            if let Some(video) = info.as_mut().and_then(|i| i.video.as_mut()).filter(|v| v.width == 0) {
                                unsafe { (video.width, video.height) = ((*frame.0).width as u32, (*frame.0).height as u32) };
                            }
                            drop(info);
                            inner.emit(crate::Event::FirstPicture);
                        }
                        first = false;
                        last_shown = Instant::now();
                        session.video_primed.store(true, Ordering::SeqCst);
                    } else if inner.serial.load(Ordering::SeqCst) == serial {
                        shared.dropped.fetch_add(1, Ordering::Relaxed);
                    }
                }
                unsafe { ff::av_frame_unref(frame.0) };
                continue;
            }
            if got == ff::AVERROR_EOF {
                ended = true;
                session.video_done.store(true, Ordering::SeqCst);
                session.evaluate();
            }
        }
        match source.queue.pop(Duration::from_millis(20)) {
            None => session.evaluate(),
            Some(Item::Packet(packet)) => {
                unsafe { ff::avcodec_send_packet(decoder.0, packet.as_ptr()) };
            }
            Some(Item::Flush { serial: next, target: wanted }) => {
                unsafe { ff::avcodec_flush_buffers(decoder.0) };
                serial = next;
                target = wanted;
                first = true;
                ended = false;
                unanchored = None;
                session.video_done.store(false, Ordering::SeqCst);
                session.video_primed.store(false, Ordering::SeqCst);
            }
            Some(Item::Eof) => {
                unsafe { ff::avcodec_send_packet(decoder.0, null_mut()) };
            }
        }
    }
    Ok(())
}

/// Waits until a frame is due. `Some(early)` shows it (offset to the clock, if known); `None` drops it.
fn wait(
    session: &Session,
    pts: Option<f64>,
    serial: u64,
    first: bool,
    last_shown: Instant,
    unanchored: &mut Option<Instant>,
) -> Option<Option<f64>> {
    let inner = session.inner;
    let clock = &inner.clock;
    let Some(pts) = pts else {
        return Some(None);
    };
    // Show the first frame after open or seek immediately.
    if first {
        if !session.audio_drives() && clock.get().is_none() {
            clock.set(pts, serial, false);
        }
        return Some(None);
    }
    loop {
        if session.quit() || inner.serial.load(Ordering::SeqCst) != serial {
            return None;
        }
        let Some(now) = clock.get() else {
            // Audio sets the clock; video sets it when there is no audio or audio is too slow to start.
            let since = *unanchored.get_or_insert_with(Instant::now);
            if !session.audio_drives() || (clock.running() && since.elapsed() > AUDIO_GRACE) {
                clock.set(pts, serial, false);
            } else {
                std::thread::sleep(Duration::from_millis(5));
            }
            continue;
        };
        let mut early = pts - now;
        if early.abs() > JUMP && !clock.mastered(Duration::from_secs(1)) {
            clock.set(pts, serial, false);
            early = 0.0;
        }
        if early > LEAD_LIMIT {
            return Some(Some(early));
        }
        if early > 0.001 {
            std::thread::sleep(Duration::from_secs_f64(early.min(0.01)));
            continue;
        }
        if early < -LATE && last_shown.elapsed() < SHOW_EVERY {
            return None;
        }
        return Some(Some(early));
    }
}

/// Display size, with the sample aspect ratio applied to the width.
pub(super) fn display_size(frame: *const ff::AVFrame) -> (u32, u32) {
    unsafe {
        let (w, h) = ((*frame).width as u32, (*frame).height as u32);
        let sar = (*frame).sample_aspect_ratio;
        if sar.num > 0 && sar.den > 0 && sar.num != sar.den {
            let width = (w as u64 * sar.num as u64 / sar.den as u64) as u32;
            return ((width + 1) & !1, h);
        }
        (w, h)
    }
}
