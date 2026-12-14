//! Opens the main input (plus a separate audio input if given) and reads each into per-stream packet queues.

use std::ffi::{CStr, CString};
use std::io::Read;
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use anyhow::{bail, Result};
use ffmpeg_sys_next as ff;

use crate::ffi::{check, codec_name, dict_get, error_text, seconds, Packet, Params};
use crate::player::{AudioTrack, Event, Inner, MediaInfo, Options, Session, State, VideoTrack};
use crate::queue::{Item, Queue};
use crate::subtitle::{SubtitleSource, SubtitleTrack};

/// Consecutive read errors before the input fails.
const MAX_ERRORS: u32 = 500;
/// Offset added to stream indices of the separate audio input.
pub(crate) const SOUND_INPUT_BASE: i32 = 1000;

pub(crate) struct VideoSource {
    pub index: i32,
    pub queue: Queue,
    pub params: Params,
    pub frame_rate: Option<f64>,
}

pub(crate) struct AudioSource {
    pub index: i32,
    pub queue: Queue,
    pub params: Params,
    /// 0 for the main input, 1 for the separate audio input.
    pub input: usize,
}

/// Input source: a URL opened by FFmpeg, or a reader behind custom I/O.
pub(crate) enum Source {
    Url(String),
    Reader(Box<dyn Read + Send>),
}

type Reader = Box<dyn Read + Send>;

struct Input {
    format: *mut ff::AVFormatContext,
    packet: *mut ff::AVPacket,
    /// Custom I/O context and its reader, for `Source::Reader`.
    io: *mut ff::AVIOContext,
    reader: *mut Reader,
}

// SAFETY: the FFmpeg contexts are only used behind a mutex.
unsafe impl Send for Input {}

impl Drop for Input {
    fn drop(&mut self) {
        unsafe {
            ff::av_packet_free(&mut self.packet);
            ff::avformat_close_input(&mut self.format);
            if !self.io.is_null() {
                ff::av_freep(&mut (*self.io).buffer as *mut *mut u8 as *mut std::ffi::c_void);
                ff::avio_context_free(&mut self.io);
            }
            if !self.reader.is_null() {
                drop(Box::from_raw(self.reader));
            }
        }
    }
}

const IO_BUFFER: usize = 64 << 10;

unsafe extern "C" fn read_packet(opaque: *mut std::ffi::c_void, buffer: *mut u8, size: i32) -> i32 {
    let reader = &mut *(opaque as *mut Reader);
    let out = std::slice::from_raw_parts_mut(buffer, size.max(0) as usize);
    loop {
        match reader.read(out) {
            Ok(0) => return ff::AVERROR_EOF,
            Ok(n) => return n as i32,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            // AVERROR(EIO)
            Err(_) => return -5,
        }
    }
}

unsafe extern "C" fn interrupt(opaque: *mut std::ffi::c_void) -> i32 {
    (*(opaque as *const AtomicBool)).load(Ordering::SeqCst) as i32
}

pub(crate) fn run(inner: &Inner, source: Source, options: &Options) {
    inner.set_state(State::Opening);
    let opened = unsafe { open_all(inner, source, options) };
    let (inputs, info, video, audio, subtitles) = match opened {
        Ok(opened) => opened,
        Err(e) => {
            if !inner.stopping() {
                inner.fail(format!("{e:#}"));
            }
            return;
        }
    };
    let main = inputs.first().expect("the main input");
    let wanted = options
        .audio_stream
        .filter(|i| audio.iter().any(|a| a.index == *i))
        .or(audio.iter().find(|a| a.input == 1).map(|a| a.index))
        .or_else(|| unsafe { best_audio(&main.lock().unwrap(), video.as_ref().map_or(-1, |v| v.index)) })
        .or(audio.first().map(|a| a.index));
    inner.audio_wanted.store(wanted.unwrap_or(-1), Ordering::SeqCst);
    *inner.shared.info.lock().unwrap() = Some(info.clone());
    inner.emit(Event::Opened(info.clone()));
    inner.emit(Event::AudioTrack(wanted));

    let session = Session::new(inner, info, video, audio, subtitles, options, inputs.len());
    inner.set_state(State::Buffering);
    std::thread::scope(|scope| {
        let session = &session;
        let inputs = &inputs;
        if let Some(video) = &session.video {
            let _ = std::thread::Builder::new().name("video decode".into()).spawn_scoped(scope, move || {
                if let Err(e) = crate::video::run(session, video) {
                    if !session.quit() {
                        session.inner.fail(format!("video: {e:#}"));
                    }
                }
                session.video_done.store(true, Ordering::SeqCst);
            });
        }
        let _ = std::thread::Builder::new()
            .name("subtitle decode".into())
            .spawn_scoped(scope, move || crate::subtitle::run(session));
        if session.audio_out.is_some() {
            let _ = std::thread::Builder::new().name("audio decode".into()).spawn_scoped(scope, move || {
                if let Err(e) = crate::audio::run(session) {
                    session.inner.report(format!("audio: {e:#}"));
                }
                session.audio_done.store(true, Ordering::SeqCst);
            });
        }
        if inputs.len() > 1 {
            let _ = std::thread::Builder::new().name("sound demux".into()).spawn_scoped(scope, move || {
                if let Err(e) = read(session, inputs, 1) {
                    if !session.quit() {
                        // Keep playing video; treat the audio input as ended.
                        session.inner.report(format!("sound input: {e:#}"));
                        ended(session, 1);
                    }
                }
            });
        }
        if let Err(e) = read(session, inputs, 0) {
            if !inner.stopping() {
                inner.fail(format!("{e:#}"));
            }
        }
        session.closed.store(true, Ordering::SeqCst);
    });
    // The session is over: close any recording.
    if let Some(recording) = inner.record.lock().unwrap().take() {
        recording.stop();
    }
}

