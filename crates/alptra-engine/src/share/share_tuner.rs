//! A paired server's receiver as a search tuner: each carrier is asked for whole with `watch_tune` and comes over
//! the share connection. The server tunes it with its own dish settings and stores nothing.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{anyhow, bail, Result};

use super::share_backend::ShareStatus;
use super::share_client::{ShareFailure, ShareSession, ShareSink};
use super::share_stores::PairedServer;
use super::share_tune::TuneTarget;
use super::{lock, Log};
use crate::catalog::{Satellite, Transponder};
use crate::daemon::loopback::{Feeder, Reader};
use crate::daemon::search_tuner::SearchTuner;
use crate::daemon::status::TunerStatus;

const READER_CAPACITY: usize = 32_768;
// A receiver whose program was closed for being unused takes ~4.5 s to start again.
const ANSWER_WITHIN: Duration = Duration::from_secs(10);
const POLL: Duration = Duration::from_millis(50);

/// One server's connection, kept while its dish has the satellites searched.
struct Link {
    session: ShareSession,
    satellites: Vec<(i32, String)>,
    status: Arc<Mutex<Option<(ShareStatus, Instant)>>>,
}

pub struct ShareSearchTuner {
    servers: Vec<PairedServer>,
    client_id: String,
    log: Option<Log>,
    link: Mutex<Option<Link>>,
    feeder: Arc<Mutex<Option<Feeder>>>,
    tuned_at: Mutex<Instant>,
}

impl ShareSearchTuner {
    /// Connects at the first tune, to the first of `servers` whose dish has the satellite.
    pub fn new(servers: Vec<PairedServer>, client_id: &str, log: Option<Log>) -> Self {
        Self {
            servers,
            client_id: client_id.into(),
            log,
            link: Mutex::new(None),
            feeder: Arc::default(),
            tuned_at: Mutex::new(Instant::now()),
        }
    }

    /// A connection of its own, so the stream reaches the search and not the player.
    fn connect(&self, server: &PairedServer) -> Result<Link, ShareFailure> {
        let feeding = self.feeder.clone();
        let sink: ShareSink = Arc::new(move |packets: &[u8]| {
            if let Some(feeder) = lock(&feeding).as_ref() {
                feeder.feed(packets);
            }
        });
        let session = ShareSession::connect(server, &self.client_id, sink, self.log.clone(), None, None, None)?;
        let satellites = session.satellites(ANSWER_WITHIN, None).unwrap_or_default();
        let status: Arc<Mutex<Option<(ShareStatus, Instant)>>> = Arc::default();
        let heard = status.clone();
        session.on_status(move |s| *lock(&heard) = Some((s.clone(), Instant::now())));
        Ok(Link { session, satellites, status })
    }

    /// The open connection to a server whose dish has this position; None when no server's has it.
    fn link_for(&self, orbital: i32) -> Option<Result<ShareSession>> {
        let mut link = lock(&self.link);
        if let Some(open) = link.as_ref().filter(|l| l.session.is_open()) {
            if open.satellites.iter().any(|(o, _)| *o == orbital) {
                return Some(Ok(open.session.clone()));
            }
        }
        if let Some(old) = link.take() {
            old.session.close();
        }
        let mut reached = false;
        for server in &self.servers {
            match self.connect(server) {
                Ok(open) if open.satellites.iter().any(|(o, _)| *o == orbital) => {
                    let session = open.session.clone();
                    *link = Some(open);
                    return Some(Ok(session));
                }
                Ok(open) => {
                    reached = true;
                    open.session.close();
                }
                Err(e) => {
                    if let Some(log) = &self.log {
                        log(&format!("share search: {} not reached: {e}", server.name));
                    }
                }
            }
        }
        if reached {
            None
        } else {
            Some(Err(anyhow!("No paired server could be reached")))
        }
    }

    /// The server in use, by name.
    pub fn server_name(&self) -> Option<String> {
        lock(&self.link).as_ref().map(|l| l.session.server_name())
    }
}

impl SearchTuner for ShareSearchTuner {
    fn tune(&self, satellite: &Satellite, carrier: &Transponder) -> Option<Result<()>> {
        let session = match self.link_for(satellite.orbital_tenths)? {
            Ok(session) => session,
            Err(e) => return Some(Err(e)),
        };
        let target = TuneTarget {
            orbital: satellite.orbital_tenths,
            frequency_mhz: carrier.frequency_mhz,
            symbol_rate_ksps: carrier.symbol_rate_ksps,
            polarisation: carrier.polarisation.to_ascii_uppercase(),
            sid: 0,
            pmt: 0,
            scrambled: false,
        };
        *lock(&self.feeder) = None;
        let reply = session.watch_tune(&target, ANSWER_WITHIN, None);
        *lock(&self.tuned_at) = Instant::now();
        if reply.failure != ShareFailure::None {
            let by = if reply.by.is_empty() { String::new() } else { format!(", in use by {}", reply.by) };
            return Some(Err(anyhow!("{}: {}{by}", session.server_name(), reply.failure)));
        }
        Some(Ok(()))
    }

    /// The first status the server sends after the tune; it sends one a second.
    fn status(&self, within: Duration) -> Result<TunerStatus> {
        let until = Instant::now() + within;
        loop {
            let (open, heard) = match lock(&self.link).as_ref() {
                Some(link) => (link.session.is_open(), link.status.clone()),
                None => (false, Arc::default()),
            };
            if !open {
                bail!("The connection to the paired server closed");
            }
            let since = *lock(&self.tuned_at);
            if let Some((status, _)) = lock(&heard).as_ref().filter(|(_, at)| *at >= since) {
                return Ok(TunerStatus {
                    locked: status.locked,
                    fec_locked: status.locked,
                    snr_x100: (status.snr * 100.0).round() as i32,
                    symbol_rate_hz: status.symbol_rate,
                    ..TunerStatus::default()
                });
            }
            if Instant::now() >= until {
                return Ok(TunerStatus::default());
            }
            std::thread::sleep(POLL);
        }
    }

    fn stream(&self) -> Result<Reader> {
        let (reader, feeder) = Reader::fed(READER_CAPACITY);
        *lock(&self.feeder) = Some(feeder);
        Ok(reader)
    }

    /// The server's own receiver finds the rate itself.
    fn acquires_blind(&self) -> bool {
        true
    }

    fn release(&self) {
        *lock(&self.feeder) = None;
        if let Some(link) = lock(&self.link).take() {
            link.session.stop();
            link.session.close();
        }
    }
}

impl Drop for ShareSearchTuner {
    fn drop(&mut self) {
        if let Some(link) = lock(&self.link).take() {
            link.session.close();
        }
    }
}
