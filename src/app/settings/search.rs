//! Channel search page: transponder by transponder, a single typed transponder, or a blind band sweep.
//! Nothing is written until the user keeps the result, so a search finding less cannot replace the list
//! just by finishing.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use alptra_engine::catalog::scan_merge::{ScanChannelRow, ScanMergeReport, ShownListEntry, ShownListReport};
use alptra_engine::catalog::writer::CatalogWriter;
use alptra_engine::catalog::{ChannelCatalog, Satellite, Transponder};
use alptra_engine::daemon::scan::{self as psi, ServiceScan, ServiceScanner};
use alptra_engine::daemon::{SearchTuner, TunerStatus};
use futures::StreamExt;
use gpui::{div, prelude::*, px, AnyElement, Context, FontWeight, Window};

use super::widgets::{self, ComboItem, Severity};
use super::{SettingsView, NO_SATELLITE_YET};
use crate::app::ui::{self, icon};
use crate::i18n::{f, t};
use crate::theme::Palette;

// --- the search itself ---

/// Progress of one carrier.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SearchStage {
    Waiting,
    Tuning,
    Reading,
    Done,
    NoSignal,
    /// No oscillator maps this carrier into the L-band window.
    Unreachable,
    Failed,
}

/// One carrier of a search and what was found on it.
#[derive(Clone, Debug)]
pub struct SearchRow {
    pub carrier: Transponder,
    pub stage: SearchStage,
    pub snr_db: f64,
    pub services: usize,
    pub radio: usize,
    pub scrambled: usize,
    /// A carrier announced by the network but missing from the database.
    pub from_network: bool,
    /// A carrier found by the blind search but missing from the database.
    pub from_sweep: bool,
    /// Kept with the carrier: a network-announced one has no row number until the result is kept.
    pub channels: Vec<ScanChannelRow>,
}

impl SearchRow {
    fn new(carrier: Transponder) -> Self {
        Self {
            carrier,
            stage: SearchStage::Waiting,
            snr_db: 0.,
            services: 0,
            radio: 0,
            scrambled: 0,
            from_network: false,
            from_sweep: false,
            channels: Vec::new(),
        }
    }

    pub fn title(&self) -> String {
        format!(
            "{} MHz {}  ·  {} ksps",
            self.carrier.frequency_mhz, self.carrier.polarisation, self.carrier.symbol_rate_ksps
        )
    }
}

/// A band range swept at one or both polarisations, without a carrier list.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BlindRange {
    pub from_mhz: u32,
    pub to_mhz: u32,
    pub polarisations: Vec<char>,
}

impl BlindRange {
    /// The demodulator searches a few MHz either side, so steps this far apart miss nothing.
    pub const STEP_MHZ: u32 = 10;
    /// A universal LNB's band.
    pub const BAND_FROM_MHZ: u32 = 10_700;
    pub const BAND_TO_MHZ: u32 = 12_750;

    /// Empty steps: roughly the sweep's cost before any carrier is found.
    pub fn steps(&self) -> usize {
        self.polarisations.len() * ((self.to_mhz.saturating_sub(self.from_mhz) / Self::STEP_MHZ) + 1) as usize
    }

    /// From the page's bounds in either order, clamped to the band; 0 both polarisations, 1 V, 2 H.
    pub fn from_bounds(from: u32, to: u32, polarisations: usize) -> Self {
        let clamp = |v: u32| v.clamp(Self::BAND_FROM_MHZ, Self::BAND_TO_MHZ);
        Self {
            from_mhz: clamp(from.min(to)),
            to_mhz: clamp(from.max(to)),
            polarisations: match polarisations {
                1 => vec!['V'],
                2 => vec!['H'],
                _ => vec!['V', 'H'],
            },
        }
    }
}

/// The whole search result, ready to merge or discard.
#[derive(Clone, Debug, Default)]
pub struct SearchOutcome {
    pub rows: Vec<SearchRow>,
    pub added_carriers: Vec<Transponder>,
    pub network_name: String,
    /// Blind search progress while sweeping.
    pub sweeping: Option<String>,
    pub sweep_steps: usize,
    pub sweep_done: usize,
    /// Carriers the blind search locked, new or known.
    pub sweep_found: usize,
}

impl SearchOutcome {
    fn channels(&self) -> impl Iterator<Item = &ScanChannelRow> {
        self.rows.iter().flat_map(|row| row.channels.iter())
    }

    pub fn total(&self) -> usize {
        self.channels().count()
    }

    pub fn television(&self) -> usize {
        self.channels().filter(|c| c.service_type != 2).count()
    }

    pub fn radios(&self) -> usize {
        self.channels().filter(|c| c.service_type == 2).count()
    }
}

/// How long a carrier is read: PAT and SDT repeat several times a second.
const READ_FOR: Duration = Duration::from_secs(4);
/// The first carrier when the network's list is wanted: one NIT section takes about ten seconds to come round.
const READ_FOR_NETWORK: Duration = Duration::from_secs(16);
const LOCK_WITHIN: Duration = Duration::from_secs(8);
/// Longer than for playback: the receiver is moving between carriers, and a late answer is worth waiting for.
const STATUS_WITHIN: Duration = Duration::from_secs(2);
/// Time the stream gets to start after the filter is lifted.
const STREAM_STARTS_WITHIN: Duration = Duration::from_secs(6);
/// A blind acquisition takes the daemon up to about four seconds.
const SWEEP_LOCK_WITHIN: Duration = Duration::from_secs(6);
/// A tuner given the right symbol rate locks well within this.
const PROBE_LOCK_WITHIN: Duration = Duration::from_secs(3);
/// Symbol rates tried by a tuner that cannot find the rate itself, most common first.
const PROBE_RATES: [u32; 5] = [27_500, 30_000, 22_000, 45_000, 7_200];
/// Levels spread less than this say nothing about where the carriers are.
const LEVEL_SPREAD: u8 = 16;

// The page's estimates use the same timeouts as the search.
pub const ESTIMATED_CARRIER_SECONDS: u32 = 5;
pub const ESTIMATED_BLIND_STEP_SECONDS: u32 = 4;
pub const ESTIMATED_NETWORK_EXTRA_SECONDS: u32 = (READ_FOR_NETWORK.as_secs() - READ_FOR.as_secs()) as u32;

/// Why a run ended early.
#[derive(Debug)]
pub enum Stop {
    /// Paused by the user; the cursors are kept.
    Cancelled,
    Failed(String),
}

/// What a run should do; kept so a paused search can resume.
#[derive(Clone, Debug)]
pub struct SearchRequest {
    pub satellite: Satellite,
    pub carriers: Vec<Transponder>,
    pub follow_network: bool,
    pub blind: Option<BlindRange>,
    /// The satellite's carriers, so one found again by the sweep keeps its row.
    pub known: Vec<Transponder>,
}

/// A channel search: tune each carrier, wait for lock, read the mirror for a few seconds and let the scanner
/// assemble the tables. A paused search keeps this; its cursors let the next run resume.
pub struct ChannelSearch {
    satellite: Satellite,
    pub outcome: SearchOutcome,
    seeded: bool,
    next_row: usize,
    sweep_complete: bool,
    sweep_polarisation: usize,
    sweep_frequency: u32,
    /// Without blind acquisition: the level at each step of the first pass.
    probe_levels: Vec<(char, u32, Option<u8>)>,
    /// The steps tried again at the other rates, and the next one.
    probe_again: Option<Vec<(char, u32)>>,
    probe_next: usize,
    /// The network's carrier list was read, at the first lock of a sweep or from the first row.
    network_read: bool,
}

/// One try of a carrier at a given rate.
enum Probe {
    Locked(f64),
    Level(Option<u8>),
    Unreachable,
}

fn apart(a: u32, b: u32) -> u32 {
    a.abs_diff(b)
}

impl ChannelSearch {
    pub fn new(satellite: Satellite) -> Self {
        Self {
            satellite,
            outcome: SearchOutcome::default(),
            seeded: false,
            next_row: 0,
            sweep_complete: false,
            sweep_polarisation: 0,
            sweep_frequency: 0,
            probe_levels: Vec::new(),
            probe_again: None,
            probe_next: 0,
            network_read: false,
        }
    }

    fn check(stop: &AtomicBool) -> Result<(), Stop> {
        if stop.load(Ordering::SeqCst) {
            Err(Stop::Cancelled)
        } else {
            Ok(())
        }
    }

    /// Runs on its own thread; `report` is called on every change.
    pub fn run(
        &mut self,
        tuner: &dyn SearchTuner,
        request: &SearchRequest,
        stop: &AtomicBool,
        report: &mut dyn FnMut(&SearchOutcome),
    ) -> Result<(), Stop> {
        if !self.seeded {
            self.outcome.rows.extend(request.carriers.iter().cloned().map(SearchRow::new));
            self.seeded = true;
        }
        if let Some(blind) = &request.blind {
            if !self.sweep_complete {
                if tuner.acquires_blind() {
                    self.sweep(tuner, blind, &request.known, stop, report)?;
                } else {
                    self.probe_sweep(tuner, blind, request, stop, report)?;
                }
            }
        }
        log::info!(
            "search: {} carriers to look at, network list {}, satellite {}",
            self.outcome.rows.len(),
            if request.follow_network { "wanted" } else { "not wanted" },
            self.satellite.id
        );
        if self.outcome.rows.is_empty() {
            return Ok(());
        }
        report(&self.outcome);

        // An index, since the network may append carriers while the list is walked.
        while self.next_row < self.outcome.rows.len() {
            if stop.load(Ordering::SeqCst) {
                log::info!("search: paused before carrier {} of {}", self.next_row + 1, self.outcome.rows.len());
                return Err(Stop::Cancelled);
            }
            let index = self.next_row;
            // Read already by the sweep.
            if self.outcome.rows[index].stage == SearchStage::Done {
                self.next_row += 1;
                continue;
            }
            let want_network = request.follow_network && !self.network_read && index == 0;
            let title = self.outcome.rows[index].title();
            log::info!("search: carrier {} of {}, {title}", index + 1, self.outcome.rows.len());
            self.read_row(tuner, index, want_network, stop, report)?;
            self.next_row += 1;
        }
        Ok(())
    }