type Opened = (Vec<Mutex<Input>>, MediaInfo, Option<VideoSource>, Vec<AudioSource>, Vec<SubtitleSource>);

/// Opens the main and audio inputs in parallel.
unsafe fn open_all(inner: &Inner, source: Source, options: &Options) -> Result<Opened> {
    let (main, sound) = std::thread::scope(|scope| {
        let sound = options.audio_input.as_ref().map(|url| {
            let source = Source::Url(url.clone());
            std::thread::Builder::new()
                .name("sound open".into())
                .spawn_scoped(scope, move || unsafe { open_input(inner, source, options) })
        });
        let main = open_input(inner, source, options);
        let sound = match sound {
            Some(Ok(handle)) => Some(handle.join().unwrap_or_else(|_| Err(anyhow::anyhow!("sound input panicked")))),
            Some(Err(e)) => Some(Err(e.into())),
            None => None,
        };
        (main, sound)
    });
    let main = main?;
    let (mut info, video, mut audio, subtitles) = streams(&main, 0, true)?;
    let mut inputs = vec![Mutex::new(main)];
    if let Some(sound) = sound {
        let sound = sound.map_err(|e| e.context("sound input"))?;
        let (sound_info, _, sound_audio, _) = streams(&sound, 1, false)?;
        if sound_audio.is_empty() {
            bail!("the sound input has no audio stream");
        }
        info.audio.extend(sound_info.audio);
        audio.extend(sound_audio);
        info.duration = info.duration.or(sound_info.duration);
        info.seekable &= sound_info.seekable;
        inputs.push(Mutex::new(sound));
    }
    if video.is_none() && audio.is_empty() {
        bail!("no video or audio stream");
    }
    Ok((inputs, info, video, audio, subtitles))
}

unsafe fn open_input(inner: &Inner, source: Source, options: &Options) -> Result<Input> {
    let mut input = Input {
        format: ff::avformat_alloc_context(),
        packet: ff::av_packet_alloc(),
        io: null_mut(),
        reader: null_mut(),
    };
    (*input.format).interrupt_callback =
        ff::AVIOInterruptCB { callback: Some(interrupt), opaque: &inner.stop as *const AtomicBool as *mut _ };
    let url = match source {
        Source::Url(url) => CString::new(url)?,
        Source::Reader(reader) => {
            input.reader = Box::into_raw(Box::new(reader));
            let buffer = ff::av_malloc(IO_BUFFER) as *mut u8;
            if buffer.is_null() {
                bail!("no memory for the input");
            }
            input.io = ff::avio_alloc_context(
                buffer,
                IO_BUFFER as i32,
                0,
                input.reader as *mut std::ffi::c_void,
                Some(read_packet),
                None,
                None,
            );
            if input.io.is_null() {
                ff::av_free(buffer as *mut std::ffi::c_void);
                bail!("no memory for the input");
            }
            (*input.format).pb = input.io;
            (*input.format).flags |= ff::AVFMT_FLAG_CUSTOM_IO;
            CString::default()
        }
    };
    let mut dict: *mut ff::AVDictionary = null_mut();
    ff::av_dict_set(&mut dict, c"fifo_size".as_ptr(), c"1000000".as_ptr(), 0);
    ff::av_dict_set(&mut dict, c"overrun_nonfatal".as_ptr(), c"1".as_ptr(), 0);
    for (key, value) in &options.format_options {
        let (key, value) = (CString::new(key.as_str())?, CString::new(value.as_str())?);
        ff::av_dict_set(&mut dict, key.as_ptr(), value.as_ptr(), 0);
    }
    let forced = match &options.force_format {
        Some(name) => {
            let found = ff::av_find_input_format(CString::new(name.as_str())?.as_ptr());
            if found.is_null() {
                bail!("unknown format {name}");
            }
            found
        }
        None => null(),
    };
    let opened = ff::avformat_open_input(&mut input.format, url.as_ptr(), forced, &mut dict);
    ff::av_dict_free(&mut dict);
    check(opened, "open")?;
    let clock = std::time::Instant::now();
    check(ff::avformat_find_stream_info(input.format, null_mut()), "stream info")?;
    log::info!("player: stream info in {} ms", clock.elapsed().as_millis());
    Ok(input)
}

