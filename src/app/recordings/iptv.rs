//! Records a transport-stream internet channel by copying the stream from a dedicated reader, not the player's
//! copy: the player reopens at the live edge or after a stall, which would end the file. Null packets the reader
//! sends while waiting are skipped.

use std::fs::{self, OpenOptions};
use std::io::{BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{mpsc, Arc};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use alptra_engine::daemon::recorder::StreamRecording;
use alptra_engine::iptv::live_ts::{LiveKeyframe, LiveTransportStream, PACKET_SIZE};
use anyhow::{Context as _, Result};

/// Records an internet channel opened by URL (HLS etc.): the player writes what it reads into a suitable
/// container. Ends when the player opens something else.
pub struct PlayerRecorder {
    recording: alptra_player::Recording,
    path: std::sync::OnceLock<PathBuf>,
    started: Instant,
    stopped_after: Option<Duration>,
}

impl PlayerRecorder {
    /// Starts writing to `path`, with the container's extension.
    pub fn start(recorder: &alptra_player::Recorder, path: &Path) -> Self {
        let recording = recorder.start(&path.with_extension(""));
        Self { recording, path: std::sync::OnceLock::new(), started: Instant::now(), stopped_after: None }
    }
}

impl StreamRecording for PlayerRecorder {
    fn path(&self) -> Option<&Path> {
        if self.path.get().is_none() {
            if let Some(path) = self.recording.path() {
                let _ = self.path.set(path);
            }
        }
        self.path.get().map(PathBuf::as_path)
    }

    fn is_recording(&self) -> bool {
        self.recording.is_recording()
    }

    fn bytes(&self) -> u64 {
        self.path().and_then(|p| fs::metadata(p).ok()).map_or(0, |m| m.len())
    }

    fn elapsed(&self) -> Duration {
        self.stopped_after.unwrap_or_else(|| self.started.elapsed())
    }

    fn stop(&mut self) -> Option<PathBuf> {
        if self.stopped_after.is_none() {
            self.stopped_after = Some(self.started.elapsed());
        }
        let path = self.recording.stop();
        if let Some(why) = self.recording.failed() {
            log::warn!("iptv recording: {why}");
        }
        path
    }
}

pub struct LiveStreamRecorder {
    path: PathBuf,
    bytes: Arc<AtomicU64>,
    running: Arc<AtomicBool>,
    stop: Arc<AtomicBool>,
    started: Instant,
    stopped_after: Option<Duration>,
    worker: Option<JoinHandle<()>>,
    finished: Option<mpsc::Receiver<()>>,
}

/// Whether this is a whole null packet, sent by the reader while it waits for more data.
pub fn is_null_packet(data: &[u8]) -> bool {
    data.len() == PACKET_SIZE && data[0] == 0x47 && (((data[1] & 0x1F) as u16) << 8 | data[2] as u16) == 0x1FFF
}

impl LiveStreamRecorder {
    /// Starts writing from key frame `from` into a new file at `path`.
    pub fn start(stream: &LiveTransportStream, from: LiveKeyframe, path: &Path) -> Result<Self> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(path)
            .with_context(|| format!("opening {}", path.display()))?;
        let mut reader = stream.open_reader(from);
        let bytes = Arc::new(AtomicU64::new(0));
        let running = Arc::new(AtomicBool::new(true));
        let stop = Arc::new(AtomicBool::new(false));
        let (done, finished) = mpsc::channel();
        let (count, alive, halt) = (bytes.clone(), running.clone(), stop.clone());
        let worker = std::thread::Builder::new().name("iptv-recorder".into()).spawn(move || {
            let mut out = BufWriter::with_capacity(1 << 16, file);
            let mut buffer = vec![0u8; PACKET_SIZE * 512];
            while !halt.load(Ordering::SeqCst) {
                let read = match reader.read(&mut buffer) {
                    Ok(0) => break,
                    Ok(read) => read,
                    Err(e) => {
                        log::info!("iptv recording: {e}");
                        break;
                    }
                };
                if is_null_packet(&buffer[..read]) {
                    continue;
                }
                if let Err(e) = out.write_all(&buffer[..read]) {
                    log::info!("iptv recording: {e}");
                    break;
                }
                count.fetch_add(read as u64, Ordering::Relaxed);
            }
            reader.detach();
            let _ = out.flush();
            alive.store(false, Ordering::SeqCst);
            let _ = done.send(());
        })?;
        Ok(Self {
            path: path.to_path_buf(),
            bytes,
            running,
            stop,
            started: Instant::now(),
            stopped_after: None,
            worker: Some(worker),
            finished: Some(finished),
        })
    }
}

impl StreamRecording for LiveStreamRecorder {
    fn path(&self) -> Option<&Path> {
        Some(&self.path)
    }

    fn is_recording(&self) -> bool {
        self.running.load(Ordering::SeqCst)
    }

    fn bytes(&self) -> u64 {
        self.bytes.load(Ordering::Relaxed)
    }

    fn elapsed(&self) -> Duration {
        self.stopped_after.unwrap_or_else(|| self.started.elapsed())
    }

    fn stop(&mut self) -> Option<PathBuf> {
        let worker = self.worker.take()?;
        self.stop.store(true, Ordering::SeqCst);
        // The reader sends a null packet at least four times a second, so the copy notices the stop quickly.
        let finished = self.finished.take().map(|f| f.recv_timeout(Duration::from_secs(5)).is_ok()).unwrap_or(true);
        if finished {
            let _ = worker.join();
        } else {
            log::info!("iptv recording: the stream did not let go in time");
        }
        self.stopped_after = Some(self.started.elapsed());
        Some(self.path.clone())
    }
}

impl Drop for LiveStreamRecorder {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn null_packets() {
        let mut packet = vec![0u8; PACKET_SIZE];
        packet[0] = 0x47;
        packet[1] = 0x1F;
        packet[2] = 0xFF;
        assert!(is_null_packet(&packet));
        packet[1] = 0x40 | 0x1F;
        assert!(is_null_packet(&packet));
        packet[2] = 0x00;
        assert!(!is_null_packet(&packet));
        assert!(!is_null_packet(&packet[..100]));
        let mut two = vec![0u8; PACKET_SIZE * 2];
        two[0] = 0x47;
        two[1] = 0x1F;
        two[2] = 0xFF;
        assert!(!is_null_packet(&two));
    }
}
