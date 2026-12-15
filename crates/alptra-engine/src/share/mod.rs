//! Tuner sharing between devices (protocol format 1) and SAT>IP receivers.

pub mod sat_ip;
pub mod sat_ip_discovery;
pub mod sat_ip_receivers;
pub mod sat_ip_tuner;
pub mod share_backend;
pub mod share_client;
pub mod share_frames;
pub mod share_identity;
pub mod share_networks;
pub mod share_protocol;
pub mod share_receivers;
pub mod share_server;
pub mod share_stores;
pub mod share_tune;
pub mod share_tuner;
pub(crate) mod tls;
pub mod tuner_arbiter;

use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

/// Where the share code writes its diagnostics.
pub type Log = Arc<dyn Fn(&str) + Send + Sync>;

pub(crate) fn no_log() -> Log {
    Arc::new(|_| {})
}

pub(crate) fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

type Handler<A> = Arc<dyn Fn(&A) + Send + Sync>;

/// Handlers called in order on the raising thread.
pub struct Event<A: ?Sized> {
    handlers: Mutex<Vec<Handler<A>>>,
}

impl<A: ?Sized> Default for Event<A> {
    fn default() -> Self {
        Self { handlers: Mutex::new(Vec::new()) }
    }
}

impl<A: ?Sized> Event<A> {
    pub fn subscribe(&self, handler: impl Fn(&A) + Send + Sync + 'static) {
        lock(&self.handlers).push(Arc::new(handler));
    }

    pub fn raise(&self, value: &A) {
        let handlers: Vec<_> = lock(&self.handlers).clone();
        for handler in handlers {
            handler(value);
        }
    }
}

/// A cancellation flag that can be waited on.
#[derive(Clone, Default)]
pub struct Cancel(Arc<(Mutex<bool>, Condvar)>);

impl Cancel {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn cancel(&self) {
        *lock(&self.0 .0) = true;
        self.0 .1.notify_all();
    }

    pub fn is_cancelled(&self) -> bool {
        *lock(&self.0 .0)
    }

    /// Sleeps up to `span`; true when cancelled meanwhile.
    pub fn wait(&self, span: Duration) -> bool {
        let until = Instant::now() + span;
        let mut cancelled = lock(&self.0 .0);
        while !*cancelled {
            let now = Instant::now();
            if now >= until {
                return false;
            }
            cancelled = self.0 .1.wait_timeout(cancelled, until - now).unwrap_or_else(|e| e.into_inner()).0;
        }
        true
    }
}

/// A one-shot value several threads may wait for.
pub(crate) struct Slot<T: Clone> {
    value: Mutex<Option<T>>,
    ready: Condvar,
}

impl<T: Clone> Default for Slot<T> {
    fn default() -> Self {
        Self { value: Mutex::new(None), ready: Condvar::new() }
    }
}

impl<T: Clone> Slot<T> {
    /// False when a value was already set.
    pub fn set(&self, value: T) -> bool {
        let mut held = lock(&self.value);
        if held.is_some() {
            return false;
        }
        *held = Some(value);
        self.ready.notify_all();
        true
    }

    /// The value, or None when `span` passes or `abort` says so first.
    pub fn wait(&self, span: Duration, abort: impl Fn() -> bool) -> Option<T> {
        let until = Instant::now() + span;
        let mut held = lock(&self.value);
        loop {
            if let Some(value) = held.as_ref() {
                return Some(value.clone());
            }
            if abort() {
                return None;
            }
            let now = Instant::now();
            if now >= until {
                return None;
            }
            // Short steps so an abort is seen without a link between the two.
            let step = (until - now).min(Duration::from_millis(50));
            held = self.ready.wait_timeout(held, step).unwrap_or_else(|e| e.into_inner()).0;
        }
    }
}
