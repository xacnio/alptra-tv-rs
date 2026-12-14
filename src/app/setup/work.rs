//! The receiver side of a scan and an operator list read, on a dedicated thread: tune, wait for lock, lift the
//! mirror's filter and read the mirror for a while. The window is notified of changes.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use alptra_engine::catalog::models::{Satellite, Transponder};
use alptra_engine::catalog::tkgs_store::TkgsCarrier;
use alptra_engine::catalog::tune;
use alptra_engine::daemon::client::{ChannelPids, TunerDaemonClient};
use alptra_engine::daemon::loopback::Reader;
use alptra_engine::daemon::scan::{ServiceScan, ServiceScanner};
use alptra_engine::daemon::status::TunerStatus;
use alptra_engine::daemon::tkgs::{TkgsRead, TkgsReader};
use futures::channel::mpsc::UnboundedSender;

use super::logic::{self, SearchOutcome, Stage, TkgsOutcome};
use crate::i18n::f;

/// How long a carrier is read; the first one 12 seconds longer when the network's list is wanted.
const READ_FOR: Duration = Duration::from_secs(4);
const READ_FOR_NETWORK: Duration = Duration::from_secs(16);
/// How long the operator's list is read: every section of its table repeats within that time.
const TKGS_READ_FOR: Duration = Duration::from_secs(8);
const LOCK_WITHIN: Duration = Duration::from_secs(8);
const STATUS_WITHIN: Duration = Duration::from_secs(2);
/// How long to wait for the stream to start; the read window counts from the first datagram.
const STREAM_STARTS_WITHIN: Duration = Duration::from_secs(6);

/// How a run ended.
pub(super) enum Ended {
    Finished,
    Stopped,
}

fn stopped(stop: &AtomicBool) -> bool {
    stop.load(Ordering::Relaxed)
}

/// Tunes the receiver to a carrier via the dish's LNB and switch; None when the dish cannot reach it.
fn tune_to(daemon: &TunerDaemonClient, satellite: &Satellite, carrier: &Transponder) -> Option<anyhow::Result<()>> {
    let p = tune::resolve(satellite, carrier)?;
    Some(daemon.tune(
        p.lband_khz,
        p.symbol_rate_ksps,
        p.lnb_voltage,
        p.tone_khz,
        p.diseqc_port,
        p.diseqc_uncommitted,
        p.tone_burst,
        p.diseqc_repeat,
    ))
}

/// The status once the carrier locks; None if it does not lock in time or the run is stopped.
fn wait_for_lock(daemon: &TunerDaemonClient, stop: &AtomicBool, what: &str) -> Option<TunerStatus> {
    let until = Instant::now() + LOCK_WITHIN;
    while Instant::now() < until {
        if stopped(stop) {
            return None;
        }
        match daemon.status(STATUS_WITHIN) {
            Ok(status) if status.locked => return Some(status),
            Ok(_) => {}
            // A missed reply is not a lock failure; the next poll decides.
            Err(e) => log::info!("{what}: status not read: {e}"),
        }
        std::thread::sleep(Duration::from_millis(250));
    }
    None
}

/// Reads the mirror for `window` from its first datagram, passing each datagram to `feed`.
/// Selecting service zero with every PID unknown lifts the mirror's filter; it follows the tune on one pipe.
fn read_mirror(
    daemon: &TunerDaemonClient,
    window: Duration,
    stop: &AtomicBool,
    what: &str,
    mut feed: impl FnMut(&[u8]),
) -> anyhow::Result<()> {
    let socket = Reader::open(daemon.options().mirror_udp_port(), 32768)?;
    daemon.set_channel(&ChannelPids::service(0))?;
    let deadline = Instant::now() + window + STREAM_STARTS_WITHIN;
    let mut first: Option<Instant> = None;
    while !stopped(stop) && Instant::now() < deadline {
        let Some(datagram) = socket.receive(Duration::from_millis(200)) else { continue };
        let first = *first.get_or_insert_with(Instant::now);
        feed(&datagram);
        if first.elapsed() >= window {
            break;
        }
    }
    if first.is_none() {
        log::info!("{what}: nothing arrived on the mirror socket");
    }
    Ok(())
}

