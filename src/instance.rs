//! One running copy per user session. A second start signals the first, which
//! brings its window back, and leaves; nothing is forwarded but the signal.

use std::time::Duration;

use alptra_engine::os::{wide, NamedMutex};
use windows::core::PCWSTR;
use windows::Win32::Foundation::{CloseHandle, HANDLE, WAIT_OBJECT_0};
use windows::Win32::System::Threading::{
    CreateEventW, OpenEventW, OpenProcess, SetEvent, WaitForSingleObject, EVENT_MODIFY_STATE, INFINITE,
    PROCESS_SYNCHRONIZE,
};

pub const MUTEX_NAME: &str = r"Local\AlptraDtvCsSingleInstance";
pub const ACTIVATE_EVENT_NAME: &str = r"Local\AlptraDtvCsActivate";

/// Held by the running copy for its whole life.
pub struct Primary {
    _mutex: NamedMutex,
    event: Option<Event>,
}

struct Event(HANDLE);

unsafe impl Send for Event {}

impl Event {
    fn wait(&self) -> bool {
        unsafe { WaitForSingleObject(self.0, INFINITE) == WAIT_OBJECT_0 }
    }
}

impl Drop for Event {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

/// The running copy's lock, or none when another copy has it. An abandoned
/// mutex (the previous copy crashed) counts as taken.
pub fn claim(mutex: &str, event: &str) -> Option<Primary> {
    let mutex = match NamedMutex::try_acquire(mutex) {
        Ok(Some(mutex)) => mutex,
        Ok(None) => return None,
        Err(e) => {
            // Without the lock the copy still runs, as one that cannot tell.
            log::warn!("single instance: the mutex could not be made: {e}");
            return None;
        }
    };
    let name = wide(event);
    let event = unsafe { CreateEventW(None, false, false, PCWSTR(name.as_ptr())) }.ok().map(Event);
    Some(Primary { _mutex: mutex, event })
}

/// Tells the running copy to come forward. Missing when it is between taking
/// the mutex and making its event; it is still the only copy then.
pub fn signal(event: &str) -> bool {
    let name = wide(event);
    match unsafe { OpenEventW(EVENT_MODIFY_STATE, false, PCWSTR(name.as_ptr())) } {
        Ok(handle) => {
            let set = unsafe { SetEvent(handle) }.is_ok();
            unsafe {
                let _ = CloseHandle(handle);
            }
            set
        }
        Err(_) => false,
    }
}

impl Primary {
    /// Calls `activate` on a thread of its own each time another copy signals.
    pub fn watch(&mut self, activate: impl Fn() + Send + 'static) {
        let Some(event) = self.event.take() else { return };
        let _ = std::thread::Builder::new().name("activation".into()).spawn(move || {
            while event.wait() {
                activate();
            }
        });
    }
}

/// Started again by the program itself (a reset, a restore): the copy it
/// replaces lets go of the receiver and the databases first.
pub fn wait_for_previous(pid: u32, limit: Duration) {
    let Ok(process) = (unsafe { OpenProcess(PROCESS_SYNCHRONIZE, false, pid) }) else { return };
    unsafe {
        let _ = WaitForSingleObject(process, limit.as_millis().min(u32::MAX as u128) as u32);
        let _ = CloseHandle(process);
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
        // Another thread stands in for another process: a mutex is owned per thread.
        let (m, e) = (mutex.clone(), event.clone());
        assert!(std::thread::spawn(move || claim(&m, &e).is_none()).join().unwrap());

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