    fn read_row(
        &mut self,
        tuner: &dyn SearchTuner,
        index: usize,
        want_network: bool,
        stop: &AtomicBool,
        report: &mut dyn FnMut(&SearchOutcome),
    ) -> Result<(), Stop> {
        let title = self.outcome.rows[index].title();
        self.outcome.rows[index].stage = SearchStage::Tuning;
        report(&self.outcome);
        let Some(tuned) = tuner.tune(&self.satellite, &self.outcome.rows[index].carrier) else {
            self.outcome.rows[index].stage = SearchStage::Unreachable;
            log::info!("search: {title} is outside what this dish reaches");
            report(&self.outcome);
            return Ok(());
        };
        if let Err(e) = tuned {
            self.outcome.rows[index].stage = SearchStage::Failed;
            log::info!("search: {title} could not be tuned: {e}");
            report(&self.outcome);
            return Ok(());
        }
        let Some(locked) = wait_for_lock(tuner, stop, LOCK_WITHIN)? else {
            self.outcome.rows[index].stage = SearchStage::NoSignal;
            log::info!("search: {title} did not lock");
            report(&self.outcome);
            return Ok(());
        };
        self.outcome.rows[index].snr_db = locked.snr_db();
        self.outcome.rows[index].stage = SearchStage::Reading;
        report(&self.outcome);
        let scan = match read_carrier(tuner, if want_network { READ_FOR_NETWORK } else { READ_FOR }, stop) {
            Ok(scan) => scan,
            Err(Stop::Cancelled) => return Err(Stop::Cancelled),
            Err(Stop::Failed(e)) => {
                self.outcome.rows[index].stage = SearchStage::Failed;
                log::info!("search: {title} could not be read: {e}");
                report(&self.outcome);
                return Ok(());
            }
        };
        if self.outcome.rows[index].from_sweep {
            correct_from_network(&mut self.outcome.rows[index].carrier, &scan);
        }
        collect(&mut self.outcome.rows[index], &scan);
        if want_network {
            self.network_read = true;
            self.follow_network(&scan);
        }
        report(&self.outcome);
        Ok(())
    }

    /// Adds carriers announced by the network that the search lacks, at this dish's position.
    fn follow_network(&mut self, scan: &ServiceScan) {
        self.outcome.network_name = scan.network_name.clone();
        if scan.network_transponders.is_empty() {
            log::info!("search: the carrier announced no network list");
            return;
        }
        let wanted = self.satellite.orbital_tenths.unsigned_abs();
        for announced in &scan.network_transponders {
            if wanted != 0 && announced.orbital_tenths != 0 && apart(announced.orbital_tenths, wanted) > 5 {
                continue;
            }
            let known = self.outcome.rows.iter().any(|row| {
                row.carrier.frequency_mhz == announced.frequency_mhz
                    && row.carrier.polarisation == announced.polarisation
            });
            if known {
                continue;
            }
            // Position -1 until written: a row number is assigned only if the result is kept.
            let carrier = Transponder {
                satellite_id: self.satellite.id,
                position: -1,
                frequency_mhz: announced.frequency_mhz,
                symbol_rate_ksps: announced.symbol_rate_ksps,
                polarisation: announced.polarisation,
            };
            self.outcome.added_carriers.push(carrier.clone());
            self.outcome.rows.push(SearchRow { from_network: true, ..SearchRow::new(carrier) });
        }
        log::info!(
            "search: the network \"{}\" named {} carriers, {} of them new",
            scan.network_name,
            scan.network_transponders.len(),
            self.outcome.added_carriers.len()
        );
    }

    /// Sweeps the band one polarisation at a time, adding a row for every carrier that locks.
    fn sweep(
        &mut self,
        tuner: &dyn SearchTuner,
        range: &BlindRange,
        known: &[Transponder],
        stop: &AtomicBool,
        report: &mut dyn FnMut(&SearchOutcome),
    ) -> Result<(), Stop> {
        if self.outcome.sweep_steps == 0 {
            self.outcome.sweep_steps = range.steps();
            self.sweep_frequency = range.from_mhz;
            log::info!(
                "search: blind sweep {}-{} MHz {:?}, {} steps at most",
                range.from_mhz,
                range.to_mhz,
                range.polarisations,
                range.steps()
            );
        }
        while self.sweep_polarisation < range.polarisations.len() {
            let polarisation = range.polarisations[self.sweep_polarisation];
            while self.sweep_frequency <= range.to_mhz {
                Self::check(stop)?;
                let frequency = self.sweep_frequency;
                self.outcome.sweeping = Some(format!("{frequency} MHz {polarisation}"));
                report(&self.outcome);
                let mut next = frequency + BlindRange::STEP_MHZ;
                let probe = Transponder {
                    satellite_id: self.satellite.id,
                    position: -1,
                    frequency_mhz: frequency,
                    symbol_rate_ksps: 0,
                    polarisation,
                };
                if let Some(tuned) = tuner.tune(&self.satellite, &probe) {
                    let locked = match tuned {
                        Ok(()) => wait_for_lock(tuner, stop, SWEEP_LOCK_WITHIN)?,
                        Err(e) => {
                            log::info!("search: blind step {frequency} MHz {polarisation} failed: {e}");
                            None
                        }
                    };
                    if let Some(status) = locked.filter(|s| s.fec_locked && s.symbol_rate_hz > 0) {
                        let rate = (status.symbol_rate_hz as f64 / 1000.0).round() as u32;
                        self.found(frequency, rate, polarisation, status.snr_db(), known);
                        // A carrier occupies about 1.35x its symbol rate; the next one begins past it.
                        next = frequency + BlindRange::STEP_MHZ.max((rate as f64 * 1.35 / 1000.0).ceil() as u32);
                    }
                }
                let steps = ((next - frequency) / BlindRange::STEP_MHZ).max(1) as usize;
                self.outcome.sweep_done = self.outcome.sweep_steps.min(self.outcome.sweep_done + steps);
                self.sweep_frequency = next;
            }
            self.sweep_frequency = range.from_mhz;
            self.sweep_polarisation += 1;
        }
        self.outcome.sweeping = None;
        self.sweep_complete = true;
        log::info!("search: blind sweep locked {} carriers", self.outcome.sweep_found);
        report(&self.outcome);
        Ok(())
    }

    /// For a tuner without blind acquisition: one pass at the most common rate, reading the level on the way,
    /// then the other rates where the level stood out. The first lock reads the network's list when wanted,
    /// and the carriers it names are not probed.
    fn probe_sweep(
        &mut self,
        tuner: &dyn SearchTuner,
        range: &BlindRange,
        request: &SearchRequest,
        stop: &AtomicBool,
        report: &mut dyn FnMut(&SearchOutcome),
    ) -> Result<(), Stop> {
        let known = request.known.as_slice();
        let first_rate = PROBE_RATES[0];
        if self.outcome.sweep_steps == 0 {
            self.outcome.sweep_steps = range.steps();
            self.sweep_frequency = range.from_mhz;
            log::info!(
                "search: probe sweep {}-{} MHz {:?}, {} steps, then the other rates where the level rises",
                range.from_mhz,
                range.to_mhz,
                range.polarisations,
                range.steps()
            );
        }
        while self.sweep_polarisation < range.polarisations.len() {
            let polarisation = range.polarisations[self.sweep_polarisation];
            while self.sweep_frequency <= range.to_mhz {
                Self::check(stop)?;
                let frequency = self.sweep_frequency;
                self.outcome.sweeping = Some(format!("{frequency} MHz {polarisation}"));
                report(&self.outcome);
                let mut next = frequency + BlindRange::STEP_MHZ;
                if !self.listed_near(frequency, polarisation, first_rate) {
                    match self.probe(tuner, frequency, first_rate, polarisation, stop)? {
                        Probe::Locked(snr) => {
                            let at = self.outcome.rows.len();
                            self.found(frequency, first_rate, polarisation, snr, known);
                            next = frequency + BlindRange::STEP_MHZ.max((first_rate as f64 * 1.35 / 1000.0).ceil() as u32);
                            if request.follow_network && !self.network_read && at < self.outcome.rows.len() {
                                self.read_row(tuner, at, true, stop, report)?;
                            }
                        }
                        Probe::Level(level) => self.probe_levels.push((polarisation, frequency, level)),
                        Probe::Unreachable => {}
                    }
                }
                let steps = ((next - frequency) / BlindRange::STEP_MHZ).max(1) as usize;
                self.outcome.sweep_done = self.outcome.sweep_steps.min(self.outcome.sweep_done + steps);
                self.sweep_frequency = next;
            }
            self.sweep_frequency = range.from_mhz;
            self.sweep_polarisation += 1;
        }
        let again = self.probe_again.get_or_insert_with(|| probe_candidates(&self.probe_levels)).clone();
        if self.probe_next == 0 {
            self.outcome.sweep_steps = self.outcome.sweep_done + again.len();
            log::info!("search: {} steps tried again at the other rates", again.len());
        }
        while self.probe_next < again.len() {
            Self::check(stop)?;
            let (polarisation, frequency) = again[self.probe_next];
            self.outcome.sweeping = Some(format!("{frequency} MHz {polarisation}"));
            report(&self.outcome);
            if !self.listed_near(frequency, polarisation, first_rate) {
                for &rate in &PROBE_RATES[1..] {
                    if let Probe::Locked(snr) = self.probe(tuner, frequency, rate, polarisation, stop)? {
                        self.found(frequency, rate, polarisation, snr, known);
                        break;
                    }
                }
            }
            self.outcome.sweep_done = self.outcome.sweep_steps.min(self.outcome.sweep_done + 1);
            self.probe_next += 1;
        }
        self.outcome.sweeping = None;
        self.sweep_complete = true;
        log::info!("search: probe sweep locked {} carriers", self.outcome.sweep_found);
        report(&self.outcome);
        Ok(())
    }

