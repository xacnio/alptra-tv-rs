//! Packet queue between the demuxer and one decoder.

use std::collections::VecDeque;
use std::sync::{Condvar, Mutex};
use std::time::{Duration, Instant};

use ffmpeg_sys_next as ff;

use crate::ffi::{seconds, Packet};

pub enum Item {
    Packet(Packet),
    /// Resets the decoder; frames before `target` (seconds) are skipped.
    Flush { serial: u64, target: Option<f64> },
    Eof,
}

struct State {
    items: VecDeque<Item>,
    bytes: usize,
    durations: i64,
    last_push: Instant,
}

pub struct Queue {
    state: Mutex<State>,
    pushed: Condvar,
    pub time_base: ff::AVRational,
}

impl Queue {
    pub fn new(time_base: ff::AVRational) -> Self {
        Self {
            state: Mutex::new(State { items: VecDeque::new(), bytes: 0, durations: 0, last_push: Instant::now() }),
            pushed: Condvar::new(),
            time_base,
        }
    }

    pub fn push(&self, item: Item) {
        let mut state = self.state.lock().unwrap();
        if let Item::Packet(packet) = &item {
            state.bytes += packet.size();
            state.durations += packet.duration();
            state.last_push = Instant::now();
        }
        state.items.push_back(item);
        self.pushed.notify_one();
    }

    pub fn pop(&self, timeout: Duration) -> Option<Item> {
        let mut state = self.state.lock().unwrap();
        if state.items.is_empty() {
            state = self.pushed.wait_timeout(state, timeout).unwrap().0;
        }
        let item = state.items.pop_front()?;
        if let Item::Packet(packet) = &item {
            state.bytes -= packet.size();
            state.durations -= packet.duration();
        }
        Some(item)
    }

    /// Clears the queue, leaving only `item`.
    pub fn reset(&self, item: Item) {
        let mut state = self.state.lock().unwrap();
        state.items.clear();
        state.bytes = 0;
        state.durations = 0;
        state.last_push = Instant::now();
        state.items.push_back(item);
        self.pushed.notify_one();
    }

    pub fn is_empty(&self) -> bool {
        self.state.lock().unwrap().items.is_empty()
    }

    pub fn bytes(&self) -> usize {
        self.state.lock().unwrap().bytes
    }

    pub fn last_push(&self) -> Instant {
        self.state.lock().unwrap().last_push
    }

    /// Buffered media duration in seconds.
    pub fn span(&self) -> f64 {
        span(&self.state.lock().unwrap(), self.time_base)
    }

    /// Drops packets from the front until at most `max` seconds are held.
    pub fn trim(&self, max: f64) {
        let mut state = self.state.lock().unwrap();
        while span(&state, self.time_base) > max {
            match state.items.pop_front() {
                Some(Item::Packet(packet)) => {
                    state.bytes -= packet.size();
                    state.durations -= packet.duration();
                }
                Some(_) => {}
                None => break,
            }
        }
    }
}

fn span(state: &State, time_base: ff::AVRational) -> f64 {
    let stamps = |packet: &Packet| (packet.dts() != ff::AV_NOPTS_VALUE).then(|| (packet.dts(), packet.duration()));
    let packets = || state.items.iter().filter_map(|item| if let Item::Packet(p) = item { Some(p) } else { None });
    let first = packets().find_map(stamps);
    let last = packets().rev().find_map(stamps);
    let summed = seconds(state.durations, time_base).unwrap_or(0.0);
    match (first, last) {
        (Some((first, _)), Some((last, duration))) => {
            let span = seconds(last + duration - first, time_base).unwrap_or(0.0);
            // Timestamp jump inside the queue: fall back to summed durations.
            if (0.0..3600.0).contains(&span) {
                span
            } else {
                summed
            }
        }
        _ => summed,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn packet(dts: i64, duration: i64, size: i32) -> Packet {
        unsafe {
            let raw = ff::av_packet_alloc();
            ff::av_new_packet(raw, size);
            (*raw).dts = dts;
            (*raw).pts = dts;
            (*raw).duration = duration;
            let packet = Packet::take(raw);
            let mut raw = raw;
            ff::av_packet_free(&mut raw);
            packet
        }
    }

    #[test]
    fn span_bytes_and_trim() {
        let queue = Queue::new(ff::AVRational { num: 1, den: 1000 });
        for i in 0..50 {
            queue.push(Item::Packet(packet(i * 40, 40, 100)));
        }
        assert!((queue.span() - 2.0).abs() < 1e-9);
        assert_eq!(queue.bytes(), 5000);
        queue.trim(1.0);
        assert!(queue.span() <= 1.0);
        assert_eq!(queue.bytes(), 2500);
        assert!(matches!(queue.pop(Duration::ZERO), Some(Item::Packet(p)) if p.dts() == 1000));
        queue.reset(Item::Eof);
        assert_eq!(queue.bytes(), 0);
        assert!(matches!(queue.pop(Duration::ZERO), Some(Item::Eof)));
        assert!(queue.pop(Duration::from_millis(1)).is_none());
    }

    #[test]
    fn span_survives_a_timestamp_jump() {
        let queue = Queue::new(ff::AVRational { num: 1, den: 1000 });
        queue.push(Item::Packet(packet(10_000_000, 40, 1)));
        queue.push(Item::Packet(packet(0, 40, 1)));
        assert!((queue.span() - 0.08).abs() < 1e-9);
    }
}
