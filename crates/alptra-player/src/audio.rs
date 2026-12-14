//! Audio decode thread: decode, resample to the sink format, apply volume, write to the sink,
//! and drive the clock from the sink's playback position.

use std::ptr::null_mut;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use anyhow::{bail, Result};
use ffmpeg_sys_next as ff;

use crate::ffi::{check, seconds, Decoder, Frame};
use crate::player::{AudioOutput, Session, LEAD_LIMIT};
use crate::queue::Item;
use crate::sink::{AudioSink, NullSink, SinkFormat};
use crate::device::{ComScope, DeviceSink};

/// Clock offsets below this are not corrected.
const SYNC_SLACK: f64 = 0.02;
/// Retry interval for a missing device.
const RETRY_EVERY: Duration = Duration::from_secs(3);

fn open_sink(output: &AudioOutput) -> Result<Box<dyn AudioSink>> {
    Ok(match output {
        AudioOutput::Default => Box::new(DeviceSink::open(None)?),
        AudioOutput::Device(id) => Box::new(DeviceSink::open(Some(id))?),
        _ => Box::new(NullSink::new(48_000, 2)),
    })
}

/// FFmpeg resampler to interleaved float in the sink's format.
struct Resampler {
    swr: *mut ff::SwrContext,
    key: Option<(i32, i32, i32, u64, SinkFormat)>,
}

impl Resampler {
    fn new() -> Self {
        Self { swr: null_mut(), key: None }
    }

    fn reset(&mut self) {
        unsafe { ff::swr_free(&mut self.swr) };
        self.key = None;
    }

    /// Converts `frame` into `out`; returns the resampler delay (seconds) before this frame.
    unsafe fn convert(&mut self, frame: *const ff::AVFrame, format: SinkFormat, out: &mut Vec<f32>) -> Result<f64> {
        let layout = &(*frame).ch_layout;
        let mask = if layout.order == ff::AVChannelOrder::AV_CHANNEL_ORDER_NATIVE { layout.u.mask } else { 0 };
        let key = ((*frame).format, (*frame).sample_rate, layout.nb_channels, mask, format);
        if self.key != Some(key) {
            self.reset();
            let mut input: ff::AVChannelLayout = std::mem::zeroed();
            if layout.order == ff::AVChannelOrder::AV_CHANNEL_ORDER_UNSPEC {
                ff::av_channel_layout_default(&mut input, layout.nb_channels);
            } else {
                ff::av_channel_layout_copy(&mut input, layout);
            }
            let mut output: ff::AVChannelLayout = std::mem::zeroed();
            if format.mask.count_ones() == format.channels {
                ff::av_channel_layout_from_mask(&mut output, format.mask);
            } else {
                ff::av_channel_layout_default(&mut output, format.channels as i32);
            }
            let made = ff::swr_alloc_set_opts2(
                &mut self.swr,
                &output,
                ff::AVSampleFormat::AV_SAMPLE_FMT_FLT,
                format.rate as i32,
                &input,
                std::mem::transmute::<i32, ff::AVSampleFormat>((*frame).format),
                (*frame).sample_rate,
                0,
                null_mut(),
            );
            ff::av_channel_layout_uninit(&mut input);
            ff::av_channel_layout_uninit(&mut output);
            check(made, "resampler")?;
            check(ff::swr_init(self.swr), "resampler")?;
            self.key = Some(key);
        }
        let held = ff::swr_get_delay(self.swr, format.rate as i64) as f64 / format.rate as f64;
        let count = (*frame).nb_samples;
        let room = (count as i64 * format.rate as i64 / (*frame).sample_rate.max(1) as i64 + 256) as usize;
        out.resize(room * format.channels as usize, 0.0);
        let destination = [out.as_mut_ptr().cast::<u8>()];
        let converted = ff::swr_convert(
            self.swr,
            destination.as_ptr(),
            room as i32,
            (*frame).extended_data as *const *const u8,
            count,
        );
        check(converted, "resample")?;
        out.truncate(converted as usize * format.channels as usize);
        Ok(held)
    }
}

impl Drop for Resampler {
    fn drop(&mut self) {
        self.reset();
    }
}

struct Track {
    index: i32,
    decoder: Decoder,
    time_base: ff::AVRational,
}

struct Audio<'a, 's> {
    session: &'s Session<'a>,
    output: AudioOutput,
    sink: Box<dyn AudioSink>,
    /// Frames played by previously dropped sinks.
    played_before: u64,
    /// Set while a null sink replaces a failed device.
    fallback: Option<Instant>,
    track: Option<Track>,
    /// Selected stream, even if its decoder failed.
    current: i32,
    resampler: Resampler,
    serial: u64,
    target: Option<f64>,
    /// Align the next samples with the clock before writing.
    syncing: bool,
    /// Stream time at the end of written samples.
    end: Option<f64>,
    samples: Vec<f32>,
}