    fn probe(
        &self,
        tuner: &dyn SearchTuner,
        frequency: u32,
        rate: u32,
        polarisation: char,
        stop: &AtomicBool,
    ) -> Result<Probe, Stop> {
        let carrier = Transponder {
            satellite_id: self.satellite.id,
            position: -1,
            frequency_mhz: frequency,
            symbol_rate_ksps: rate,
            polarisation,
        };
        match tuner.tune(&self.satellite, &carrier) {
            None => return Ok(Probe::Unreachable),
            Some(Err(e)) => {
                log::info!("search: probe {frequency} MHz {polarisation} {rate} ksps failed: {e}");
                return Ok(Probe::Level(None));
            }
            Some(Ok(())) => {}
        }
        Ok(match wait_for_lock(tuner, stop, PROBE_LOCK_WITHIN)? {
            Some(status) => Probe::Locked(status.snr_db()),
            None => Probe::Level(tuner.level()),
        })
    }

    fn listed_near(&self, frequency: u32, polarisation: char, rate: u32) -> bool {
        let near = (BlindRange::STEP_MHZ / 2 + 1).max(rate / 2000);
        self.outcome
            .rows
            .iter()
            .any(|row| row.carrier.polarisation == polarisation && apart(row.carrier.frequency_mhz, frequency) <= near)
    }

    /// A blind lock: skipped if a listed carrier is nearby; matched to the satellite's own carrier if it has one.
    fn found(&mut self, frequency: u32, rate: u32, polarisation: char, snr: f64, known: &[Transponder]) {
        let near = (BlindRange::STEP_MHZ / 2 + 1).max(rate / 2000);
        if self.listed_near(frequency, polarisation, rate) {
            log::info!("search: blind {frequency} MHz {polarisation} is a carrier already listed");
            return;
        }
        self.outcome.sweep_found += 1;
        let same = known
            .iter()
            .filter(|c| c.polarisation == polarisation && apart(c.frequency_mhz, frequency) <= near)
            .min_by_key(|c| apart(c.frequency_mhz, frequency))
            .cloned();
        let new = same.is_none();
        log::info!(
            "search: blind lock at {frequency} MHz {polarisation}, {rate} ksps, SNR {snr:.1} dB{}",
            same.as_ref().map_or(", new".to_owned(), |c| format!(", the satellite's {} MHz", c.frequency_mhz))
        );
        let carrier = same.unwrap_or(Transponder {
            satellite_id: self.satellite.id,
            position: -1,
            frequency_mhz: frequency,
            symbol_rate_ksps: rate,
            polarisation,
        });
        self.outcome.rows.push(SearchRow { from_sweep: new, ..SearchRow::new(carrier) });
    }
}

/// The steps worth the other rates, by polarisation: those whose level stood out, or all of them when the
/// level did not vary or was not reported.
fn probe_candidates(levels: &[(char, u32, Option<u8>)]) -> Vec<(char, u32)> {
    let mut out = Vec::new();
    let mut polarisations: Vec<char> = levels.iter().map(|l| l.0).collect();
    polarisations.dedup();
    for polarisation in polarisations {
        let steps: Vec<_> = levels.iter().filter(|l| l.0 == polarisation).collect();
        let read: Vec<u8> = steps.iter().filter_map(|l| l.2).collect();
        let (low, high) = (read.iter().copied().min().unwrap_or(0), read.iter().copied().max().unwrap_or(0));
        let usable = read.len() * 2 >= steps.len() && high - low >= LEVEL_SPREAD;
        let threshold = low + (high - low) / 3;
        out.extend(
            steps
                .iter()
                .filter(|l| !usable || l.2.is_some_and(|level| level >= threshold))
                .map(|l| (l.0, l.1)),
        );
    }
    out
}

/// A swept carrier takes the frequency and rate its own network gives it, when they are close.
fn correct_from_network(carrier: &mut Transponder, scan: &ServiceScan) {
    let announced = scan
        .network_transponders
        .iter()
        .filter(|t| t.polarisation == carrier.polarisation && apart(t.frequency_mhz, carrier.frequency_mhz) <= 6)
        .min_by_key(|t| apart(t.frequency_mhz, carrier.frequency_mhz));
    if let Some(t) = announced {
        if t.symbol_rate_ksps > 0 {
            carrier.frequency_mhz = t.frequency_mhz;
            carrier.symbol_rate_ksps = t.symbol_rate_ksps;
        }
    }
}

/// Takes the services this carrier's PAT named; one seen only in an SDT belongs to another multiplex.
fn collect(row: &mut SearchRow, scan: &ServiceScan) {
    for service in scan.on_this_carrier() {
        // Neither video nor audio: a data stream.
        if !service.has_video && !service.has_audio {
            continue;
        }
        // Stamped when the result is kept: a network-announced carrier has no row number yet.
        row.channels.push(ScanChannelRow::from_scanned(row.carrier.position, service));
        row.services += 1;
        if service.is_radio() {
            row.radio += 1;
        }
        if service.scrambled {
            row.scrambled += 1;
        }
    }
    row.stage = SearchStage::Done;
    log::info!(
        "search: {} gave {} services ({} radio, {} scrambled), SNR {:.1} dB",
        row.title(),
        row.services,
        row.radio,
        row.scrambled,
        row.snr_db
    );
    for service in scan.on_this_carrier().filter(|s| s.has_video || s.has_audio) {
        let scrambled = if service.scrambled {
            format!(
                "  scrambled by {}",
                psi::ca_system_name(service.ca_system_id)
                    .map(str::to_owned)
                    .unwrap_or_else(|| format!("0x{:04X}", service.ca_system_id))
            )
        } else {
            "  free".to_owned()
        };
        log::info!("search:   {:04X} {}{scrambled}", service.service_id, service.name);
    }
}

/// Polls status until the carrier locks; None if it does not in time.
fn wait_for_lock(tuner: &dyn SearchTuner, stop: &AtomicBool, within: Duration) -> Result<Option<TunerStatus>, Stop> {
    let until = Instant::now() + within;
    while Instant::now() < until {
        ChannelSearch::check(stop)?;
        match tuner.status(STATUS_WITHIN) {
            // The carrier, not a service: a search has nothing selected.
            Ok(status) if status.locked => return Ok(Some(status)),
            Ok(_) => {}
            // A missed or late reply is not a failed lock; the next poll decides.
            Err(e) => log::info!("search: status not read: {e}"),
        }
        for _ in 0..5 {
            ChannelSearch::check(stop)?;
            std::thread::sleep(Duration::from_millis(50));
        }
    }
    Ok(None)
}

/// Reads the carrier's whole stream for a while; the window is counted from the first datagram, not from the
/// tune.
fn read_carrier(tuner: &dyn SearchTuner, window: Duration, stop: &AtomicBool) -> Result<ServiceScan, Stop> {
    let mut scanner = ServiceScanner::new();
    let reader = tuner.stream().map_err(|e| Stop::Failed(format!("stream: {e}")))?;
    let deadline = Instant::now() + window + STREAM_STARTS_WITHIN;
    let mut first: Option<Instant> = None;
    let mut packets = 0u64;
    while Instant::now() < deadline {
        ChannelSearch::check(stop)?;
        let Some(datagram) = reader.receive(Duration::from_millis(100)) else { continue };
        let started = *first.get_or_insert_with(Instant::now);
        packets += 1;
        scanner.feed(&datagram);
        if started.elapsed() >= window {
            break;
        }
    }
    reader.close();
    if packets == 0 {
        log::info!("search: nothing arrived from the carrier");
    }
    log::info!(
        "search: {} packets read, {} out of sync, {} services seen",
        scanner.result.packet_count,
        scanner.result.sync_errors,
        scanner.result.services.len()
    );
    Ok(scanner.result)
}

/// The on-screen list by service, read as the window reads it, so the numbers shown match the list.
fn shown_numbers(satellite_id: i32) -> HashMap<u16, i32> {
    let read = ChannelCatalog::open(None).and_then(|catalog| catalog.channels());
    match read {
        Ok(channels) => {
            let mut numbers = HashMap::new();
            for channel in channels.into_iter().filter(|c| c.satellite_id == satellite_id) {
                numbers.entry(channel.service_id).or_insert(channel.number);
            }
            numbers
        }
        Err(e) => {
            log::info!("search: the list on screen could not be read: {e}");
            HashMap::new()
        }
    }
}

// --- page ---

/// What is searched: the satellite's carriers, one typed carrier, or a blind band sweep.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SearchKind {
    Known,
    One,
    Blind,
}

/// A channel the search found, and whether to write it; ticked initially.
#[derive(Clone, Debug)]
pub struct Pick {
    /// The carrier's index in the result rows.
    pub row: usize,
    pub channel: ScanChannelRow,
    pub chosen: bool,
    /// Its existing number in the on-screen list.
    pub listed_at: Option<i32>,
}

enum Progress {
    Report(SearchOutcome),
    Done(Box<ChannelSearch>, Result<(), Stop>, HashMap<u16, i32>),
}

pub struct SearchState {
    dishes: Option<Vec<Satellite>>,
    carriers: HashMap<i32, Vec<Transponder>>,
    read_failed: bool,
    /// The satellite chosen on this page; otherwise the first.
    dish_id: i32,
    kind: SearchKind,
    one_mhz: u32,
    one_ksps: u32,
    one_polarisation: char,
    blind_from_mhz: u32,
    blind_to_mhz: u32,
    /// 0 both polarisations, 1 vertical, 2 horizontal.
    blind_polarisations: usize,
    network: bool,
    free_only: bool,
    /// 0 television and radio, 1 television only, 2 radio only.
    services: usize,
    /// Kept between runs so a paused search resumes where it stopped.
    search: Option<Box<ChannelSearch>>,
    request: Option<SearchRequest>,
    /// Set while a search runs; setting it pauses the search.
    running: Option<Arc<AtomicBool>>,
    /// Requested from the window, not yet granted.
    asking: bool,
    live: Option<SearchOutcome>,
    result: Option<SearchOutcome>,
    picks: Vec<Pick>,
    paused: bool,
    notice: Option<String>,
    readd_listed: bool,
    keeping: bool,
    serial: u64,
}

