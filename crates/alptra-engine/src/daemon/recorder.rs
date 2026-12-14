//! Writes the live transport stream to a file from the daemon's mirror port:
//! the selected service, already descrambled, so the file plays anywhere.

use std::fs::{self, File, OpenOptions};
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use anyhow::{bail, Context, Result};

use super::loopback::{Reader, ReaderHandle};
use crate::data_folder;

/// A recording being written, from the mirror port or from an internet stream.
pub trait StreamRecording: Send {
    /// The file written; its extension may differ when the player picks the container.
    fn path(&self) -> Option<&Path>;
    /// False once stopped or once the stream ended by itself.
    fn is_recording(&self) -> bool;
    fn bytes(&self) -> u64;
    fn elapsed(&self) -> Duration;
    /// Stops and closes the file; the path written to.
    fn stop(&mut self) -> Option<PathBuf>;
}

pub struct StreamRecorder {
    port: u16,
    path: Option<PathBuf>,
    bytes: Arc<AtomicU64>,
    running: Arc<AtomicBool>,
    started: Option<Instant>,
    stopped_after: Option<Duration>,
    reader: Option<ReaderHandle>,
    worker: Option<JoinHandle<()>>,
}

impl StreamRecorder {
    pub fn new(mirror_port: u16) -> Self {
        Self {
            port: mirror_port,
            path: None,
            bytes: Arc::default(),
            running: Arc::default(),
            started: None,
            stopped_after: None,
            reader: None,
            worker: None,
        }
    }

    /// Where the native application keeps its recordings too.
    pub fn default_directory() -> PathBuf {
        data_folder::root().join("recordings")
    }

    pub fn start(&mut self, channel_name: &str, directory: Option<&Path>) -> Result<()> {
        let folder = directory.map(Path::to_path_buf).unwrap_or_else(Self::default_directory);
        let stamp = chrono::Local::now().format("%Y-%m-%d %H-%M-%S");
        self.start_at(&folder.join(format!("{} {stamp}.ts", sanitise(channel_name))), false)
    }

    /// An existing file is replaced only when asked.
    pub fn start_at(&mut self, path: &Path, overwrite: bool) -> Result<()> {
        if self.is_recording() {
            bail!("A recording is already running.");
        }
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let mut options = OpenOptions::new();
        options.write(true);
        if overwrite {
            options.create(true).truncate(true);
        } else {
            options.create_new(true);
        }
        let file = options.open(path).with_context(|| format!("opening {}", path.display()))?;
        // A recorder that falls behind loses picture, so its queue is generous.
        let reader = Reader::open(self.port, 32768)?;
        self.reader = Some(reader.handle());
        self.path = Some(path.to_path_buf());
        self.bytes.store(0, Ordering::SeqCst);
        self.running.store(true, Ordering::SeqCst);
        self.started = Some(Instant::now());
        self.stopped_after = None;
        let bytes = self.bytes.clone();
        let running = self.running.clone();
        self.worker = Some(std::thread::Builder::new().name("recorder".into()).spawn(move || {
            write_loop(reader, file, &bytes, &running);
        })?);
        Ok(())
    }
}

fn write_loop(reader: Reader, file: File, bytes: &AtomicU64, running: &AtomicBool) {
    let mut out = BufWriter::with_capacity(1 << 16, file);
    while running.load(Ordering::SeqCst) {
        let Some(datagram) = reader.receive(Duration::from_millis(500)) else { continue };
        if out.write_all(&datagram).is_err() {
            break;
        }
        bytes.fetch_add(datagram.len() as u64, Ordering::Relaxed);
    }
    let _ = out.flush();
    running.store(false, Ordering::SeqCst);
}

impl StreamRecording for StreamRecorder {
    fn path(&self) -> Option<&Path> {
        self.path.as_deref()
    }

    fn is_recording(&self) -> bool {
        self.running.load(Ordering::SeqCst)
    }

    fn bytes(&self) -> u64 {
        self.bytes.load(Ordering::Relaxed)
    }

    fn elapsed(&self) -> Duration {
        self.stopped_after.or_else(|| self.started.map(|s| s.elapsed())).unwrap_or_default()
    }

    fn stop(&mut self) -> Option<PathBuf> {
        let worker = self.worker.take()?;
        self.running.store(false, Ordering::SeqCst);
        if let Some(reader) = self.reader.take() {
            reader.close();
        }
        let _ = worker.join();
        self.stopped_after = self.started.map(|s| s.elapsed());
        self.path.clone()
    }
}

impl Drop for StreamRecorder {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Characters a file name cannot hold become underscores.
pub fn sanitise(name: &str) -> String {
    let cleaned: String =
        name.chars().map(|c| if c < ' ' || r#"<>:"/\|?*"#.contains(c) { '_' } else { c }).collect();
    let cleaned = cleaned.trim();
    if cleaned.is_empty() {
        "recording".into()
    } else {
        cleaned.into()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitises_names() {
        assert_eq!(sanitise(" A/B:C? "), "A_B_C_");
        assert_eq!(sanitise("  "), "recording");
    }
}