/// Streams of one input; audio-input indices are offset by `SOUND_INPUT_BASE`.
type Streams = (MediaInfo, Option<VideoSource>, Vec<AudioSource>, Vec<SubtitleSource>);

unsafe fn streams(input: &Input, which: usize, with_video: bool) -> Result<Streams> {
    let format = input.format;
    let video_index = if with_video {
        ff::av_find_best_stream(format, ff::AVMediaType::AVMEDIA_TYPE_VIDEO, -1, -1, null_mut(), 0)
    } else {
        -1
    };
    let base = if which == 0 { 0 } else { SOUND_INPUT_BASE };
    let mut info = MediaInfo {
        format: CStr::from_ptr((*(*format).iformat).name).to_string_lossy().into_owned(),
        duration: seconds((*format).duration, ff::AVRational { num: 1, den: ff::AV_TIME_BASE }).filter(|d| *d > 0.0),
        start: seconds((*format).start_time, ff::AVRational { num: 1, den: ff::AV_TIME_BASE }),
        ..Default::default()
    };
    let pb = (*format).pb;
    info.seekable = !pb.is_null() && (*pb).seekable & ff::AVIO_SEEKABLE_NORMAL != 0 && info.duration.is_some();

    let mut video = None;
    let mut audio = Vec::new();
    let mut subtitles = Vec::new();
    for i in 0..(*format).nb_streams {
        let stream = *(*format).streams.add(i as usize);
        let par = (*stream).codecpar;
        let index = (*stream).index;
        let start = seconds((*stream).start_time, (*stream).time_base);
        match (*par).codec_type {
            ff::AVMediaType::AVMEDIA_TYPE_VIDEO if index == video_index => {
                let rate = (*stream).avg_frame_rate;
                let frame_rate = (rate.num > 0 && rate.den > 0).then(|| rate.num as f64 / rate.den as f64);
                info.video = Some(VideoTrack {
                    index,
                    codec: codec_name((*par).codec_id),
                    width: (*par).width as u32,
                    height: (*par).height as u32,
                    frame_rate,
                    start,
                    pixel_aspect: pixel_aspect(format, stream),
                });
                let queue = Queue::new((*stream).time_base);
                video = Some(VideoSource { index, queue, params: Params::copy(par), frame_rate });
            }
            ff::AVMediaType::AVMEDIA_TYPE_AUDIO if (*par).sample_rate > 0 => {
                let index = base + index;
                info.audio.push(AudioTrack {
                    index,
                    language: dict_get((*stream).metadata, c"language"),
                    title: dict_get((*stream).metadata, c"title"),
                    codec: codec_name((*par).codec_id),
                    channels: (*par).ch_layout.nb_channels as u32,
                    sample_rate: (*par).sample_rate as u32,
                    default: (*stream).disposition & ff::AV_DISPOSITION_DEFAULT != 0,
                    start,
                });
                let queue = Queue::new((*stream).time_base);
                audio.push(AudioSource { index, queue, params: Params::copy(par), input: which });
            }
            // Teletext is handled separately as pages, not as a subtitle track.
            ff::AVMediaType::AVMEDIA_TYPE_SUBTITLE
                if which == 0 && (*par).codec_id != ff::AVCodecID::AV_CODEC_ID_DVB_TELETEXT =>
            {
                info.subtitles.push(SubtitleTrack {
                    index,
                    language: dict_get((*stream).metadata, c"language"),
                    title: dict_get((*stream).metadata, c"title"),
                    codec: codec_name((*par).codec_id),
                });
                subtitles.push(SubtitleSource { index, params: Params::copy(par), time_base: (*stream).time_base });
            }
            _ => (*stream).discard = ff::AVDiscard::AVDISCARD_ALL,
        }
    }
    Ok((info, video, audio, subtitles))
}