impl Default for SearchState {
    fn default() -> Self {
        Self {
            dishes: None,
            carriers: HashMap::new(),
            read_failed: false,
            dish_id: -1,
            kind: SearchKind::Known,
            one_mhz: 11_000,
            one_ksps: 27_500,
            one_polarisation: 'V',
            blind_from_mhz: BlindRange::BAND_FROM_MHZ,
            blind_to_mhz: BlindRange::BAND_TO_MHZ,
            blind_polarisations: 0,
            network: false,
            free_only: false,
            services: 0,
            search: None,
            request: None,
            running: None,
            asking: false,
            live: None,
            result: None,
            picks: Vec::new(),
            paused: false,
            notice: None,
            readd_listed: false,
            keeping: false,
            serial: 0,
        }
    }
}

/// One decimal, with the comma Turkish and German use.
fn decimal(value: f64) -> String {
    let text = format!("{value:.1}");
    if crate::i18n::language() == crate::i18n::ENGLISH {
        text
    } else {
        text.replace('.', ",")
    }
}

/// The satellite's name and orbital position.
pub fn dish_name(dish: &Satellite) -> String {
    let name = if dish.name.is_empty() { f("Satellite {0}", &[&dish.id]) } else { dish.name.clone() };
    if dish.orbital_tenths == 0 {
        return name;
    }
    let side = if dish.orbital_tenths < 0 { "W" } else { "E" };
    format!("{name}  {}°{side}", decimal(dish.orbital_degrees().abs()))
}

/// What a channel is, in the list's terms: service type and whether a card is needed.
pub fn channel_detail(channel: &ScanChannelRow) -> String {
    let kind = match channel.service_type {
        0x02 => t("Radio").to_owned(),
        0x19 | 0x11 => "HD".to_owned(),
        0x16 => "SD".to_owned(),
        _ if channel.has_video => t("Television").to_owned(),
        _ => t("Radio").to_owned(),
    };
    if !channel.scrambled {
        return kind;
    }
    let system = psi::ca_system_name(channel.ca_system_id).map(|s| format!(" ({s})")).unwrap_or_default();
    format!("{kind}  ·  {}{system}", t("scrambled"))
}

fn carrier_state(row: &SearchRow) -> String {
    match row.stage {
        SearchStage::Waiting => t("Waiting").to_owned(),
        SearchStage::Tuning => t("Tuning").to_owned(),
        SearchStage::Reading => f("Reading, SNR {0} dB", &[&decimal(row.snr_db)]),
        SearchStage::NoSignal => t("No signal on this carrier").to_owned(),
        SearchStage::Unreachable => t("outside what this dish can reach").to_owned(),
        SearchStage::Failed => t("This carrier could not be read").to_owned(),
        SearchStage::Done => format!(
            "{}  ·  {}  ·  {}",
            f("SNR {0} dB", &[&decimal(row.snr_db)]),
            f("{0} radio", &[&row.radio]),
            f("{0} scrambled", &[&row.scrambled])
        ),
    }
}

fn carrier_title(row: &SearchRow) -> String {
    let source = if row.from_network {
        format!("  ·  {}", t("from the network"))
    } else if row.from_sweep {
        format!("  ·  {}", t("found by the blind search"))
    } else {
        String::new()
    };
    row.title() + &source
}

/// Channels offered from a result: those excluded by the options are not offered, though seen.
pub fn build_picks(outcome: &SearchOutcome, free_only: bool, services: usize, listed: &HashMap<u16, i32>) -> Vec<Pick> {
    let mut picks = Vec::new();
    for (index, row) in outcome.rows.iter().enumerate() {
        for channel in &row.channels {
            let radio = channel.service_type == 0x02 || !channel.has_video;
            if (free_only && channel.scrambled) || (services == 1 && radio) || (services == 2 && !radio) {
                continue;
            }
            picks.push(Pick {
                row: index,
                channel: channel.clone(),
                chosen: true,
                listed_at: listed.get(&channel.service_id).copied(),
            });
        }
    }
    picks
}

/// Estimated seconds, and how many known carriers lie in the blind range.
pub fn estimate_seconds(
    kind: SearchKind,
    known: &[Transponder],
    network: bool,
    one: (u32, char),
    blind: &BlindRange,
) -> (u32, usize) {
    let known_count = known.len() as u32;
    let network_extra = if network { ESTIMATED_NETWORK_EXTRA_SECONDS } else { 0 };
    let blind_carriers = known
        .iter()
        .filter(|c| {
            c.frequency_mhz >= blind.from_mhz
                && c.frequency_mhz <= blind.to_mhz
                && blind.polarisations.contains(&c.polarisation)
        })
        .count();
    let one_known = known.iter().any(|c| c.frequency_mhz == one.0 && c.polarisation == one.1);
    let network_carriers = match kind {
        SearchKind::Known => known_count,
        SearchKind::One => known_count + u32::from(!one_known),
        // The network describes the whole satellite, even when the sweep was limited.
        SearchKind::Blind => known_count.max(blind_carriers as u32),
    };
    let seconds = match kind {
        SearchKind::Known => known_count * ESTIMATED_CARRIER_SECONDS + network_extra,
        SearchKind::One if network => network_carriers.max(1) * ESTIMATED_CARRIER_SECONDS + network_extra,
        SearchKind::One => ESTIMATED_CARRIER_SECONDS,
        SearchKind::Blind => {
            blind.steps() as u32 * ESTIMATED_BLIND_STEP_SECONDS
                + (if network { network_carriers } else { blind_carriers as u32 }) * ESTIMATED_CARRIER_SECONDS
                + network_extra
        }
    };
    (seconds, blind_carriers)
}

fn chosen_saying(picks: &[Pick]) -> String {
    let chosen = picks.iter().filter(|p| p.chosen).count();
    let listed = picks.iter().filter(|p| p.listed_at.is_some()).count();
    if listed == 0 {
        f("{0} of {1} ticked", &[&chosen, &picks.len()])
    } else {
        f("{0} of {1} ticked, {2} already in the list", &[&chosen, &picks.len(), &listed])
    }
}

/// Satellites with their carriers.
type Dishes = (Vec<Satellite>, HashMap<i32, Vec<Transponder>>);

impl SettingsView {
    /// Setup disables Continue while a search runs or a result is undecided.
    #[allow(dead_code)]
    pub fn search_in_progress(&self) -> bool {
        self.search.running.is_some() || self.search.asking
    }

    #[allow(dead_code)]
    pub fn search_result_pending(&self) -> bool {
        self.search.result.is_some()
    }

    pub(super) fn enter_search(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        self.read_dishes(cx);
    }

    fn read_dishes(&mut self, cx: &mut Context<Self>) {
        self.work(
            cx,
            || -> anyhow::Result<Dishes> {
                let catalog = CatalogWriter::open(None)?;
                let dishes = catalog.satellites()?;
                let mut carriers = HashMap::new();
                for dish in &dishes {
                    carriers.insert(dish.id, catalog.transponders(dish.id)?);
                }
                Ok((dishes, carriers))
            },
            |view, read, cx| {
                match read {
                    Ok((dishes, carriers)) => {
                        view.search.dishes = Some(dishes);
                        view.search.carriers = carriers;
                        view.search.read_failed = false;
                    }
                    Err(e) => {
                        log::warn!("search: the satellites could not be read: {e}");
                        view.search.read_failed = true;
                    }
                }
                cx.notify();
            },
        );
    }

    /// Leaving the page pauses a running search; the receiver is returned when it stops.
    pub(super) fn leave_search(&mut self, _: &mut Context<Self>) {
        if let Some(stop) = &self.search.running {
            stop.store(true, Ordering::SeqCst);
        }
        self.search.notice = None;
    }

    fn search_satellite(&self) -> Option<Satellite> {
        let dishes = self.search.dishes.as_ref()?;
        dishes.iter().find(|d| d.id == self.search.dish_id).or_else(|| dishes.first()).cloned()
    }

    fn search_carriers(&self, satellite: &Satellite) -> Vec<Transponder> {
        self.search.carriers.get(&satellite.id).cloned().unwrap_or_default()
    }

    fn blind_range(&self) -> BlindRange {
        BlindRange::from_bounds(self.search.blind_from_mhz, self.search.blind_to_mhz, self.search.blind_polarisations)
    }

    // --- running ---

    fn start_search(&mut self, satellite: Satellite, carriers: Vec<Transponder>, cx: &mut Context<Self>) {
        let (searched, blind) = match self.search.kind {
            SearchKind::Known => (carriers.clone(), None),
            SearchKind::One => {
                let (mhz, ksps, polarisation) =
                    (self.search.one_mhz, self.search.one_ksps, self.search.one_polarisation);
                if mhz == 0 || ksps == 0 {
                    return;
                }
                // A carrier the satellite already has is searched as itself, so keeping it updates that row.
                let carrier = carriers
                    .iter()
                    .find(|c| c.frequency_mhz == mhz && c.polarisation == polarisation)
                    .cloned()
                    .unwrap_or(Transponder {
                        satellite_id: satellite.id,
                        position: -1,
                        frequency_mhz: mhz,
                        symbol_rate_ksps: ksps,
                        polarisation,
                    });
                log::info!(
                    "search: one carrier by hand, {mhz} MHz {polarisation} {ksps} ksps{}",
                    if carrier.position >= 0 {
                        format!(" (already row {})", carrier.position)
                    } else {
                        " (new)".to_owned()
                    }
                );
                (vec![carrier], None)
            }
            SearchKind::Blind => (Vec::new(), Some(self.blind_range())),
        };
        log::info!("search: asked for over {} carriers on satellite {}", searched.len(), satellite.id);
        self.search.search = None;
        self.search.result = None;
        self.search.picks.clear();
        self.search.paused = false;
        let known = if blind.is_some() { carriers } else { Vec::new() };
        self.search.request =
            Some(SearchRequest { satellite, carriers: searched, follow_network: self.search.network, blind, known });
        self.resume_search(cx);
    }

