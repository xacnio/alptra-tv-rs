//! One running copy per user session: a file lock, plus a socket the first copy listens on so that a second
//! start can bring its window back and leave.

use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;
use std::time::{Duration, Instant};

use alptra_engine::os::{runtime_dir, NamedMutex};

pub const MUTEX_NAME: &str = r"Local\AlptraDtvCsSingleInstance";
pub const ACTIVATE_EVENT_NAME: &str = r"Local\AlptraDtvCsActivate";

/// Held by the running copy for its whole life.
pub struct Primary {
    _mutex: NamedMutex,
    listener: Option<UnixListener>,
}

fn socket_path(name: &str) -> PathBuf {
    let name: String = name.chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '_' }).collect();
    runtime_dir().join(format!("alptra-{name}.sock"))
}

/// The running copy's lock, or none when another copy has it. A lock left by a copy that crashed is free.
pub fn claim(mutex: &str, event: &str) -> Option<Primary> {
    let mutex = match NamedMutex::try_acquire(mutex) {
        Ok(Some(mutex)) => mutex,
        Ok(None) => return None,
        Err(e) => {
            log::warn!("single instance: the lock could not be made: {e}");
            return None;
        }
    };
    let path = socket_path(event);
    // Only the lock holder gets here, so a socket file left behind is stale.
    let _ = std::fs::remove_file(&path);
    let listener = UnixListener::bind(&path).map_err(|e| log::warn!("single instance: {e}")).ok();
    Some(Primary { _mutex: mutex, listener })
}

/// Tells the running copy to come forward.
pub fn signal(event: &str) -> bool {
    UnixStream::connect(socket_path(event)).is_ok()
}

impl Primary {
    /// Calls `activate` on a thread of its own each time another copy signals.
    pub fn watch(&mut self, activate: impl Fn() + Send + 'static) {
        let Some(listener) = self.listener.take() else { return };
        let _ = std::thread::Builder::new().name("activation".into()).spawn(move || {
            for connection in listener.incoming() {
                if connection.is_ok() {
                    activate();
                }
            }
        });
    }
}

/// Started again by the program itself (a reset, a restore): the copy it replaces lets go of the receiver and
/// the databases first.
pub fn wait_for_previous(pid: u32, limit: Duration) {
    let deadline = Instant::now() + limit;
    while Instant::now() < deadline && unsafe { libc::kill(pid as libc::pid_t, 0) } == 0 {
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    #[test]
    fn second_claim_fails_and_signals_the_first() {
        let id = std::process::id();
        let (mutex, event) = (format!(r"Local\AlptraTvTestInstance{id}"), format!(r"Local\AlptraTvTestActivate{id}"));
        let mut first = claim(&mutex, &event).expect("first claim");
        assert!(claim(&mutex, &event).is_none());

        let seen = Arc::new(AtomicUsize::new(0));
        let counter = seen.clone();
        first.watch(move || {
            counter.fetch_add(1, Ordering::SeqCst);
        });
        assert!(signal(&event));
        for _ in 0..100 {
            if seen.load(Ordering::SeqCst) > 0 {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(seen.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn nothing_to_signal_without_a_first() {
        assert!(!signal(&format!(r"Local\AlptraTvTestNobody{}", std::process::id())));
    }
}