/// Walks the carriers from where the outcome left off; the network may append carriers along the way.
pub(super) fn search(
    daemon: Arc<TunerDaemonClient>,
    satellite: Satellite,
    follow_network: bool,
    outcome: Arc<Mutex<SearchOutcome>>,
    stop: Arc<AtomicBool>,
    changed: UnboundedSender<()>,
) -> Ended {
    let report = || {
        let _ = changed.unbounded_send(());
    };
    let update = |change: &dyn Fn(&mut SearchOutcome)| {
        if let Ok(mut o) = outcome.lock() {
            change(&mut o);
        }
        report();
    };
    loop {
        let Some((at, carrier)) = outcome.lock().ok().and_then(|o| o.rows.get(o.next).map(|r| (o.next, r.carrier.clone())))
        else {
            return Ended::Finished;
        };
        if stopped(&stop) {
            log::info!("search: paused before carrier {}", at + 1);
            return Ended::Stopped;
        }
        let title = format!("{} MHz {} {} ksps", carrier.frequency_mhz, carrier.polarisation, carrier.symbol_rate_ksps);
        log::info!("search: carrier {}, {title}", at + 1);
        let want_network = follow_network && at == 0;
        let set = |stage: Stage| update(&|o: &mut SearchOutcome| o.rows[at].stage = stage);
        let finish = |o: &mut SearchOutcome| o.next = at + 1;

        set(Stage::Tuning);
        match tune_to(&daemon, &satellite, &carrier) {
            None => {
                log::info!("search: {title} is outside what this dish reaches");
                update(&|o: &mut SearchOutcome| {
                    o.rows[at].stage = Stage::Unreachable;
                    finish(o);
                });
                continue;
            }
            Some(Err(e)) => {
                log::info!("search: {title} could not be tuned: {e}");
                update(&|o: &mut SearchOutcome| {
                    o.rows[at].stage = Stage::Failed;
                    finish(o);
                });
                continue;
            }
            Some(Ok(())) => {}
        }
        let Some(locked) = wait_for_lock(&daemon, &stop, "search") else {
            if stopped(&stop) {
                set(Stage::Waiting);
                return Ended::Stopped;
            }
            log::info!("search: {title} did not lock");
            update(&|o: &mut SearchOutcome| {
                o.rows[at].stage = Stage::NoSignal;
                finish(o);
            });
            continue;
        };
        update(&|o: &mut SearchOutcome| {
            o.rows[at].snr_db = locked.snr_db();
            o.rows[at].stage = Stage::Reading;
        });
        let mut scanner = ServiceScanner::new();
        let window = if want_network { READ_FOR_NETWORK } else { READ_FOR };
        let read = read_mirror(&daemon, window, &stop, "search", |data| scanner.feed(data));
        if stopped(&stop) {
            set(Stage::Waiting);
            return Ended::Stopped;
        }
        let scan: ServiceScan = scanner.result;
        if let Err(e) = read {
            log::info!("search: {title} could not be read: {e}");
            update(&|o: &mut SearchOutcome| {
                o.rows[at].stage = Stage::Failed;
                finish(o);
            });
            continue;
        }
        log::info!(
            "search: {} packets read, {} out of sync, {} services seen",
            scan.packet_count,
            scan.sync_errors,
            scan.services.len()
        );
        update(&|o: &mut SearchOutcome| {
            logic::collect(&mut o.rows[at], &scan);
            if want_network {
                logic::follow_network(o, &scan, &satellite);
            }
            finish(o);
        });
        if let Ok(o) = outcome.lock() {
            let row = &o.rows[at];
            log::info!("search: {title} gave {} services ({} radio, {} scrambled)", row.channels.len(), row.radio, row.scrambled);
        }
    }
}

/// Result of an operator list read.
pub(super) enum TkgsEnded {
    Found(Box<TkgsOutcome>),
    Nothing,
    Stopped,
}

/// Tries the carriers the operator broadcasts its list on, in turn; the first that yields a table wins.
pub(super) fn read_tkgs(
    daemon: Arc<TunerDaemonClient>,
    satellite: Satellite,
    carriers: Vec<TkgsCarrier>,
    stop: Arc<AtomicBool>,
    say: UnboundedSender<String>,
) -> TkgsEnded {
    log::info!("tkgs: {} carriers to try on satellite {}", carriers.len(), satellite.id);
    for carrier in carriers {
        if stopped(&stop) {
            return TkgsEnded::Stopped;
        }
        let place = logic::carrier_text(&carrier);
        let as_transponder = Transponder {
            satellite_id: satellite.id,
            position: carrier.position,
            frequency_mhz: carrier.frequency_mhz,
            symbol_rate_ksps: carrier.symbol_rate_ksps,
            polarisation: carrier.polarisation,
        };
        let tuned = tune_to(&daemon, &satellite, &as_transponder);
        let Some(tuned) = tuned else {
            log::info!("tkgs: {place} is outside what this dish reaches");
            continue;
        };
        let _ = say.unbounded_send(f("Trying {0}", &[&place]));
        log::info!("tkgs: trying {place}, table pid {}", carrier.table_pid);
        if let Err(e) = tuned {
            log::info!("tkgs: {place} could not be tuned: {e}");
            continue;
        }
        if wait_for_lock(&daemon, &stop, "tkgs").is_none() {
            if stopped(&stop) {
                return TkgsEnded::Stopped;
            }
            log::info!("tkgs: {place} did not lock");
            continue;
        }
        let _ = say.unbounded_send(f("Reading the list from {0}", &[&place]));
        let mut table = TkgsReader::new();
        let mut transport = ServiceScanner::new();
        let read = read_mirror(&daemon, TKGS_READ_FOR, &stop, "tkgs", |data| {
            table.feed(data);
            transport.feed(data);
        });
        if stopped(&stop) {
            return TkgsEnded::Stopped;
        }
        if let Err(e) = read {
            log::info!("tkgs: {place} could not be read: {e}");
            continue;
        }
        let table: TkgsRead = table.finish();
        log::info!(
            "tkgs: {} sections, {} lists, {} categories from {place}",
            table.sections,
            table.lists.len(),
            table.categories.len()
        );
        if table.lists.is_empty() {
            continue;
        }
        let (lists, categories, scrambled_marked) = logic::tkgs_rows(&table, &transport.result);
        log::info!("tkgs: {scrambled_marked} services marked scrambled from the transport");
        return TkgsEnded::Found(Box::new(TkgsOutcome {
            lists,
            categories,
            sections: table.sections,
            scrambled_marked,
            read_from: Some(carrier),
        }));
    }
    TkgsEnded::Nothing
}