    /// Starts a new search or resumes a paused one from its cursors.
    fn resume_search(&mut self, cx: &mut Context<Self>) {
        if self.search.running.is_some() || self.search.asking || self.search.request.is_none() {
            return;
        }
        let Some(satellite) = self.search.request.as_ref().map(|r| r.satellite.clone()) else { return };
        self.search.asking = true;
        self.host_call(
            cx,
            move |app, cx| app.begin_search(&satellite, cx),
            |view, given, cx| view.search_granted(given, cx),
        );
    }

    fn search_granted(&mut self, given: Result<Arc<dyn SearchTuner>, String>, cx: &mut Context<Self>) {
        self.search.asking = false;
        let tuner = match given {
            Ok(tuner) => tuner,
            Err(refusal) => {
                log::info!("search: the receiver was refused: {refusal}");
                self.search.notice = Some(refusal);
                cx.notify();
                return;
            }
        };
        let Some(request) = self.search.request.clone() else {
            self.tell_host(cx, |app, cx| app.end_search(cx));
            return;
        };
        let mut search =
            self.search.search.take().unwrap_or_else(|| Box::new(ChannelSearch::new(request.satellite.clone())));
        let stop = Arc::new(AtomicBool::new(false));
        self.search.serial += 1;
        let serial = self.search.serial;
        self.search.running = Some(stop.clone());
        self.search.result = None;
        self.search.paused = false;
        self.search.live = Some(search.outcome.clone());
        cx.notify();

        let (tx, mut rx) = futures::channel::mpsc::unbounded::<Progress>();
        let satellite_id = request.satellite.id;
        let started = std::thread::Builder::new().name("channel-search".into()).spawn(move || {
            let reports = tx.clone();
            let ending = search.run(tuner.as_ref(), &request, &stop, &mut |outcome| {
                let _ = reports.unbounded_send(Progress::Report(outcome.clone()));
            });
            tuner.release();
            let listed = shown_numbers(satellite_id);
            let _ = tx.unbounded_send(Progress::Done(search, ending, listed));
        });
        if let Err(e) = started {
            log::warn!("search failed: {e}");
            self.search.running = None;
            self.search.live = None;
            self.search.request = None;
            self.search.notice = Some(t("The search could not be finished.").to_owned());
            self.tell_host(cx, |app, cx| app.end_search(cx));
            return;
        }
        // Detached, so the receiver is returned even if the page is gone by then.
        let host = self.host.clone();
        cx.spawn(async move |this, cx| {
            while let Some(progress) = rx.next().await {
                match progress {
                    Progress::Report(outcome) => {
                        let _ = this.update(cx, |view, cx| {
                            if view.search.serial == serial {
                                view.search.live = Some(outcome);
                                cx.notify();
                            }
                        });
                    }
                    Progress::Done(search, ending, listed) => {
                        let _ = host.update(cx, |app, cx| app.end_search(cx));
                        let _ = this.update(cx, |view, cx| view.search_done(serial, search, ending, listed, cx));
                        return;
                    }
                }
            }
            // The thread ended without reporting: the receiver is still returned.
            let _ = host.update(cx, |app, cx| app.end_search(cx));
        })
        .detach();
    }

    fn search_done(
        &mut self,
        serial: u64,
        search: Box<ChannelSearch>,
        ending: Result<(), Stop>,
        listed: HashMap<u16, i32>,
        cx: &mut Context<Self>,
    ) {
        if self.search.serial != serial {
            return;
        }
        self.search.running = None;
        self.search.live = None;
        match ending {
            Ok(()) => {
                self.set_result(search.outcome.clone(), &listed);
                self.search.notice = None;
                self.search.paused = false;
                self.search.search = None;
                self.search.request = None;
            }
            Err(Stop::Cancelled) => {
                // The search and its cursors are kept: saved now or resumed in place.
                log::info!("search: paused");
                self.set_result(search.outcome.clone(), &listed);
                self.search.paused = true;
                self.search.search = Some(search);
                self.search.notice = Some(
                    t("The search was paused. What it found so far can be kept now, or the search can continue.")
                        .to_owned(),
                );
            }
            Err(Stop::Failed(e)) => {
                log::warn!("search failed: {e}");
                self.search.notice = Some(t("The search could not be finished.").to_owned());
                self.search.search = None;
                self.search.request = None;
                self.search.paused = false;
            }
        }
        cx.notify();
    }

    fn set_result(&mut self, outcome: SearchOutcome, listed: &HashMap<u16, i32>) {
        self.search.picks = build_picks(&outcome, self.search.free_only, self.search.services, listed);
        // A single carrier with channels (e.g. one typed in) starts expanded; many stay collapsed.
        let with_channels: Vec<usize> =
            outcome.rows.iter().enumerate().filter(|(_, r)| !r.channels.is_empty()).map(|(i, _)| i).collect();
        if let [only] = with_channels.as_slice() {
            self.expanded.insert(format!("search-carrier-{only}").into());
        }
        self.search.result = Some(outcome);
    }

    fn reset_search(&mut self, keep_notice: bool, cx: &mut Context<Self>) {
        if let Some(stop) = &self.search.running {
            stop.store(true, Ordering::SeqCst);
        }
        self.search.serial += 1;
        self.search.running = None;
        self.search.live = None;
        self.search.search = None;
        self.search.request = None;
        self.search.paused = false;
        self.search.result = None;
        self.search.picks.clear();
        if !keep_notice {
            self.search.notice = None;
        }
        cx.notify();
    }

    /// Writes the ticked items: network-announced carriers first, since channels point at a carrier's row.
    fn keep_search(&mut self, satellite: Satellite, cx: &mut Context<Self>) {
        let Some(outcome) = self.search.result.clone() else { return };
        if self.search.keeping {
            return;
        }
        self.search.keeping = true;
        let picks = self.search.picks.clone();
        let readd: HashSet<u16> = if self.search.readd_listed {
            picks.iter().filter(|p| p.chosen && p.listed_at.is_some()).map(|p| p.channel.service_id).collect()
        } else {
            HashSet::new()
        };
        cx.notify();
        self.work(
            cx,
            move || keep_outcome(&satellite, &outcome, &picks, &readd),
            |view, kept, cx| {
                view.search.keeping = false;
                match kept {
                    Ok((report, shown)) => {
                        view.search.notice = Some(kept_saying(&report, &shown));
                        view.search.result = None;
                        view.search.search = None;
                        view.search.request = None;
                        view.search.paused = false;
                        view.search.picks.clear();
                        view.search.readd_listed = false;
                        view.tell_host(cx, |app, cx| app.channels_changed(cx));
                        view.read_dishes(cx);
                    }
                    Err(e) => {
                        log::warn!("search: the result could not be kept: {e}");
                        view.search.notice = Some(t("The search could not be finished.").to_owned());
                    }
                }
                cx.notify();
            },
        );
    }

    // --- drawing ---

    pub(super) fn render_search(
        &mut self,
        palette: &Palette,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let mut out = widgets::Cards::new(palette);
        if self.search.read_failed {
            out.push(widgets::note(t("The settings database could not be opened."), palette).into_any_element());
            return out.finish();
        }
        if self.search.dishes.is_none() {
            return out.finish();
        }
        let Some(satellite) = self.search_satellite() else {
            out.push(widgets::note(t(NO_SATELLITE_YET), palette).into_any_element());
            return out.finish();
        };
        let carriers = self.search_carriers(&satellite);
        let idle = self.search.running.is_none() && !self.search.asking && self.search.result.is_none();

        // With more than one satellite, the satellite to search is chosen here.
        let dishes = self.search.dishes.clone().unwrap_or_default();
        if dishes.len() > 1 && idle {
            let items: Vec<ComboItem> = dishes.iter().map(|d| ComboItem::new(dish_name(d))).collect();
            let selected = dishes.iter().position(|d| d.id == satellite.id);
            let ids: Vec<i32> = dishes.iter().map(|d| d.id).collect();
            let combo = widgets::combo(
                self,
                "search-dish",
                items,
                selected,
                260.,
                true,
                palette,
                cx,
                move |view, index, _, cx| {
                    view.search.dish_id = ids[index];
                    cx.notify();
                },
            );
            out.row(
                widgets::entry(
                    widgets::label(
                        t("Satellite"),
                        t("The satellite searched. What it finds joins the channel list beside the other satellites' channels."),
                        palette,
                    ),
                    combo,
                    palette,
                )
                .into_any_element(),
            );
        }
        out.push(
            widgets::note(
                format!(
                    "{} {}",
                    f("Searching {0}.", &[&dish_name(&satellite)]),
                    t("Nothing is written until you choose to keep the result, so a search that finds less than the list already has cannot replace it by accident.")
                ),
                palette,
            )
            .into_any_element(),
        );
        if let Some(notice) = self.search.notice.clone() {
            out.push(
                div()
                    .relative()
                    .child(widgets::info_bar(Severity::Informational, None, notice, palette).pr(px(44.)))
                    .child(div().absolute().top(px(10.)).right(px(8.)).child(widgets::icon_button(
                        "search-notice-close",
                        "x",
                        t("Close"),
                        true,
                        palette,
                        cx,
                        |view, _, cx| {
                            view.search.notice = None;
                            cx.notify();
                        },
                    )))
                    .into_any_element(),
            );
        }
        if idle {
            out.extend(self.search_choice(&satellite, &carriers, palette, window, cx));
            return out.finish();
        }
        out.push(self.search_state_row(palette, cx));
        let Some(result) = self.search.result.clone() else {
            // While running: one line per carrier, nothing to tick yet.
            if let Some(live) = &self.search.live {
                for row in &live.rows {
                    out.push(carrier_row(row, palette));
                }
            }
            return out.finish();
        };
        if self.search.picks.iter().any(|p| p.listed_at.is_some()) {
            let on = self.search.readd_listed;
            out.row(toggle_row(
                "search-readd",
                t("Add again those already in the list"),
                t("Off, a channel already in the list only has its details brought up to date and stays where it is. On, it is taken out and added again at the end."),
                on,
                palette,
                cx,
                |view, on| view.search.readd_listed = on,
            ));
        }
        out.push(self.choose_row(palette, cx));
        for (index, row) in result.rows.iter().enumerate() {
            if row.channels.is_empty() {
                out.push(carrier_row(row, palette));
            } else {
                out.push(self.carrier_group(index, row, palette, cx));
            }
        }
        // The keep/discard decision comes after the result it applies to.
        out.push(self.keep_row(satellite, palette, cx));
        out.finish()
    }