pub(crate) fn run(session: &Session) -> Result<()> {
    let output = session.audio_out.clone().expect("audio output");
    let _com = matches!(output, AudioOutput::Default | AudioOutput::Device(_)).then(ComScope::new);
    let mut audio = Audio {
        session,
        sink: Box::new(NullSink::new(48_000, 2)),
        output,
        played_before: 0,
        fallback: None,
        track: None,
        current: -1,
        resampler: Resampler::new(),
        serial: session.inner.serial.load(Ordering::SeqCst),
        target: None,
        syncing: true,
        end: None,
        samples: Vec::new(),
    };
    audio.reopen();
    let frame = Frame::new();
    let mut ended = false;
    while !session.quit() {
        if let Err(e) = audio.step(&frame, &mut ended) {
            session.inner.report(format!("audio output: {e:#}"));
            audio.reopen();
        }
    }
    audio.played();
    Ok(())
}

impl Audio<'_, '_> {
    fn reopen(&mut self) {
        self.played_before += self.sink.played();
        self.sink = match open_sink(&self.output) {
            Ok(sink) => {
                self.fallback = None;
                sink
            }
            Err(e) => {
                self.session.inner.report(format!("audio output: {e:#}"));
                self.fallback = Some(Instant::now());
                Box::new(NullSink::new(48_000, 2))
            }
        };
        self.session.inner.shared.audio_rate.store(self.sink.format().rate, Ordering::Relaxed);
        self.end = None;
        self.syncing = true;
    }

    fn played(&mut self) {
        let played = self.played_before + self.sink.played();
        self.session.inner.shared.audio_frames.store(played, Ordering::Relaxed);
    }

    fn step(&mut self, frame: &Frame, ended: &mut bool) -> Result<()> {
        let session = self.session;
        let inner = session.inner;
        if self.sink.stale() || self.fallback.is_some_and(|at| at.elapsed() > RETRY_EVERY) {
            self.reopen();
        }
        self.follow_clock()?;

        let wanted = inner.audio_wanted.load(Ordering::SeqCst);
        if self.current != wanted {
            self.switch(wanted)?;
            *ended = false;
        }
        let Some(track) = &self.track else {
            // No decoder: discard packets so the demuxer is not blocked.
            match session.audio_source(wanted) {
                Some(source) => drop(source.queue.pop(Duration::from_millis(20))),
                None => std::thread::sleep(Duration::from_millis(20)),
            }
            return Ok(());
        };
        let source = session.audio_source(track.index).expect("audio source");

        if !*ended {
            let got = unsafe { ff::avcodec_receive_frame(track.decoder.0, frame.0) };
            if got == 0 {
                let pts = seconds(unsafe { (*frame.0).best_effort_timestamp }, track.time_base);
                let result = self.frame(frame.0, pts);
                unsafe { ff::av_frame_unref(frame.0) };
                return result;
            }
            if got == ff::AVERROR_EOF {
                *ended = true;
            }
        }
        if *ended && !session.audio_done.load(Ordering::SeqCst) {
            // Done once all written samples have played.
            if self.end.is_none() || self.sink.queued()? == 0 {
                session.audio_done.store(true, Ordering::SeqCst);
                session.evaluate();
            }
        }

        match source.queue.pop(Duration::from_millis(20)) {
            None => session.evaluate(),
            Some(Item::Packet(packet)) => {
                // After a switch, skip packets already behind the clock.
                let late = self.syncing
                    && match (seconds(packet.pts(), track.time_base), inner.clock.get()) {
                        (Some(pts), Some(now)) => pts < now - inner.delay() - 0.5,
                        _ => false,
                    };
                if !late {
                    unsafe { ff::avcodec_send_packet(track.decoder.0, packet.as_ptr()) };
                }
            }
            Some(Item::Flush { serial, target }) => {
                unsafe { ff::avcodec_flush_buffers(track.decoder.0) };
                self.resampler.reset();
                self.sink.flush()?;
                self.serial = serial;
                self.target = target;
                self.end = None;
                self.syncing = true;
                *ended = false;
                session.audio_done.store(false, Ordering::SeqCst);
                session.audio_primed.store(false, Ordering::SeqCst);
            }
            Some(Item::Eof) => {
                unsafe { ff::avcodec_send_packet(track.decoder.0, null_mut()) };
            }
        }
        Ok(())
    }

    fn switch(&mut self, index: i32) -> Result<()> {
        self.current = index;
        self.track = None;
        self.session.audio_broken.store(false, Ordering::SeqCst);
        self.resampler.reset();
        self.sink.flush()?;
        self.end = None;
        self.syncing = true;
        let Some(source) = self.session.audio_source(index) else {
            return Ok(());
        };
        match Decoder::open(&source.params, |_| {}) {
            Ok(decoder) => self.track = Some(Track { index, decoder, time_base: source.queue.time_base }),
            Err(e) => {
                self.session.inner.report(format!("audio stream {index}: {e:#}"));
                // No audio will play; video drives the clock.
                self.session.audio_broken.store(true, Ordering::SeqCst);
            }
        }
        Ok(())
    }

