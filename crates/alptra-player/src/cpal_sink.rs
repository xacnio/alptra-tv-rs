//! cpal audio output (PipeWire/PulseAudio/ALSA, Core Audio). The decoder fills a queue that the device callback
//! drains, padding with silence on underrun. The stream lives on its own thread.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use anyhow::{anyhow, Context, Result};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};

use crate::sink::{AudioSink, SinkFormat};

/// Queue capacity in seconds.
const BUFFER_SECONDS: f64 = 0.2;
/// Poll interval for default device changes.
const FOLLOW_EVERY: Duration = Duration::from_secs(1);

/// No-op counterpart of the Windows COM scope.
pub struct ComScope;

impl ComScope {
    pub fn new() -> Self {
        Self
    }
}

/// An output device.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AudioDevice {
    pub id: String,
    pub name: String,
    pub default: bool,
}

/// The output devices.
pub fn audio_devices() -> Result<Vec<AudioDevice>> {
    let host = cpal::default_host();
    let default = host.default_output_device().and_then(|d| d.name().ok());
    let mut devices = Vec::new();
    for device in host.output_devices()? {
        let Ok(name) = device.name() else { continue };
        devices.push(AudioDevice { default: default.as_deref() == Some(name.as_str()), id: name.clone(), name });
    }
    Ok(devices)
}

/// Opens an output and queues silence without starting it. Returns the format and device id.
pub fn check_output(device: Option<&str>) -> Result<(SinkFormat, String)> {
    let mut sink = CpalSink::open(device)?;
    let space = sink.space()?;
    sink.write(&vec![0.0; space * sink.format.channels as usize])?;
    let queued = sink.queued()?;
    anyhow::ensure!(queued == space, "{queued} frames queued of {space} written");
    sink.flush()?;
    Ok((sink.format, sink.device_id.clone()))
}

/// Platform device sink.
pub type DeviceSink = CpalSink;

struct Shared {
    queue: Mutex<VecDeque<f32>>,
    drained: Condvar,
    played: AtomicU64,
    running: AtomicBool,
    failed: AtomicBool,
}

enum Command {
    Play,
    Pause,
}

pub struct CpalSink {
    shared: Arc<Shared>,
    commands: mpsc::Sender<Command>,
    format: SinkFormat,
    capacity: usize,
    follow: bool,
    device_id: String,
    checked: Instant,
}

fn speaker_mask(channels: u32) -> u64 {
    match channels {
        1 => 0x4,
        2 => 0x3,
        6 => 0x60f,
        8 => 0x63f,
        _ => 0,
    }
}

fn find_device(device: Option<&str>) -> Result<cpal::Device> {
    let host = cpal::default_host();
    match device {
        Some(id) => host
            .output_devices()?
            .find(|d| d.name().is_ok_and(|name| name == id))
            .with_context(|| format!("audio device {id}")),
        None => host.default_output_device().context("default audio device"),
    }
}

/// Moves queued samples into `out` via `convert`, padding the rest with silence.
fn drain<T: Copy>(shared: &Shared, channels: usize, out: &mut [T], silence: T, convert: impl Fn(f32) -> T) {
    let mut taken = 0;
    if shared.running.load(Ordering::Acquire) {
        let mut queue = shared.queue.lock().unwrap_or_else(|e| e.into_inner());
        taken = queue.len().min(out.len()) / channels * channels;
        for (slot, sample) in out.iter_mut().zip(queue.drain(..taken)) {
            *slot = convert(sample);
        }
    }
    out[taken..].fill(silence);
    shared.played.fetch_add((taken / channels) as u64, Ordering::Release);
    shared.drained.notify_all();
}