    fn search_choice(
        &mut self,
        satellite: &Satellite,
        carriers: &[Transponder],
        palette: &Palette,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let mut out = widgets::Cards::new(palette);
        out.heading(t("What to search"));
        const KINDS: [(SearchKind, &str, &str, &str); 3] = [
            (
                SearchKind::Known,
                "satellite-dish",
                "The satellite's transponders",
                "Searches every transponder already stored for this satellite.",
            ),
            (SearchKind::One, "crosshair", "One transponder", "Searches one frequency and symbol rate you enter."),
            (
                SearchKind::Blind,
                "search",
                "Blind search",
                "Sweeps the selected band without relying on a transponder list.",
            ),
        ];
        let mut cards = div().w_full().pt(px(14.)).pb(px(14.)).flex().gap(px(10.));
        for (index, (kind, glyph, title, description)) in KINDS.into_iter().enumerate() {
            let chosen = self.search.kind == kind;
            cards = cards.child(
                widgets::tile(("search-kind", index), chosen, palette)
                    .flex_1()
                    .min_w_0()
                    .min_h(px(96.))
                    .px(px(14.))
                    .py(px(12.))
                    .flex()
                    .flex_col()
                    .gap(px(6.))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(9.))
                            .child(icon(glyph, 20.).text_color(if chosen {
                                palette.sky
                            } else {
                                palette.text_secondary
                            }))
                            .child(div().min_w_0().text_size(px(14.)).font_weight(FontWeight::SEMIBOLD).child(t(title))),
                    )
                    .child(widgets::line(t(description), palette))
                    .on_click(cx.listener(move |view, _, _, cx| {
                        view.search.kind = kind;
                        cx.notify();
                    })),
            );
        }
        out.row(cards);
        match self.search.kind {
            SearchKind::Known => out.row(
                widgets::note(
                    if carriers.is_empty() {
                        t("The database has no carrier for this satellite. Search one transponder typed in, or search blind.")
                            .to_owned()
                    } else {
                        f("{0} carriers on this satellite, searched one after another.", &[&carriers.len()])
                    },
                    palette,
                )
                .mt(px(12.)),
            ),
            SearchKind::One => out.push(self.one_carrier_row(palette, window, cx)),
            SearchKind::Blind => out.push(self.blind_row(palette, window, cx)),
        }

        out.push(widgets::heading(t("Options"), palette).into_any_element());
        out.row(toggle_row(
            "search-network",
            t("Network search"),
            t("Reads the network information table off the first carrier found and searches every transponder it names, including ones the database does not have yet. The first read takes about twelve seconds longer, and every additional transponder takes its own scan time. Off, only what is chosen above is searched."),
            self.search.network,
            palette,
            cx,
            |view, on| view.search.network = on,
        ));
        out.row(toggle_row(
            "search-free",
            t("Free channels only"),
            t("Scrambled channels are left out of the result."),
            self.search.free_only,
            palette,
            cx,
            |view, on| view.search.free_only = on,
        ));
        let items: Vec<ComboItem> = ["Television and radio", "Television only", "Radio only"]
            .into_iter()
            .map(|c| ComboItem::new(t(c)))
            .collect();
        let combo = widgets::combo(
            self,
            "search-services",
            items,
            Some(self.search.services),
            220.,
            true,
            palette,
            cx,
            |view, index, _, cx| {
                view.search.services = index;
                cx.notify();
            },
        );
        out.row(widgets::item(widgets::label(t("Channels"), t("Which services are offered from the result."), palette), combo));
        out.close();
        out.row(self.start_row(satellite, carriers, palette, cx));
        out.finish()
    }

    /// A single typed carrier to search.
    fn one_carrier_row(&mut self, palette: &Palette, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let frequency = self.number_box(
            "search-one-mhz",
            self.search.one_mhz as i64,
            3_000,
            13_000,
            palette,
            window,
            cx,
            |view, value, _, cx| {
                view.search.one_mhz = value as u32;
                cx.notify();
            },
        );
        let rate = self.number_box(
            "search-one-ksps",
            self.search.one_ksps as i64,
            1_000,
            60_000,
            palette,
            window,
            cx,
            |view, value, _, cx| {
                view.search.one_ksps = value as u32;
                cx.notify();
            },
        );
        let items = vec![ComboItem::new(t("Vertical (V)")), ComboItem::new(t("Horizontal (H)"))];
        let selected = Some(usize::from(self.search.one_polarisation == 'H'));
        let polarisation = widgets::combo(
            self,
            "search-one-polarisation",
            items,
            selected,
            150.,
            true,
            palette,
            cx,
            |view, index, _, cx| {
                view.search.one_polarisation = if index == 1 { 'H' } else { 'V' };
                cx.notify();
            },
        );
        widgets::card(palette)
            .pb(px(14.))
            .gap(px(10.))
            .child(widgets::line(t("A carrier read off a satellite list. It is added to the satellite's carriers if it turns something up and the result is kept; with network search off, only this carrier is looked at."), palette))
            .child(
                div()
                    .flex()
                    .gap(px(12.))
                    .child(headed(t("Frequency (MHz)"), frequency))
                    .child(headed(t("Symbol rate (ksps)"), rate))
                    .child(headed(t("Polarisation"), polarisation)),
            )
            .into_any_element()
    }

    /// The band range a blind search sweeps, and its polarisations.
    fn blind_row(&mut self, palette: &Palette, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let (low, high) = (BlindRange::BAND_FROM_MHZ as i64, BlindRange::BAND_TO_MHZ as i64);
        let from = self.number_box(
            "search-blind-from",
            self.search.blind_from_mhz as i64,
            low,
            high,
            palette,
            window,
            cx,
            |view, value, _, cx| {
                view.search.blind_from_mhz = value as u32;
                cx.notify();
            },
        );
        let to = self.number_box(
            "search-blind-to",
            self.search.blind_to_mhz as i64,
            low,
            high,
            palette,
            window,
            cx,
            |view, value, _, cx| {
                view.search.blind_to_mhz = value as u32;
                cx.notify();
            },
        );
        let items =
            vec![ComboItem::new(t("Both")), ComboItem::new(t("Vertical (V)")), ComboItem::new(t("Horizontal (H)"))];
        let polarisations = widgets::combo(
            self,
            "search-blind-polarisation",
            items,
            Some(self.search.blind_polarisations),
            150.,
            true,
            palette,
            cx,
            |view, index, _, cx| {
                view.search.blind_polarisations = index;
                cx.notify();
            },
        );
        widgets::card(palette)
            .pb(px(14.))
            .gap(px(10.))
            .child(widgets::line(t("Sweeps the band with no carrier list, the receiver finding each carrier's symbol rate itself. It finds what nobody listed, and takes long: the whole band at both polarisations is about half an hour. A carrier found is written at the frequency it locked near, which can be a few megahertz off."), palette))
            .child(
                div()
                    .flex()
                    .gap(px(12.))
                    .child(headed(t("From (MHz)"), from))
                    .child(headed(t("To (MHz)"), to))
                    .child(headed(t("Polarisation"), polarisations)),
            )
            .into_any_element()
    }

    fn start_row(
        &mut self,
        satellite: &Satellite,
        carriers: &[Transponder],
        palette: &Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let blind = self.blind_range();
        let (seconds, blind_carriers) = estimate_seconds(
            self.search.kind,
            carriers,
            self.search.network,
            (self.search.one_mhz, self.search.one_polarisation),
            &blind,
        );
        let mut estimate = if seconds >= 120 {
            f("About {0} minutes.", &[&seconds.div_ceil(60)])
        } else {
            f("About {0} seconds.", &[&seconds])
        };
        if self.search.network {
            estimate.push(' ');
            estimate.push_str(&f(
                "Network search can announce more; each additional transponder adds about {0} seconds.",
                &[&ESTIMATED_CARRIER_SECONDS],
            ));
        }
        if self.search.kind == SearchKind::Blind {
            estimate.push(' ');
            estimate.push_str(&f(
                "The blind-search estimate includes {0} known transponders in this range; every other one found adds about {1} seconds.",
                &[&blind_carriers, &ESTIMATED_CARRIER_SECONDS],
            ));
        }
        let enabled = self.search.kind != SearchKind::Known || !carriers.is_empty();
        let satellite = satellite.clone();
        let carriers = carriers.to_vec();
        let start = widgets::accent_button("search-start", t("Start"), enabled, palette, cx, move |view, _, cx| {
            view.start_search(satellite.clone(), carriers.clone(), cx)
        });
        widgets::item(widgets::label(t("Start the search"), estimate, palette), start).into_any_element()
    }

    fn search_state_row(&mut self, palette: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let finished = self.search.result.is_some();
        let outcome = self.search.result.clone().or_else(|| self.search.live.clone()).unwrap_or_default();
        let done = outcome
            .rows
            .iter()
            .filter(|r| !matches!(r.stage, SearchStage::Waiting | SearchStage::Tuning | SearchStage::Reading))
            .count();
        let total = outcome.rows.len();
        let sweeping = if finished { None } else { outcome.sweeping.clone() };
        let title = match (&sweeping, finished) {
            (Some(at), _) => f("Blind search at {0}, {1} carriers found", &[at, &outcome.sweep_found]),
            (None, false) => f("Searching, {0} of {1}", &[&done, &total]),
            (None, true) => f("{0} channels found", &[&outcome.total()]),
        };
        let mut label = div().flex().flex_col().gap(px(6.)).child(ui::tabular(div()).text_size(px(14.)).child(title));
        if finished {
            let mut summary = f("{0} television, {1} radio", &[&outcome.television(), &outcome.radios()]);
            if !outcome.added_carriers.is_empty() {
                summary +=
                    &format!("  ·  {}", f("{0} new carriers from the network", &[&outcome.added_carriers.len()]));
            }
            if !outcome.network_name.is_empty() {
                summary += &format!("  ·  {}", outcome.network_name);
            }
            label = label.child(widgets::line(summary, palette));
        } else {
            let (value, maximum) =
                if sweeping.is_some() { (outcome.sweep_done, outcome.sweep_steps) } else { (done, total) };
            let share = value as f32 / maximum.max(1) as f32;
            label = label.child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(10.))
                    .child(div().w(px(320.)).child(widgets::progress_bar("search-progress", Some(share), palette)))
                    .child(widgets::figure(format!("{:.0}%", share * 100.), palette).text_size(px(12.))),
            );
        }
        let side = if !finished {
            let pausing = self.search.running.as_ref().is_some_and(|s| s.load(Ordering::SeqCst));
            widgets::button(
                "search-pause",
                t("Pause"),
                !pausing && self.search.running.is_some(),
                palette,
                cx,
                |view, _, cx| {
                    if let Some(stop) = &view.search.running {
                        stop.store(true, Ordering::SeqCst);
                    }
                    cx.notify();
                },
            )
            .into_any_element()
        } else {
            let mut actions = div().flex().gap(px(8.));
            if self.search.paused {
                actions = actions.child(widgets::accent_button(
                    "search-resume",
                    t("Resume search"),
                    true,
                    palette,
                    cx,
                    |view, _, cx| view.resume_search(cx),
                ));
            }
            actions
                .child(widgets::button("search-again", t("Search again"), true, palette, cx, |view, _, cx| {
                    view.reset_search(false, cx)
                }))
                .into_any_element()
        };
        widgets::row(label, side, palette).into_any_element()
    }

    fn choose_row(&mut self, palette: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let any_listed = self.search.picks.iter().any(|p| p.listed_at.is_some());
        let choose_all = |wanted: fn(&Pick) -> bool| {
            move |view: &mut SettingsView, _: &mut Window, cx: &mut Context<SettingsView>| {
                for pick in &mut view.search.picks {
                    pick.chosen = wanted(pick);
                }
                cx.notify();
            }
        };
        let buttons = div()
            .flex()
            .gap(px(8.))
            .child(widgets::button("search-all", t("All"), true, palette, cx, choose_all(|_| true)))
            .child(widgets::button(
                "search-free-only",
                t("Free only"),
                true,
                palette,
                cx,
                choose_all(|p| !p.channel.scrambled),
            ))
            .child(widgets::button(
                "search-unlisted",
                t("Untick those in the list"),
                any_listed,
                palette,
                cx,
                choose_all(|p| p.chosen && p.listed_at.is_none()),
            ))
            .child(widgets::button("search-none", t("Tick none"), true, palette, cx, choose_all(|_| false)));
        widgets::row(
            widgets::label(t("Which channels to keep"), chosen_saying(&self.search.picks), palette),
            buttons,
            palette,
        )
        .into_any_element()
    }

    /// A carrier and everything found on it, in an expandable panel.
    fn carrier_group(
        &mut self,
        index: usize,
        row: &SearchRow,
        palette: &Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let id = format!("search-carrier-{index}");
        let chosen = self.search.picks.iter().filter(|p| p.row == index && p.chosen).count();
        let header =
            ui::tabular(div()).flex().flex_col().gap(px(2.)).child(div().text_size(px(14.)).child(carrier_title(row))).child(
                widgets::line(
                    format!("{}  ·  {}", carrier_state(row), f("{0} of {1} kept", &[&chosen, &row.channels.len()])),
                    palette,
                ),
            );
        let open = self.expanded.contains(id.as_str());
        let mut group = div().mb(px(8.)).flex().flex_col().child(self.expander_header(id, header, palette, cx));
        if open {
            let mut channels = div()
                .mt(px(4.))
                .px(px(22.))
                .py(px(8.))
                .rounded(px(crate::app::ui::RADIUS_PANEL))
                .bg(crate::app::glass::panel_fill(palette))
                .border_1()
                .border_color(crate::app::glass::edge(palette))
                .flex()
                .flex_col();
            let picks: Vec<(usize, Pick)> =
                self.search.picks.iter().cloned().enumerate().filter(|(_, p)| p.row == index).collect();
            for (at, pick) in picks {
                channels = channels.child(self.channel_line(at, &pick, palette, cx));
            }
            group = group.child(channels);
        }
        group.into_any_element()
    }

    fn channel_line(&mut self, at: usize, pick: &Pick, palette: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let tick =
            widgets::checkbox(("search-pick", at), pick.chosen, "", true, palette, cx, move |view, chosen, _, cx| {
                if let Some(pick) = view.search.picks.get_mut(at) {
                    pick.chosen = chosen;
                }
                cx.notify();
            });
        let mut detail = channel_detail(&pick.channel);
        if let Some(number) = pick.listed_at {
            detail = format!("{}  ·  {detail}", f("In the list at {0}", &[&number]));
        }
        div()
            .py(px(4.))
            .flex()
            .items_center()
            .gap(px(12.))
            .child(tick)
            .child(div().flex_1().min_w_0().truncate().text_size(px(14.)).child(pick.channel.name.clone()))
            .child(div().flex_none().text_size(px(12.)).text_color(palette.text_secondary).child(detail))
            .into_any_element()
    }

    fn keep_row(&mut self, satellite: Satellite, palette: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let keeping = self.search.keeping;
        let label = div()
            .flex()
            .flex_col()
            .gap(px(2.))
            .child(
                div()
                    .text_size(px(14.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(widgets::accent_text(palette))
                    .child(t("Keep this result")),
            )
            .child(widgets::line(
                t("Channels already in the list keep their place, their favourite mark and the categories they are filed under. A channel a carrier no longer has is removed."),
                palette,
            ));
        let buttons = div()
            .flex()
            .gap(px(8.))
            .child(widgets::accent_button("search-keep", t("Keep"), !keeping, palette, cx, move |view, _, cx| {
                view.keep_search(satellite.clone(), cx)
            }))
            .child(widgets::button("search-discard", t("Discard"), !keeping, palette, cx, |view, _, cx| {
                view.search.notice = Some(t("The result was thrown away. The channel list is as it was.").to_owned());
                view.reset_search(true, cx);
            }));
        widgets::row(label, buttons, palette)
            .mt(px(12.))
            .bg(crate::app::glass::lit(palette))
            .border_color(crate::app::glass::lit_edge(palette))
            .into_any_element()
    }
}

/// Writes the kept result: new carriers, the merge into the channel table, then the on-screen list.
fn keep_outcome(
    satellite: &Satellite,
    outcome: &SearchOutcome,
    picks: &[Pick],
    readd: &HashSet<u16>,
) -> anyhow::Result<(ScanMergeReport, ShownListReport)> {
    let mut writer = CatalogWriter::open(None)?;
    let mut channels = Vec::new();
    let mut scanned = Vec::new();
    let mut positions: HashMap<usize, i32> = HashMap::new();
    for (index, row) in outcome.rows.iter().enumerate() {
        if row.stage != SearchStage::Done {
            continue;
        }
        let mut position = row.carrier.position;
        if position < 0 {
            // An unknown carrier only gets a row if something on it is kept.
            if !picks.iter().any(|p| p.row == index && p.chosen) {
                continue;
            }
            let written = writer.add_transponder(
                satellite.id,
                row.carrier.frequency_mhz,
                row.carrier.symbol_rate_ksps,
                row.carrier.polarisation,
            )?;
            position = written.position;
            log::info!(
                "search: carrier added at row {position}: {} MHz {} {} ksps",
                written.frequency_mhz,
                written.polarisation,
                written.symbol_rate_ksps
            );
        }
        positions.insert(index, position);
        scanned.push(position);
        for pick in picks.iter().filter(|p| p.row == index && p.chosen) {
            channels.push(ScanChannelRow { transponder_position: position, ..pick.channel.clone() });
        }
    }
    // Seen vs kept: an unticked channel is not written, but never deleted.
    let seen: Vec<u16> = outcome.channels().map(|c| c.service_id).collect();
    let report = writer.merge_scan(satellite.id, &scanned, &channels, &seen)?;
    let entries: Vec<ShownListEntry> = picks
        .iter()
        .filter(|p| p.chosen && outcome.rows.get(p.row).is_some_and(|r| r.stage == SearchStage::Done))
        .map(|p| {
            let carrier = &outcome.rows[p.row].carrier;
            ShownListEntry {
                service_id: p.channel.service_id,
                video_pid: p.channel.video_pid,
                audio_pid: p.channel.audio_pid,
                frequency_mhz: carrier.frequency_mhz,
                symbol_rate_ksps: carrier.symbol_rate_ksps,
                polarisation: carrier.polarisation,
                service_type: p.channel.service_type,
                scrambled: p.channel.scrambled,
                name: p.channel.name.clone(),
            }
        })
        .collect();
    let shown = writer.apply_to_shown_list(satellite.id, &entries, readd)?;
    log::info!(
        "search kept: pool {} added, {} refreshed, {} removed; list {}{}: {} appended, {} added again, {} already there",
        report.added,
        report.updated,
        report.removed,
        if shown.operator_list { "operator's" } else { "scanned" },
        if shown.locked { " (automatic, left alone)" } else { "" },
        shown.appended,
        shown.readded,
        shown.already_there
    );
    Ok((report, shown))
}

fn kept_saying(report: &ScanMergeReport, shown: &ShownListReport) -> String {
    if shown.locked {
        t("Found channels were written, but the operator's list is Automatic, so nothing was added to it. To add them, set TKGS to Customisable.").to_owned()
    } else if shown.operator_list {
        f(
            "{0} added to the list, {1} added again at the end, {2} were already in it.",
            &[&shown.appended, &shown.readded, &shown.already_there],
        )
    } else {
        let mut text = f(
            "{0} added, {1} already there and refreshed, {2} removed.",
            &[&report.added, &report.updated, &report.removed],
        );
        if shown.readded > 0 {
            text.push(' ');
            text.push_str(&f("{0} moved to the end.", &[&shown.readded]));
        }
        text
    }
}

fn carrier_row(row: &SearchRow, palette: &Palette) -> AnyElement {
    let count = if row.stage == SearchStage::Done { row.services.to_string() } else { String::new() };
    // SNR as the quality ring shows it: full at 12 dB.
    let read = matches!(row.stage, SearchStage::Reading | SearchStage::Done) && row.snr_db > 0.;
    let share = read.then(|| ((row.snr_db as f32 - 2.) / 10.).clamp(0., 1.));
    let side = div()
        .flex()
        .items_center()
        .gap(px(12.))
        // The ring's space is reserved before it shows, so the row's text does not shift.
        .child(div().size(px(18.)).flex_none().when(read, |s| s.child(ui::signal_ring(share, 18., 3., palette.sky, palette.track_strong))))
        .child(widgets::figure(count, palette).min_w(px(28.)).flex().justify_end().text_size(px(14.)));
    widgets::row(ui::tabular(widgets::label(carrier_title(row), carrier_state(row), palette)), side, palette).into_any_element()
}

fn headed(header: &str, editor: impl IntoElement) -> gpui::Div {
    div().flex().flex_col().gap(px(6.)).child(div().text_size(px(14.)).child(header.to_owned())).child(editor)
}

fn toggle_row(
    id: &'static str,
    title: &str,
    description: &str,
    on: bool,
    palette: &Palette,
    cx: &mut Context<SettingsView>,
    save: impl Fn(&mut SettingsView, bool) + 'static,
) -> AnyElement {
    let toggle = widgets::toggle(id, on, true, palette, cx, move |view, on, _, cx| {
        save(view, on);
        cx.notify();
    });
    widgets::item(widgets::label(title.to_owned(), description.to_owned(), palette), toggle).into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn carrier(mhz: u32, polarisation: char, position: i32) -> Transponder {
        Transponder { satellite_id: 1, position, frequency_mhz: mhz, symbol_rate_ksps: 27_500, polarisation }
    }

    fn satellite() -> Satellite {
        Satellite {
            id: 1,
            name: "Türksat".into(),
            orbital_tenths: 420,
            diseqc_port: 0,
            lnb_low_mhz: 9750,
            lnb_high_mhz: 10600,
            lnb_switch_mhz: 11700,
            diseqc_uncommitted: 0,
            tone_burst: 0,
            diseqc_repeat: 0,
            tone_mode: 0,
            lnb_power: 1,
            tkgs_mode: Default::default(),
            selected_tkgs_list: 0,
        }
    }

    fn channel(service_id: u16, service_type: u8, has_video: bool, scrambled: bool) -> ScanChannelRow {
        ScanChannelRow {
            transponder_position: 0,
            service_id,
            pmt_pid: 100,
            video_pid: 101,
            audio_pid: 102,
            teletext_pid: 0x1FFF,
            service_type,
            video_stream_type: 2,
            audio_stream_type: 3,
            has_video,
            has_audio: true,
            scrambled,
            ca_system_id: 0x0B00,
            ca_pid: 0x1FFF,
            name: format!("C{service_id}"),
            provider: String::new(),
        }
    }

    #[test]
    fn blind_range_steps_and_bounds() {
        let range = BlindRange::from_bounds(12_000, 11_000, 0);
        assert_eq!((range.from_mhz, range.to_mhz), (11_000, 12_000));
        assert_eq!(range.steps(), 2 * 101);
        let clamped = BlindRange::from_bounds(9_000, 13_500, 2);
        assert_eq!((clamped.from_mhz, clamped.to_mhz, clamped.polarisations.clone()), (10_700, 12_750, vec!['H']));
    }

    #[test]
    fn probe_retries_where_the_level_stands_out() {
        let levels = [('V', 10_700, Some(20)), ('V', 10_710, Some(90)), ('V', 10_720, Some(22)), ('V', 10_730, None)];
        assert_eq!(probe_candidates(&levels), vec![('V', 10_710)]);
        // Flat or missing levels say nothing: every step is tried again.
        let flat = [('H', 11_000, Some(50)), ('H', 11_010, Some(55)), ('V', 11_000, None), ('V', 11_010, None)];
        assert_eq!(probe_candidates(&flat), vec![('H', 11_000), ('H', 11_010), ('V', 11_000), ('V', 11_010)]);
    }

    #[test]
    fn swept_carrier_takes_the_network_values() {
        use alptra_engine::daemon::scan::NetworkTransponder;
        let announced = |mhz, ksps, polarisation| NetworkTransponder {
            frequency_mhz: mhz,
            symbol_rate_ksps: ksps,
            polarisation,
            orbital_tenths: 420,
            east: true,
            transport_stream_id: 1,
        };
        let scan = ServiceScan {
            network_transponders: vec![announced(11_096, 30_000, 'H'), announced(11_104, 30_000, 'V')],
            ..ServiceScan::default()
        };
        let mut swept = Transponder { symbol_rate_ksps: 27_500, ..carrier(11_100, 'V', -1) };
        correct_from_network(&mut swept, &scan);
        assert_eq!((swept.frequency_mhz, swept.symbol_rate_ksps), (11_104, 30_000));
        let mut far = carrier(11_200, 'V', -1);
        correct_from_network(&mut far, &scan);
        assert_eq!((far.frequency_mhz, far.symbol_rate_ksps), (11_200, 27_500));
    }

    #[test]
    fn blind_lock_near_a_listed_carrier_is_skipped_and_a_known_one_kept() {
        let mut search = ChannelSearch::new(satellite());
        search.outcome.rows.push(SearchRow::new(carrier(11_000, 'V', 0)));
        search.found(11_004, 27_500, 'V', 10.0, &[]);
        assert_eq!(search.outcome.rows.len(), 1);
        assert_eq!(search.outcome.sweep_found, 0);
        let known = [carrier(11_595, 'H', 7)];
        search.found(11_590, 27_500, 'H', 10.0, &known);
        assert_eq!(search.outcome.rows.len(), 2);
        assert_eq!(search.outcome.rows[1].carrier.position, 7);
        assert!(!search.outcome.rows[1].from_sweep);
        search.found(12_300, 30_000, 'H', 10.0, &known);
        assert!(search.outcome.rows[2].from_sweep);
        assert_eq!(search.outcome.rows[2].carrier.position, -1);
        assert_eq!(search.outcome.sweep_found, 2);
    }

    #[test]
    fn network_carriers_at_this_position_only() {
        use alptra_engine::daemon::scan::NetworkTransponder;
        let mut search = ChannelSearch::new(satellite());
        search.outcome.rows.push(SearchRow::new(carrier(11_000, 'V', 0)));
        let announced = |mhz, orbital| NetworkTransponder {
            frequency_mhz: mhz,
            symbol_rate_ksps: 30_000,
            polarisation: 'H',
            orbital_tenths: orbital,
            east: true,
            transport_stream_id: 1,
        };
        let scan = ServiceScan {
            network_transponders: vec![announced(11_100, 420), announced(11_200, 300), announced(11_300, 0)],
            network_name: "Net".into(),
            ..Default::default()
        };
        search.follow_network(&scan);
        let added: Vec<u32> = search.outcome.added_carriers.iter().map(|c| c.frequency_mhz).collect();
        assert_eq!(added, [11_100, 11_300]);
        assert!(search.outcome.rows[1].from_network);
        assert_eq!(search.outcome.network_name, "Net");
    }

    #[test]
    fn picks_follow_the_options_and_the_list() {
        let mut row = SearchRow::new(carrier(11_000, 'V', 0));
        row.channels = vec![channel(1, 1, true, false), channel(2, 2, false, false), channel(3, 0x19, true, true)];
        let outcome = SearchOutcome { rows: vec![row], ..Default::default() };
        let listed = HashMap::from([(2u16, 14)]);
        let all = build_picks(&outcome, false, 0, &listed);
        assert_eq!(all.len(), 3);
        assert_eq!(all[1].listed_at, Some(14));
        assert!(all.iter().all(|p| p.chosen));
        assert_eq!(build_picks(&outcome, true, 0, &listed).len(), 2);
        assert_eq!(build_picks(&outcome, false, 1, &listed).len(), 2);
        assert_eq!(build_picks(&outcome, false, 2, &listed).len(), 1);
        assert_eq!(outcome.television(), 2);
        assert_eq!(outcome.radios(), 1);
    }

    #[test]
    fn estimates() {
        let known = [carrier(11_000, 'V', 0), carrier(12_000, 'H', 1)];
        let blind = BlindRange::from_bounds(10_700, 12_750, 0);
        assert_eq!(estimate_seconds(SearchKind::Known, &known, false, (0, 'V'), &blind).0, 10);
        assert_eq!(estimate_seconds(SearchKind::Known, &known, true, (0, 'V'), &blind).0, 22);
        assert_eq!(estimate_seconds(SearchKind::One, &known, false, (11_000, 'V'), &blind).0, 5);
        assert_eq!(estimate_seconds(SearchKind::One, &known, true, (11_500, 'V'), &blind).0, 27);
        let (seconds, inside) = estimate_seconds(SearchKind::Blind, &known, false, (0, 'V'), &blind);
        assert_eq!(inside, 2);
        assert_eq!(seconds, blind.steps() as u32 * 4 + 10);
    }

    #[test]
    fn words_for_a_channel() {
        let _turn = crate::i18n::TURN.lock().unwrap_or_else(|e| e.into_inner());
        crate::i18n::set_language(crate::i18n::ENGLISH);
        assert_eq!(channel_detail(&channel(1, 0x19, true, false)), "HD");
        assert_eq!(channel_detail(&channel(1, 2, false, false)), "Radio");
        assert_eq!(channel_detail(&channel(1, 1, true, true)), "Television  ·  scrambled (Conax)");
        assert_eq!(dish_name(&satellite()), "Türksat  42.0°E");
        crate::i18n::set_language(crate::i18n::TURKISH);
        assert!(dish_name(&satellite()).ends_with("42,0°E"));
    }
}
