//! One slot's output, batched into stream frames.

use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, Instant};

use crate::share::lock;
use crate::share::share_backend::ShareStreamSource;
use crate::share::share_protocol::{BATCH_BYTES, BATCH_INTERVAL, MAX_FRAME, STREAM_FRAME, TS_PACKET};

use super::Server;

struct Batch {
    bytes: Vec<u8>,
    filled: usize,
    started: Instant,
    rate_window_start: Instant,
    rate_bytes: i64,
}

pub(crate) struct SlotPump {
    server: Weak<Server>,
    slot: i32,
    batch: Mutex<Batch>,
    bytes_per_second: AtomicI64,
    subscription: Mutex<Option<Box<dyn Send>>>,
}

/// `length | 2 | slot | packets`: a whole frame, shared by every client that carries it.
pub(crate) fn stream_frame(slot: i32, packets: &[u8]) -> Arc<[u8]> {
    debug_assert!(2 + packets.len() <= MAX_FRAME);
    let mut frame = Vec::with_capacity(6 + packets.len());
    frame.extend_from_slice(&(2 + packets.len() as u32).to_be_bytes());
    frame.push(STREAM_FRAME);
    frame.push(slot as u8);
    frame.extend_from_slice(packets);
    frame.into()
}

impl SlotPump {
    pub fn start(server: &Arc<Server>, source: &dyn ShareStreamSource, slot: i32) -> anyhow::Result<Arc<Self>> {
        let now = Instant::now();
        let pump = Arc::new(Self {
            server: Arc::downgrade(server),
            slot,
            batch: Mutex::new(Batch {
                bytes: vec![0; BATCH_BYTES + 7 * TS_PACKET * 2],
                filled: 0,
                started: now,
                rate_window_start: now,
                rate_bytes: 0,
            }),
            bytes_per_second: AtomicI64::new(15_000_000 / 8),
            subscription: Mutex::new(None),
        });
        let weak = Arc::downgrade(&pump);
        let subscription = source.subscribe(
            slot,
            Arc::new(move |datagram: &[u8]| {
                if let Some(pump) = weak.upgrade() {
                    pump.on_datagram(datagram);
                }
            }),
        )?;
        *lock(&pump.subscription) = Some(subscription);
        Ok(pump)
    }

    fn on_datagram(&self, datagram: &[u8]) {
        let whole = datagram.len() - datagram.len() % TS_PACKET;
        if whole == 0 {
            return;
        }
        let (mut overflow, mut ready) = (None, None);
        {
            let mut batch = lock(&self.batch);
            if batch.filled + whole > batch.bytes.len() {
                overflow = Some(self.take(&mut batch));
            }
            if batch.filled == 0 {
                batch.started = Instant::now();
            }
            let at = batch.filled;
            batch.bytes[at..at + whole].copy_from_slice(&datagram[..whole]);
            batch.filled += whole;
            batch.rate_bytes += whole as i64;
            if batch.filled >= BATCH_BYTES || batch.started.elapsed() >= BATCH_INTERVAL {
                ready = Some(self.take(&mut batch));
            }
        }
        let rate = self.bytes_per_second.load(Ordering::Relaxed);
        if let Some(server) = self.server.upgrade() {
            for frame in [overflow, ready].into_iter().flatten() {
                server.deliver(self.slot, frame, rate);
            }
        }
    }

    pub fn flush_if_due(&self) {
        let ready = {
            let mut batch = lock(&self.batch);
            (batch.filled > 0 && batch.started.elapsed() >= BATCH_INTERVAL).then(|| self.take(&mut batch))
        };
        if let (Some(frame), Some(server)) = (ready, self.server.upgrade()) {
            server.deliver(self.slot, frame, self.bytes_per_second.load(Ordering::Relaxed));
        }
    }

    fn take(&self, batch: &mut Batch) -> Arc<[u8]> {
        let frame = stream_frame(self.slot, &batch.bytes[..batch.filled]);
        batch.filled = 0;
        let window = batch.rate_window_start.elapsed();
        if window >= Duration::from_secs(1) {
            let rate = (batch.rate_bytes as f64 / window.as_secs_f64()) as i64;
            self.bytes_per_second.store(rate, Ordering::Relaxed);
            batch.rate_bytes = 0;
            batch.rate_window_start = Instant::now();
        }
        frame
    }

    /// Stops reading the slot's output.
    pub fn dispose(&self) {
        lock(&self.subscription).take();
    }
}
