//! The last few minutes of a live broadcast held in memory for pause and rewind.
//!
//! Memory is committed in blocks as data arrives, then reused as a ring; nothing touches disk. The writer never
//! waits for the player; when it laps the reader, the reader is dragged forward. Positions never wrap (memory
//! offset is position modulo size). A transport stream decodes from anywhere, so nothing is indexed.

use std::io::{self, Read};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

/// The smallest that is any use: about twenty seconds of a television channel.
pub const LEAST_BYTES: usize = 16 * 1024 * 1024;

/// Blocks are allocated only as the broadcast reaches them.
const BLOCK_BYTES: usize = 64 * 1024;

struct State {
    blocks: Vec<Option<Box<[u8]>>>,
    /// How much has been written since the start, counting past the end of the memory.
    live: u64,
    /// Where the player has read up to, in the same counting.
    read: u64,
    /// What was written in the last second, for turning seconds into bytes.
    rate_bytes: u64,
    rate_from: Instant,
    bytes_per_second: f64,
    closed: bool,
    disposed: bool,
}

struct Shared {
    capacity: usize,
    state: Mutex<State>,
    written: Condvar,
}

/// A ring of the broadcast; clones share it.
#[derive(Clone)]
pub struct TimeshiftBuffer {
    shared: Arc<Shared>,
}

