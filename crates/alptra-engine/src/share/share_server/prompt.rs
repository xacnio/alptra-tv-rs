//! The pairing prompt the server's user answers, and the fixed deadline from accept to hello.

use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use chrono::{DateTime, Utc};

use crate::share::share_networks::PeerNetwork;
use crate::share::share_protocol;
use crate::share::{lock, Event};

/// The incoming pairing request the server's user answers.
pub struct PairingPrompt {
    client_name: String,
    code: u32,
    until: DateTime<Utc>,
    address: String,
    network: PeerNetwork,
    via: String,
    answer: Mutex<Option<bool>>,
    answered: Condvar,
    ended: Event<()>,
}

impl PairingPrompt {
    pub(crate) fn new(
        client_name: &str,
        code: u32,
        until: DateTime<Utc>,
        address: &str,
        network: PeerNetwork,
        via: &str,
    ) -> Arc<Self> {
        Arc::new(Self {
            client_name: client_name.into(),
            code,
            until,
            address: address.into(),
            network,
            via: via.into(),
            answer: Mutex::new(None),
            answered: Condvar::new(),
            ended: Event::default(),
        })
    }

    pub fn client_name(&self) -> &str {
        &self.client_name
    }

    /// The peer's address, shown beside its name.
    pub fn address(&self) -> &str {
        &self.address
    }

    /// The kind of network it came in on.
    pub fn network(&self) -> PeerNetwork {
        self.network
    }

    /// The adapter it came in on, as the "Share on" list shows it.
    pub fn via(&self) -> &str {
        &self.via
    }

    pub fn code(&self) -> u32 {
        self.code
    }

    /// The code as shown: `123 456`.
    pub fn code_text(&self) -> String {
        share_protocol::format_code(self.code)
    }

    pub fn until(&self) -> DateTime<Utc> {
        self.until
    }

    /// Raised when the prompt ends without an answer from here (timeout, the client went away).
    pub fn on_ended(&self, handler: impl Fn(&()) + Send + Sync + 'static) {
        self.ended.subscribe(handler);
    }

    /// Still waiting for an answer.
    pub fn is_open(&self) -> bool {
        lock(&self.answer).is_none()
    }

    /// Allows this prompt's device, and only it: once the prompt has ended nothing an
    /// Allow tap does can reach another device's prompt. False when it came too late.
    pub fn allow(&self) -> bool {
        self.settle(true)
    }

    pub fn deny(&self) -> bool {
        self.settle(false)
    }

    fn settle(&self, allow: bool) -> bool {
        let mut answer = lock(&self.answer);
        if answer.is_some() {
            return false;
        }
        *answer = Some(allow);
        self.answered.notify_all();
        true
    }

    pub(crate) fn end(&self) {
        if self.settle(false) {
            self.ended.raise(&());
        }
    }

    /// The answer, or None when `wait` passes or `abort` says so first.
    pub(crate) fn wait(&self, wait: Duration, abort: impl Fn() -> bool) -> Option<bool> {
        let until = Instant::now() + wait;
        let mut answer = lock(&self.answer);
        loop {
            if let Some(answer) = *answer {
                return Some(answer);
            }
            let now = Instant::now();
            if abort() || now >= until {
                return None;
            }
            let step = (until - now).min(Duration::from_millis(100));
            answer = self.answered.wait_timeout(answer, step).unwrap_or_else(|e| e.into_inner()).0;
        }
    }
}

struct DeadlineState {
    remaining: Duration,
    since: Instant,
    paused: bool,
    disarmed: bool,
    expired: bool,
}

/// One fixed deadline from accept to hello, over the TLS handshake and the first
/// messages alike. Pings and bytes do not move it; only the pairing prompt of
/// this connection pauses it while the server's user decides. When it passes,
/// its action closes the connection.
pub(crate) struct HelloDeadline {
    state: Mutex<DeadlineState>,
    changed: Condvar,
}

impl HelloDeadline {
    pub fn start(span: Duration, on_expiry: impl FnOnce() + Send + 'static) -> Arc<Self> {
        let deadline = Arc::new(Self {
            state: Mutex::new(DeadlineState {
                remaining: span,
                since: Instant::now(),
                paused: false,
                disarmed: false,
                expired: false,
            }),
            changed: Condvar::new(),
        });
        let watching = deadline.clone();
        thread::spawn(move || {
            if watching.run() {
                on_expiry();
            }
        });
        deadline
    }

    /// True once it has passed.
    fn run(&self) -> bool {
        let mut state = lock(&self.state);
        loop {
            if state.disarmed {
                return false;
            }
            if state.paused {
                state = self.changed.wait(state).unwrap_or_else(|e| e.into_inner());
                continue;
            }
            let passed = state.since.elapsed();
            if passed >= state.remaining {
                state.expired = true;
                return true;
            }
            let left = state.remaining - passed;
            state = self.changed.wait_timeout(state, left).unwrap_or_else(|e| e.into_inner()).0;
        }
    }

    pub fn expired(&self) -> bool {
        lock(&self.state).expired
    }

    pub fn pause(&self) {
        let mut state = lock(&self.state);
        if state.paused || state.disarmed || state.expired {
            return;
        }
        let passed = state.since.elapsed();
        state.remaining = state.remaining.saturating_sub(passed);
        state.paused = true;
        self.changed.notify_all();
    }

    pub fn resume(&self) {
        let mut state = lock(&self.state);
        if !state.paused || state.disarmed {
            return;
        }
        state.paused = false;
        state.since = Instant::now();
        self.changed.notify_all();
    }

    /// Hello said (or the connection gone): no deadline from here on.
    pub fn disarm(&self) {
        lock(&self.state).disarmed = true;
        self.changed.notify_all();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};

    #[test]
    fn the_deadline_pauses_and_fires() {
        let fired = Arc::new(AtomicBool::new(false));
        let flag = fired.clone();
        let deadline = HelloDeadline::start(Duration::from_millis(150), move || flag.store(true, Ordering::SeqCst));
        deadline.pause();
        thread::sleep(Duration::from_millis(300));
        assert!(!fired.load(Ordering::SeqCst) && !deadline.expired());
        deadline.resume();
        thread::sleep(Duration::from_millis(400));
        assert!(fired.load(Ordering::SeqCst) && deadline.expired());

        let fired = Arc::new(AtomicBool::new(false));
        let flag = fired.clone();
        let deadline = HelloDeadline::start(Duration::from_millis(100), move || flag.store(true, Ordering::SeqCst));
        deadline.disarm();
        thread::sleep(Duration::from_millis(250));
        assert!(!fired.load(Ordering::SeqCst));
    }

    #[test]
    fn a_prompt_is_answered_once() {
        let prompt = PairingPrompt::new("Phone", 42, Utc::now(), "10.0.0.2", PeerNetwork::Local, "Wi-Fi");
        assert_eq!(prompt.code_text(), "000 042");
        assert!(prompt.is_open() && prompt.allow() && !prompt.deny() && !prompt.is_open());
        assert_eq!(prompt.wait(Duration::from_millis(10), || false), Some(true));
        let late = PairingPrompt::new("Phone", 1, Utc::now(), "", PeerNetwork::Local, "");
        late.end();
        assert!(!late.allow());
    }
}