unsafe fn best_audio(input: &Input, related: i32) -> Option<i32> {
    let index = ff::av_find_best_stream(input.format, ff::AVMediaType::AVMEDIA_TYPE_AUDIO, -1, related, null_mut(), 0);
    (index >= 0).then_some(index)
}

/// Queues fed by input `which`.
fn queues_of<'s>(session: &'s Session, which: usize) -> impl Iterator<Item = &'s Queue> {
    let video = session.video.iter().filter(move |_| which == 0).map(|v| &v.queue);
    video.chain(session.audio.iter().filter(move |a| a.input == which).map(|a| &a.queue))
}

/// Marks input `which` as ended; the session ends once all inputs have.
fn ended(session: &Session, which: usize) {
    session.input_eof[which].store(true, Ordering::SeqCst);
    for queue in queues_of(session, which) {
        queue.push(Item::Eof);
    }
    let all = session.input_eof.iter().take(session.inputs).all(|e| e.load(Ordering::SeqCst));
    session.eof.store(all, Ordering::SeqCst);
    session.evaluate();
}

/// Reads input `which` into its queues. The main reader also performs seeks for all inputs.
fn read(session: &Session, inputs: &[Mutex<Input>], which: usize) -> Result<()> {
    let inner = session.inner;
    let mut errors = 0;
    while !session.quit() {
        if which == 0 {
            let seek = inner.seek.lock().unwrap().take();
            if let Some(target) = seek {
                unsafe { seek_to(session, inputs, target) };
            }
        }
        // Held from read to enqueue so no pre-seek packet lands after a seek.
        let input = inputs[which].lock().unwrap();
        if session.input_eof[which].load(Ordering::SeqCst) || session.full_of(which) {
            drop(input);
            session.evaluate();
            std::thread::sleep(Duration::from_millis(10));
            continue;
        }
        let read = unsafe { ff::av_read_frame(input.format, input.packet) };
        if read == ff::AVERROR_EOF || (read < 0 && unsafe { eof_reached(&input) }) {
            ended(session, which);
            continue;
        }
        if read == ff::AVERROR(ff::EAGAIN) {
            drop(input);
            std::thread::sleep(Duration::from_millis(5));
            continue;
        }
        if read < 0 {
            errors += 1;
            if errors > MAX_ERRORS {
                bail!("read: {}", error_text(read));
            }
            continue;
        }
        errors = 0;
        let index = unsafe { (*input.packet).stream_index };
        let (bytes, at) = unsafe {
            let stream = *(*input.format).streams.add(index as usize);
            ((*input.packet).size.max(0) as u64, seconds((*input.packet).dts, (*stream).time_base))
        };
        if which == 0 {
            let recording = inner.record.lock().unwrap().clone();
            if let Some(recording) = recording {
                unsafe { recording.packet(input.format, input.packet) };
            }
        }
        let packet = Packet::take(input.packet);
        if let Some(video) = session.video.as_ref().filter(|v| which == 0 && v.index == index) {
            video.queue.push(Item::Packet(packet));
            if let Some(kbps) = measure(session, index, at, bytes) {
                inner.shared.video_kbps.store(kbps, Ordering::Relaxed);
            }
        } else if let Some(audio) = session.audio_source(index + if which == 0 { 0 } else { SOUND_INPUT_BASE }) {
            audio.queue.push(Item::Packet(packet));
            let kbps = measure(session, audio.index, at, bytes);
            if let Some(kbps) = kbps.filter(|_| inner.audio_wanted.load(Ordering::Relaxed) == audio.index) {
                inner.shared.audio_kbps.store(kbps, Ordering::Relaxed);
            }
            // Inactive audio streams keep only enough to switch to them.
            if session.active_audio().is_none_or(|a| a.index != audio.index) {
                audio.queue.trim(session.max_buffer + 2.0);
            }
        } else if which == 0 && index == inner.subtitle_wanted.load(Ordering::Relaxed) {
            session.subtitle_queue.push(Item::Packet(packet));
        }
        drop(input);
        *session.last_read.lock().unwrap() = Instant::now();
        session.evaluate();
    }
    Ok(())
}

