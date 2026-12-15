//! A SAT>IP server as a search tuner: one session, moved from carrier to carrier with PLAY.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{anyhow, bail, Result};

use super::sat_ip::{SatIpSession, SatIpSink, SatIpTune};
use super::sat_ip_receivers::{SatIpProfile, SatIpStore};
use super::{lock, Log};
use crate::catalog::{Satellite, Transponder};
use crate::daemon::loopback::{Feeder, Reader};
use crate::daemon::search_tuner::SearchTuner;
use crate::daemon::status::TunerStatus;

const READER_CAPACITY: usize = 32_768;

/// An "auto" server tries DVB-S after this long without a lock on DVB-S2.
const DVBS_AFTER: Duration = Duration::from_secs(3);

const POLL: Duration = Duration::from_millis(100);

struct Tuned {
    session: Arc<SatIpSession>,
    profile: SatIpProfile,
    tune: SatIpTune,
    at: Instant,
    tried_dvbs: bool,
}

pub struct SatIpSearchTuner {
    store: Arc<SatIpStore>,
    log: Option<Log>,
    tuned: Mutex<Option<Tuned>>,
    feeder: Arc<Mutex<Option<Feeder>>>,
}

impl SatIpSearchTuner {
    pub fn new(store: Arc<SatIpStore>, log: Option<Log>) -> Self {
        Self { store, log, tuned: Mutex::new(None), feeder: Arc::default() }
    }

    /// Whether any enabled server has an input for this satellite.
    pub fn reaches(&self, satellite: &Satellite) -> bool {
        self.store.profiles().iter().any(|p| p.enabled && p.sources.contains_key(&satellite.orbital_tenths))
    }

    /// The server in use, by name.
    pub fn server_name(&self) -> Option<String> {
        lock(&self.tuned).as_ref().map(|t| t.profile.name.clone())
    }

    fn say(&self, line: &str) {
        if let Some(log) = &self.log {
            log(line);
        }
    }

    fn sink(&self) -> SatIpSink {
        let feeder = self.feeder.clone();
        Arc::new(move |bytes: &[u8]| {
            if let Some(feeder) = lock(&feeder).as_ref() {
                feeder.feed(bytes);
            }
        })
    }

    fn close(&self) {
        let old = lock(&self.tuned).take();
        if let Some(old) = old {
            old.session.dispose();
        }
    }

    fn open(&self, satellite: &Satellite, carrier: &Transponder) -> Result<()> {
        let profiles = self.store.profiles();
        let mut last = None;
        for profile in profiles.iter().filter(|p| p.enabled) {
            let Some(&input) = profile.sources.get(&satellite.orbital_tenths) else { continue };
            let tune = tune_for(profile, input, carrier);
            let session = SatIpSession::new(self.sink());
            match session.reserve(&profile.host, profile.port, &tune, None) {
                Ok(()) => {
                    *lock(&self.tuned) =
                        Some(Tuned { session, profile: profile.clone(), tune, at: Instant::now(), tried_dvbs: false });
                    return Ok(());
                }
                Err(e) => {
                    self.say(&format!("SAT>IP {}: {e}", profile.name));
                    last = Some(e);
                }
            }
        }
        Err(last.unwrap_or_else(|| anyhow!("No SAT>IP server has this satellite")))
    }

    /// Retries an "auto" server with DVB-S once.
    fn try_dvbs(&self) {
        let mut guard = lock(&self.tuned);
        let Some(tuned) = guard.as_mut() else { return };
        if tuned.tried_dvbs || tuned.profile.delivery != "auto" || tuned.at.elapsed() < DVBS_AFTER {
            return;
        }
        tuned.tried_dvbs = true;
        let tune = SatIpTune { delivery: "dvbs".into(), ..tuned.tune.clone() };
        if let Err(e) = tuned.session.retune(&tune) {
            self.say(&format!("SAT>IP {}: DVB-S retune failed: {e}", tuned.profile.name));
            return;
        }
        tuned.tune = tune;
    }
}

/// The server's tuning for a carrier on one of its inputs; "auto" starts with DVB-S2.
fn tune_for(profile: &SatIpProfile, input: i32, carrier: &Transponder) -> SatIpTune {
    let delivery = if profile.delivery == "dvbs" { "dvbs" } else { "dvbs2" };
    SatIpTune {
        delivery: delivery.into(),
        ..SatIpTune::new(carrier.frequency_mhz as i32, carrier.symbol_rate_ksps as i32, carrier.polarisation, input)
    }
}

impl SearchTuner for SatIpSearchTuner {
    fn tune(&self, satellite: &Satellite, carrier: &Transponder) -> Option<Result<()>> {
        if !self.reaches(satellite) {
            return None;
        }
        if carrier.symbol_rate_ksps == 0 {
            return Some(Err(anyhow!("SAT>IP needs a symbol rate")));
        }
        *lock(&self.feeder) = None;
        let moved = {
            let mut guard = lock(&self.tuned);
            match guard.as_mut() {
                Some(tuned) if tuned.session.is_open() && tuned.profile.sources.contains_key(&satellite.orbital_tenths) => {
                    let input = tuned.profile.sources[&satellite.orbital_tenths];
                    let tune = tune_for(&tuned.profile, input, carrier);
                    match tuned.session.retune(&tune) {
                        Ok(()) => {
                            tuned.tune = tune;
                            tuned.at = Instant::now();
                            tuned.tried_dvbs = false;
                            true
                        }
                        Err(e) => {
                            self.say(&format!("SAT>IP {}: retune failed: {e}", tuned.profile.name));
                            false
                        }
                    }
                }
                _ => false,
            }
        };
        if moved {
            return Some(Ok(()));
        }
        self.close();
        Some(self.open(satellite, carrier))
    }

    /// Returns at the first report made after the tune; quality 0-15 stands in for the SNR in dB.
    fn status(&self, within: Duration) -> Result<TunerStatus> {
        let until = Instant::now() + within;
        loop {
            let session = lock(&self.tuned).as_ref().map(|t| t.session.clone());
            let Some(session) = session else { bail!("No SAT>IP session") };
            if !session.is_open() {
                bail!("The SAT>IP session closed");
            }
            let locked = match session.signal() {
                Some(signal) => Some((signal.locked, i32::from(signal.quality) * 100)),
                // A server without reports: packets mean a lock.
                None if !session.reports() && session.sending() => Some((true, 0)),
                None => None,
            };
            if let Some((locked, snr_x100)) = locked {
                if !locked {
                    self.try_dvbs();
                }
                return Ok(TunerStatus { locked, fec_locked: locked, snr_x100, ..TunerStatus::default() });
            }
            if Instant::now() >= until {
                self.try_dvbs();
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

    fn acquires_blind(&self) -> bool {
        false
    }

    fn level(&self) -> Option<u8> {
        lock(&self.tuned).as_ref().and_then(|t| t.session.signal()).map(|s| s.level)
    }

    fn release(&self) {
        *lock(&self.feeder) = None;
        self.close();
    }
}

impl Drop for SatIpSearchTuner {
    fn drop(&mut self) {
        self.close();
    }
}