    fn frame(&mut self, frame: *const ff::AVFrame, pts: Option<f64>) -> Result<()> {
        let format = self.sink.format();
        let mut samples = std::mem::take(&mut self.samples);
        let held = unsafe { self.resampler.convert(frame, format, &mut samples) }?;
        let result = self.place(&mut samples, pts.map(|p| p - held), format);
        self.samples = samples;
        result
    }

    /// Aligns samples with the seek target and the clock, then writes them.
    fn place(&mut self, samples: &mut Vec<f32>, pts: Option<f64>, format: SinkFormat) -> Result<()> {
        let inner = self.session.inner;
        let channels = format.channels as usize;
        let rate = format.rate as f64;
        let Some(mut start) = pts.or(self.end) else {
            return Ok(());
        };
        let skip = |samples: &mut Vec<f32>, seconds: f64| {
            let frames = ((seconds * rate) as usize).min(samples.len() / channels);
            samples.drain(..frames * channels);
            frames as f64 / rate
        };
        if let Some(target) = self.target {
            if start < target {
                start += skip(samples, target - start);
                if samples.is_empty() {
                    return Ok(());
                }
            }
            self.target = None;
        }
        if self.syncing {
            // With no clock yet, audio starts it; a positive delay is padded with leading silence.
            let gap = inner.clock.get().map_or(inner.delay().max(0.0), |now| start - (now - inner.delay()));
            if gap < -SYNC_SLACK {
                start += skip(samples, -gap);
                if samples.is_empty() {
                    return Ok(());
                }
            } else if gap > SYNC_SLACK && gap < LEAD_LIMIT {
                let silence = (gap * rate) as usize * channels;
                samples.splice(0..0, std::iter::repeat_n(0.0, silence));
                start -= silence as f64 / channels as f64 / rate;
            }
            self.syncing = false;
        }
        let volume = inner.volume();
        if volume != 1.0 {
            for sample in samples.iter_mut() {
                *sample = (*sample * volume).clamp(-1.0, 1.0);
            }
        }
        self.write(samples, start, format)
    }

    fn write(&mut self, samples: &[f32], start: f64, format: SinkFormat) -> Result<()> {
        let session = self.session;
        let inner = session.inner;
        let channels = format.channels as usize;
        let frames = samples.len() / channels;
        let mut done = 0;
        while done < frames {
            if session.quit()
                || inner.serial.load(Ordering::SeqCst) != self.serial
                || self.current != inner.audio_wanted.load(Ordering::SeqCst)
            {
                return Ok(());
            }
            if self.sink.stale() {
                bail!("the default device changed");
            }
            self.follow_clock()?;
            let space = self.sink.space()?;
            if space == 0 {
                self.sink.wait(Duration::from_millis(20));
                continue;
            }
            let count = space.min(frames - done);
            let chunk = &samples[done * channels..(done + count) * channels];
            self.sink.write(chunk)?;
            if let Some(tap) = inner.shared.tap.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
                tap.push(chunk, channels, format.rate);
            }
            done += count;
            self.end = Some(start + done as f64 / format.rate as f64);
            self.session.audio_primed.store(true, Ordering::SeqCst);
            self.set_clock()?;
        }
        Ok(())
    }

    /// Starts/stops the sink to match the clock and updates the clock from it.
    fn follow_clock(&mut self) -> Result<()> {
        if self.session.inner.clock.running() {
            self.sink.start()?;
        } else {
            self.sink.stop()?;
        }
        self.set_clock()?;
        self.played();
        Ok(())
    }

    fn set_clock(&mut self) -> Result<()> {
        let Some(end) = self.end else {
            return Ok(());
        };
        let inner = self.session.inner;
        let pending = self.sink.queued()? + self.sink.latency();
        let heard = end - pending as f64 / self.sink.format().rate as f64;
        inner.clock.set(heard + inner.delay(), self.serial, true);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resamples_surround_to_device_stereo() {
        let frame = Frame::new();
        let mut out = Vec::new();
        let mut resampler = Resampler::new();
        unsafe {
            (*frame.0).format = ff::AVSampleFormat::AV_SAMPLE_FMT_FLTP as i32;
            (*frame.0).sample_rate = 44_100;
            (*frame.0).nb_samples = 1024;
            ff::av_channel_layout_default(&mut (*frame.0).ch_layout, 6);
            check(ff::av_frame_get_buffer(frame.0, 0), "buffer").unwrap();
            for channel in 0..6 {
                let plane = (*frame.0).extended_data.add(channel).read().cast::<f32>();
                let plane = std::slice::from_raw_parts_mut(plane, 1024);
                plane.iter_mut().enumerate().for_each(|(i, s)| *s = (i as f32 * 0.05).sin() * 0.5);
            }
            let format = SinkFormat { rate: 48_000, channels: 2, mask: 0x3 };
            let mut total = 0;
            for _ in 0..4 {
                resampler.convert(frame.0, format, &mut out).unwrap();
                total += out.len() / 2;
            }
            // 4096 samples at 44.1 kHz ~ 4458 at 48 kHz, minus the filter delay.
            assert!((4300..=4458).contains(&total), "{total}");
            assert!(out.iter().all(|s| s.is_finite()) && out.iter().any(|s| s.abs() > 0.1));
        }
    }
}