/// Counts a packet; returns the stream bitrate once at least one second is covered.
fn measure(session: &Session, index: i32, at: Option<f64>, bytes: u64) -> Option<u32> {
    let mut meters = session.meters.lock().unwrap();
    let meter = match meters.iter().position(|(i, _)| *i == index) {
        Some(at) => &mut meters[at].1,
        None => {
            meters.push((index, Meter::default()));
            &mut meters.last_mut().unwrap().1
        }
    };
    meter.add(at, bytes)
}

/// Bitrate over a window of stream time, so bursty read-ahead does not skew it.
#[derive(Default)]
pub(crate) struct Meter {
    total: u64,
    marks: std::collections::VecDeque<(f64, u64)>,
}

impl Meter {
    const SPAN: f64 = 4.0;

    /// Adds `bytes` at stream time `at`; returns kbit/s once at least one second is covered.
    pub fn add(&mut self, at: Option<f64>, bytes: u64) -> Option<u32> {
        self.total += bytes;
        let at = at?;
        // A seek or timestamp reset starts a new window.
        if self.marks.back().is_some_and(|&(last, _)| at < last - 1.0 || at > last + 10.0) {
            self.marks.clear();
        }
        self.marks.push_back((at, self.total));
        while self.marks.len() > 2 && at - self.marks[1].0 >= Self::SPAN {
            self.marks.pop_front();
        }
        let &(first, counted) = self.marks.front()?;
        let span = at - first;
        (span >= 1.0).then(|| ((self.total - counted) as f64 * 8.0 / span / 1000.0).round() as u32)
    }
}

#[cfg(test)]
mod meter_tests {
    use super::Meter;

    #[test]
    fn rate_follows_the_stream_time_and_starts_again_after_a_jump() {
        let mut meter = Meter::default();
        // 25 packets/s of 5000 bytes = 1000 kbit/s.
        let mut rate = None;
        for i in 0..100 {
            rate = meter.add(Some(i as f64 / 25.0), 5000);
        }
        assert_eq!(rate, Some(1000));
        assert_eq!(meter.add(Some(500.0), 5000), None);
    }
}

unsafe fn eof_reached(input: &Input) -> bool {
    let pb = (*input.format).pb;
    !pb.is_null() && (*pb).eof_reached != 0
}

unsafe fn seek_to(session: &Session, inputs: &[Mutex<Input>], seconds: f64) {
    let inner = session.inner;
    let target = session.info.start.unwrap_or(0.0) + seconds;
    let ts = (target * ff::AV_TIME_BASE as f64) as i64;
    // Lock all inputs so every reader waits until the seek and queue flush are done.
    let held: Vec<_> = inputs.iter().map(|i| i.lock().unwrap()).collect();
    for (which, input) in held.iter().enumerate() {
        let sought = ff::avformat_seek_file(input.format, -1, i64::MIN, ts, ts, 0);
        if sought < 0 {
            inner.report(format!("seek{}: {}", if which == 0 { "" } else { " (sound)" }, error_text(sought)));
            if which == 0 {
                return;
            }
        }
    }
    let serial = inner.serial.fetch_add(1, Ordering::SeqCst) + 1;
    inner.clock.reset(serial);
    let queues = session.video.iter().map(|v| &v.queue).chain(session.audio.iter().map(|a| &a.queue));
    for queue in queues.chain([&session.subtitle_queue]) {
        queue.reset(Item::Flush { serial, target: Some(target) });
    }
    for eof in &session.input_eof {
        eof.store(false, Ordering::SeqCst);
    }
    session.eof.store(false, Ordering::SeqCst);
    session.video_done.store(false, Ordering::SeqCst);
    session.audio_done.store(false, Ordering::SeqCst);
    session.video_primed.store(false, Ordering::SeqCst);
    session.audio_primed.store(false, Ordering::SeqCst);
    inner.buffering.store(true, Ordering::SeqCst);
    if inner.state() == State::Ended {
        inner.set_state(State::Buffering);
    }
    inner.apply_running();
    drop(held);
}

/// Pixel aspect ratio (width / height), if known.
unsafe fn pixel_aspect(format: *mut ff::AVFormatContext, stream: *mut ff::AVStream) -> Option<f64> {
    let ratio = ff::av_guess_sample_aspect_ratio(format, stream, null_mut());
    (ratio.num > 0 && ratio.den > 0).then(|| ratio.num as f64 / ratio.den as f64)
}