impl TimeshiftBuffer {
    pub fn new(bytes: usize) -> Self {
        let capacity = LEAST_BYTES.max(bytes);
        let blocks = (0..capacity.div_ceil(BLOCK_BYTES)).map(|_| None).collect();
        let state = State {
            blocks,
            live: 0,
            read: 0,
            rate_bytes: 0,
            rate_from: Instant::now(),
            bytes_per_second: 0.0,
            closed: false,
            disposed: false,
        };
        Self { shared: Arc::new(Shared { capacity, state: Mutex::new(state), written: Condvar::new() }) }
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.shared.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// What the player reads the broadcast through. It cannot be sought: a jump is made by moving the
    /// buffer and opening a reader again.
    pub fn reader(&self) -> TimeshiftReader {
        TimeshiftReader { buffer: self.clone(), served: 0 }
    }

    /// The maximum amount of broadcast data it can hold.
    pub fn capacity(&self) -> usize {
        self.shared.capacity
    }

    /// Memory committed so far; capacity is reached only after the ring has filled once.
    pub fn allocated_bytes(&self) -> usize {
        self.lock().blocks.iter().flatten().map(|b| b.len()).sum()
    }

    /// How far behind the live edge the player is.
    pub fn behind(&self) -> Duration {
        let state = self.lock();
        seconds(&state, state.live - state.read)
    }

    /// How far back it is possible to go just now: what is held, or the whole broadcast if it is shorter.
    pub fn held(&self) -> Duration {
        let state = self.lock();
        seconds(&state, state.live.min(self.shared.capacity as u64))
    }

    /// Whether the player is at the live edge, give or take a moment.
    pub fn at_live(&self) -> bool {
        self.behind() < Duration::from_secs(1)
    }

    /// The broadcast as it arrives, from whoever reads the carrier or the server.
    pub fn write(&self, data: &[u8]) {
        if data.is_empty() {
            return;
        }
        let capacity = self.shared.capacity;
        {
            let mut state = self.lock();
            if state.closed {
                return;
            }
            // More than the whole memory in one go: only the last of it could survive anyway.
            let take = if data.len() > capacity { &data[data.len() - capacity..] } else { data };
            let live = state.live;
            store(&mut state.blocks, capacity, live, take);
            state.live += take.len() as u64;

            // The writer has come round to the reader: the reader can only be where the oldest now is.
            let oldest = state.live.saturating_sub(capacity as u64);
            if state.read < oldest {
                state.read = oldest;
            }

            state.rate_bytes += take.len() as u64;
            let elapsed = state.rate_from.elapsed();
            if elapsed >= Duration::from_secs(1) {
                // Smoothed, so one slow read does not move the rate about.
                let measured = state.rate_bytes as f64 / elapsed.as_secs_f64();
                state.bytes_per_second = if state.bytes_per_second <= 0.0 {
                    measured
                } else {
                    state.bytes_per_second * 0.7 + measured * 0.3
                };
                state.rate_bytes = 0;
                state.rate_from = Instant::now();
            }
        }
        self.shared.written.notify_all();
    }

    /// Moves the player back through what is held; more than is held goes to the oldest there is.
    /// Returns how far back it ended up.
    pub fn go_back(&self, by: Duration) -> Duration {
        let mut state = self.lock();
        let bytes = bytes(&state, by);
        let oldest = state.live.saturating_sub(self.shared.capacity as u64);
        state.read = (state.read as i64 - bytes).clamp(oldest as i64, state.live as i64) as u64;
        seconds(&state, state.live - state.read)
    }

    /// Forward again, no further than the live edge.
    pub fn go_forward(&self, by: Duration) -> Duration {
        let mut state = self.lock();
        let bytes = bytes(&state, by);
        let oldest = state.live.saturating_sub(self.shared.capacity as u64);
        state.read = (state.read as i64 + bytes).clamp(oldest as i64, state.live as i64) as u64;
        seconds(&state, state.live - state.read)
    }

    /// Places the reader at an exact distance behind the live edge.
    pub fn go_to(&self, behind: Duration) -> Duration {
        let mut state = self.lock();
        let bytes = bytes(&state, behind);
        let oldest = state.live.saturating_sub(self.shared.capacity as u64);
        state.read = (state.live as i64 - bytes).clamp(oldest as i64, state.live as i64) as u64;
        seconds(&state, state.live - state.read)
    }

    /// Back to the live edge, throwing away what was held ahead of the player.
    pub fn go_live(&self) {
        let mut state = self.lock();
        state.read = state.live;
    }

    /// Nothing more will be written; a reader waiting on it is let go.
    pub fn close(&self) {
        {
            let mut state = self.lock();
            if state.closed {
                return;
            }
            state.closed = true;
        }
        self.shared.written.notify_all();
    }

    pub fn dispose(&self) {
        {
            let mut state = self.lock();
            if state.disposed {
                return;
            }
            state.disposed = true;
        }
        self.close();
    }
}

fn rate(state: &State) -> f64 {
    if state.bytes_per_second > 0.0 {
        state.bytes_per_second
    } else {
        1024.0 * 1024.0
    }
}

fn bytes(state: &State, span: Duration) -> i64 {
    (span.as_secs_f64() * rate(state)) as i64
}

fn seconds(state: &State, bytes: u64) -> Duration {
    Duration::from_secs_f64(bytes as f64 / rate(state))
}

fn store(blocks: &mut [Option<Box<[u8]>>], capacity: usize, mut position: u64, mut source: &[u8]) {
    while !source.is_empty() {
        let circular = (position % capacity as u64) as usize;
        let (index, offset) = (circular / BLOCK_BYTES, circular % BLOCK_BYTES);
        let take = source.len().min((BLOCK_BYTES - offset).min(capacity - circular));
        let block = blocks[index]
            .get_or_insert_with(|| vec![0u8; BLOCK_BYTES.min(capacity - index * BLOCK_BYTES)].into_boxed_slice());
        block[offset..offset + take].copy_from_slice(&source[..take]);
        source = &source[take..];
        position += take as u64;
    }
}

fn load(blocks: &[Option<Box<[u8]>>], capacity: usize, mut position: u64, mut destination: &mut [u8]) {
    while !destination.is_empty() {
        let circular = (position % capacity as u64) as usize;
        let (index, offset) = (circular / BLOCK_BYTES, circular % BLOCK_BYTES);
        let take = destination.len().min((BLOCK_BYTES - offset).min(capacity - circular));
        let (part, rest) = destination.split_at_mut(take);
        match &blocks[index] {
            Some(block) => part.copy_from_slice(&block[offset..offset + take]),
            None => part.fill(0),
        }
        destination = rest;
        position += take as u64;
    }
}

/// What the player holds. At the live edge a read waits for more of the broadcast, half a second at a time;
/// once the buffer is closed and read out, it ends.
pub struct TimeshiftReader {
    buffer: TimeshiftBuffer,
    served: u64,
}

impl TimeshiftReader {
    /// How much this reader has handed over.
    pub fn position(&self) -> u64 {
        self.served
    }
}

impl Read for TimeshiftReader {
    fn read(&mut self, into: &mut [u8]) -> io::Result<usize> {
        if into.is_empty() {
            return Ok(0);
        }
        let shared = &self.buffer.shared;
        let mut state = self.buffer.lock();
        loop {
            let waiting = state.live - state.read;
            if waiting > 0 {
                let take = (waiting as usize).min(into.len());
                load(&state.blocks, shared.capacity, state.read, &mut into[..take]);
                state.read += take as u64;
                self.served += take as u64;
                return Ok(take);
            }
            if state.closed {
                return Ok(0);
            }
            state = shared
                .written
                .wait_timeout(state, Duration::from_millis(500))
                .map(|(guard, _)| guard)
                .unwrap_or_else(|e| e.into_inner().0);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wraps_and_drags_the_reader() {
        let buffer = TimeshiftBuffer::new(0);
        let capacity = buffer.capacity();
        assert_eq!(capacity, LEAST_BYTES);
        assert_eq!(buffer.allocated_bytes(), 0);

        let chunk: Vec<u8> = (0..BLOCK_BYTES + 100).map(|i| (i % 251) as u8).collect();
        buffer.write(&chunk);
        assert_eq!(buffer.allocated_bytes(), 2 * BLOCK_BYTES);
        let mut reader = buffer.reader();
        let mut got = vec![0u8; chunk.len()];
        reader.read_exact(&mut got).unwrap();
        assert_eq!(got, chunk);
        assert!(buffer.at_live());

        // More than fits: only the newest stays, and the reader is moved to the oldest.
        let big: Vec<u8> = (0..capacity + 10).map(|i| (i % 253) as u8).collect();
        buffer.write(&big);
        let mut first = [0u8; 4];
        reader.read_exact(&mut first).unwrap();
        assert_eq!(first, big[10..14]);
        assert_eq!(buffer.allocated_bytes(), capacity);
    }

    #[test]
    fn moves_back_and_forward_within_what_is_held() {
        let buffer = TimeshiftBuffer::new(0);
        buffer.write(&vec![7u8; 3 * 1024 * 1024]);
        // Without a measured rate a second is a megabyte.
        let back = buffer.go_back(Duration::from_secs(2));
        assert!((back.as_secs_f64() - 3.0).abs() < 0.01);
        let back = buffer.go_to(Duration::from_secs(1));
        assert!((back.as_secs_f64() - 1.0).abs() < 0.01);
        assert!(buffer.go_forward(Duration::from_secs(5)).is_zero());
        assert!((buffer.held().as_secs_f64() - 3.0).abs() < 0.01);
        buffer.go_back(Duration::from_secs(1));
        buffer.go_live();
        assert!(buffer.at_live());

        buffer.close();
        let mut reader = buffer.reader();
        assert_eq!(reader.read(&mut [0u8; 8]).unwrap(), 0);
        buffer.write(b"ignored");
        assert!(buffer.at_live());
    }

    #[test]
    fn a_waiting_reader_wakes_for_new_data() {
        let buffer = TimeshiftBuffer::new(0);
        let writer = buffer.clone();
        let handle = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(50));
            writer.write(b"abc");
        });
        let mut got = [0u8; 3];
        buffer.reader().read_exact(&mut got).unwrap();
        assert_eq!(&got, b"abc");
        handle.join().unwrap();
    }
}
