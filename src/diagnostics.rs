//! The log: `%TEMP%\alptra-tv-app.log`, written on a thread of its own in batches.
//! Past 16 MiB it starts again with the previous one kept as `alptra-tv-app.old.log`.

use std::fs::OpenOptions;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};

const MAX_BYTES: u64 = 16 << 20;

struct Diagnostics {
    pending: Mutex<Vec<String>>,
    queued: Condvar,
    /// Held while the file is written, so lines keep their order.
    file: Mutex<PathBuf>,
}

static LOG: OnceLock<Diagnostics> = OnceLock::new();

pub fn log_path() -> PathBuf {
    std::env::temp_dir().join("alptra-tv-app.log")
}

fn old_path(path: &Path) -> PathBuf {
    path.with_extension("old.log")
}

/// Starts the writer and routes the `log` crate here.
pub fn init() {
    let diagnostics =
        Diagnostics { pending: Mutex::new(Vec::new()), queued: Condvar::new(), file: Mutex::new(log_path()) };
    if LOG.set(diagnostics).is_err() {
        return;
    }
    let _ = std::thread::Builder::new().name("diagnostics".into()).spawn(run);
    if log::set_logger(&Logger).is_ok() {
        log::set_max_level(log::LevelFilter::Info);
    }
}

/// One line, queued.
pub fn write(text: &str) {
    let Some(log) = LOG.get() else { return };
    let line = line(&chrono::Local::now().format("%H:%M:%S%.3f").to_string(), std::process::id(), text);
    if let Ok(mut pending) = log.pending.lock() {
        pending.push(line);
        log.queued.notify_one();
    }
}

/// One line, in the file when this returns: for what comes just before the process may end.
pub fn write_now(text: &str) {
    write(text);
    flush();
}

fn line(time: &str, pid: u32, text: &str) -> String {
    format!("{time} [{pid}] {text}\r\n")
}

fn run() {
    let Some(log) = LOG.get() else { return };
    loop {
        {
            let Ok(pending) = log.pending.lock() else { return };
            let Ok(_pending) = log.queued.wait_while(pending, |pending| pending.is_empty()) else { return };
        }
        // Lines that come together are written together.
        std::thread::sleep(Duration::from_millis(20));
        flush();
    }
}

/// Everything queued so far is in the file when this returns.
pub fn flush() {
    let Some(log) = LOG.get() else { return };
    let Ok(path) = log.file.lock() else { return };
    let text: String = match log.pending.lock() {
        Ok(mut pending) => pending.drain(..).collect(),
        Err(_) => return,
    };
    if !text.is_empty() {
        append(&path, &text);
    }
}

fn append(path: &Path, text: &str) {
    if std::fs::metadata(path).is_ok_and(|meta| meta.len() > MAX_BYTES) {
        let old = old_path(path);
        let _ = std::fs::remove_file(&old);
        let _ = std::fs::rename(path, old);
    }
    if let Ok(mut file) = OpenOptions::new().create(true).append(true).open(path) {
        let _ = file.write_all(text.as_bytes());
    }
}

/// Beats of the window's thread, in ms since the watch began; a gap is written to the log.
pub struct Heartbeat {
    began: Instant,
    last: AtomicU64,
}

impl Heartbeat {
    pub fn beat(&self) {
        self.last.store(self.began.elapsed().as_millis() as u64, Ordering::Relaxed);
    }
}

/// Watches the beats from a thread of its own; a stall past a second is logged once it ends.
pub fn watch_window_thread() -> std::sync::Arc<Heartbeat> {
    let heart = std::sync::Arc::new(Heartbeat { began: Instant::now(), last: AtomicU64::new(0) });
    let watched = heart.clone();
    let _ = std::thread::Builder::new().name("window-watch".into()).spawn(move || {
        let mut stalled_since: Option<u64> = None;
        loop {
            std::thread::sleep(Duration::from_millis(250));
            let now = watched.began.elapsed().as_millis() as u64;
            let last = watched.last.load(Ordering::Relaxed);
            match stalled_since {
                None if now.saturating_sub(last) > 1000 => stalled_since = Some(last),
                Some(since) if last > since => {
                    write(&format!("window thread: stalled for {} ms", last - since));
                    stalled_since = None;
                }
                _ => {}
            }
        }
    });
    heart
}

struct Logger;

impl log::Log for Logger {
    fn enabled(&self, metadata: &log::Metadata) -> bool {
        metadata.level() <= log::Level::Info
    }

    fn log(&self, record: &log::Record) {
        if !self.enabled(record.metadata()) {
            return;
        }
        let text = record.args().to_string();
        match record.level() {
            log::Level::Error | log::Level::Warn => {
                write(&format!("{}: {text}", record.level().as_str().to_lowercase()))
            }
            _ => write(&text),
        }
    }

    fn flush(&self) {
        flush();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn line_shape() {
        assert_eq!(line("09:05:01.020", 42, "window starting"), "09:05:01.020 [42] window starting\r\n");
    }

    #[test]
    fn old_log_name() {
        assert_eq!(old_path(Path::new(r"C:\t\alptra-tv-app.log")), PathBuf::from(r"C:\t\alptra-tv-app.old.log"));
    }

    #[test]
    fn rotates_past_the_limit() {
        let dir = std::env::temp_dir().join(format!("alptra-diag-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("alptra-tv-app.log");
        let file = std::fs::File::create(&path).unwrap();
        file.set_len(MAX_BYTES + 1).unwrap();
        drop(file);
        append(&path, "fresh\r\n");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "fresh\r\n");
        assert_eq!(std::fs::metadata(old_path(&path)).unwrap().len(), MAX_BYTES + 1);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