impl CpalSink {
    pub fn open(device: Option<&str>) -> Result<Self> {
        let endpoint = find_device(device)?;
        let device_id = endpoint.name().unwrap_or_default();
        let supported = endpoint.default_output_config().context("output format")?;
        let channels = supported.channels() as u32;
        let rate = supported.sample_rate().0;
        let shared = Arc::new(Shared {
            queue: Mutex::new(VecDeque::new()),
            drained: Condvar::new(),
            played: AtomicU64::new(0),
            running: AtomicBool::new(false),
            failed: AtomicBool::new(false),
        });
        let (commands, received) = mpsc::channel();
        let (ready_tx, ready) = mpsc::channel();
        let format = supported.sample_format();
        let config = cpal::StreamConfig {
            channels: channels as u16,
            sample_rate: cpal::SampleRate(rate),
            buffer_size: cpal::BufferSize::Default,
        };
        let stream_shared = shared.clone();
        std::thread::Builder::new().name("audio-out".into()).spawn(move || {
            let built = build_stream(&endpoint, &config, format, stream_shared);
            let stream = match built {
                Ok(stream) => {
                    let _ = ready_tx.send(Ok(()));
                    stream
                }
                Err(e) => {
                    let _ = ready_tx.send(Err(e));
                    return;
                }
            };
            // Keep the stream alive until the sink is dropped and the channel closes.
            for command in received {
                let _ = match command {
                    Command::Play => stream.play().map_err(|e| e.to_string()),
                    Command::Pause => stream.pause().map_err(|e| e.to_string()),
                };
            }
        })?;
        ready.recv().map_err(|_| anyhow!("audio thread ended"))??;
        Ok(Self {
            shared,
            commands,
            format: SinkFormat { rate, channels, mask: speaker_mask(channels) },
            capacity: (rate as f64 * BUFFER_SECONDS) as usize,
            follow: device.is_none(),
            device_id,
            checked: Instant::now(),
        })
    }

    fn queue(&self) -> std::sync::MutexGuard<'_, VecDeque<f32>> {
        self.shared.queue.lock().unwrap_or_else(|e| e.into_inner())
    }
}

fn build_stream(
    device: &cpal::Device,
    config: &cpal::StreamConfig,
    format: cpal::SampleFormat,
    shared: Arc<Shared>,
) -> Result<cpal::Stream> {
    let channels = config.channels as usize;
    let failed = shared.clone();
    let error = move |e| {
        log::warn!("audio stream: {e}");
        failed.failed.store(true, Ordering::Release);
    };
    let stream = match format {
        cpal::SampleFormat::I16 => device.build_output_stream(
            config,
            move |out: &mut [i16], _| drain(&shared, channels, out, 0, |s| (s.clamp(-1.0, 1.0) * i16::MAX as f32) as i16),
            error,
            None,
        ),
        _ => device.build_output_stream(config, move |out: &mut [f32], _| drain(&shared, channels, out, 0.0, |s| s), error, None),
    };
    let stream = stream.context("audio stream")?;
    stream.play().context("audio stream start")?;
    Ok(stream)
}

impl AudioSink for CpalSink {
    fn format(&self) -> SinkFormat {
        self.format
    }

    fn space(&mut self) -> Result<usize> {
        if self.shared.failed.load(Ordering::Acquire) {
            anyhow::bail!("the audio device stopped");
        }
        Ok(self.capacity.saturating_sub(self.queued()?))
    }

    fn write(&mut self, samples: &[f32]) -> Result<()> {
        self.queue().extend(samples);
        Ok(())
    }

    fn queued(&mut self) -> Result<usize> {
        Ok(self.queue().len() / self.format.channels as usize)
    }

    fn wait(&mut self, timeout: Duration) {
        let queue = self.queue();
        if queue.len() / (self.format.channels as usize) < self.capacity {
            return;
        }
        let _ = self.shared.drained.wait_timeout(queue, timeout);
    }

    fn start(&mut self) -> Result<()> {
        self.shared.running.store(true, Ordering::Release);
        let _ = self.commands.send(Command::Play);
        Ok(())
    }

    fn stop(&mut self) -> Result<()> {
        self.shared.running.store(false, Ordering::Release);
        let _ = self.commands.send(Command::Pause);
        Ok(())
    }

    fn flush(&mut self) -> Result<()> {
        self.queue().clear();
        Ok(())
    }

    fn played(&mut self) -> u64 {
        self.shared.played.load(Ordering::Acquire)
    }

    fn stale(&mut self) -> bool {
        if self.shared.failed.load(Ordering::Acquire) {
            return true;
        }
        if !self.follow || self.checked.elapsed() < FOLLOW_EVERY {
            return false;
        }
        self.checked = Instant::now();
        let current = cpal::default_host().default_output_device().and_then(|d| d.name().ok());
        current.is_some_and(|name| name != self.device_id)
    }
}
