//! Reads the operator's channel list from the carrier. Its carriers are tried in turn, eight seconds each from
//! the first datagram; the first yielding a table wins. The table has no scrambled flag, so the transport's SDT
//! from the same capture marks what it can.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use alptra_engine::catalog::tkgs_store::{TkgsCarrier, TkgsCategoryRow};
use alptra_engine::catalog::{tune, Satellite, TkgsListRow, TkgsServiceRow, Transponder};
use alptra_engine::daemon::loopback::Reader;
use alptra_engine::daemon::scan::{ServiceScan, ServiceScanner};
use alptra_engine::daemon::tkgs::{TkgsRead, TkgsReader};
use alptra_engine::daemon::{ChannelPids, TunerDaemonClient};

use crate::i18n::f;

const READ_FOR: Duration = Duration::from_secs(8);
const LOCK_WITHIN: Duration = Duration::from_secs(8);
const STATUS_WITHIN: Duration = Duration::from_secs(2);
const STREAM_STARTS_WITHIN: Duration = Duration::from_secs(6);
/// With no lock on this many carriers in a row (and none before), the dish has no signal.
const UNLOCKED_BEFORE_GIVING_UP: usize = 2;

/// Result of one attempt to read the operator's list.
#[derive(Clone, Debug, Default)]
pub struct TkgsOutcome {
    pub lists: Vec<TkgsListRow>,
    pub categories: Vec<TkgsCategoryRow>,
    pub sections: usize,
    pub scrambled_marked: usize,
    pub read_from: Option<TkgsCarrier>,
    /// Whether any carrier locked; false means the dish had no signal at all.
    pub locked: bool,
}

impl TkgsOutcome {
    pub fn services(&self) -> usize {
        self.lists.iter().map(|list| list.services.len()).sum()
    }
}

/// Why a read ended without a result.
pub enum TkgsStop {
    Cancelled,
    Failed(anyhow::Error),
}

impl From<anyhow::Error> for TkgsStop {
    fn from(error: anyhow::Error) -> Self {
        Self::Failed(error)
    }
}

/// Tries the carriers in turn; blocking, so run it off the UI thread. `say` receives progress messages.
pub fn run(
    daemon: &TunerDaemonClient,
    satellite: &Satellite,
    carriers: &[TkgsCarrier],
    say: impl Fn(String),
    cancel: &AtomicBool,
) -> Result<TkgsOutcome, TkgsStop> {
    log::info!(
        "tkgs: {} carriers to try on satellite {}",
        carriers.len(),
        satellite.id
    );
    let mut outcome = TkgsOutcome::default();
    let mut unlocked = 0;
    for carrier in carriers {
        stop_if(cancel)?;
        if !outcome.locked && unlocked >= UNLOCKED_BEFORE_GIVING_UP {
            log::info!("tkgs: no lock on {unlocked} carriers, no signal, stopping");
            break;
        }
        let place = format!(
            "{} MHz {} {} ksps",
            carrier.frequency_mhz, carrier.polarisation, carrier.symbol_rate_ksps
        );
        let as_transponder = Transponder {
            satellite_id: satellite.id,
            position: carrier.position,
            frequency_mhz: carrier.frequency_mhz,
            symbol_rate_ksps: carrier.symbol_rate_ksps,
            polarisation: carrier.polarisation,
        };
        let Some(tuned) = tune::resolve(satellite, &as_transponder) else {
            log::info!("tkgs: {place} is outside what this dish reaches");
            continue;
        };
        say(f("Trying {0}", &[&place]));
        log::info!("tkgs: trying {place}, table pid {}", carrier.table_pid);
        if let Err(e) = daemon.tune(
            tuned.lband_khz,
            tuned.symbol_rate_ksps,
            tuned.lnb_voltage,
            tuned.tone_khz,
            tuned.diseqc_port,
            tuned.diseqc_uncommitted,
            tuned.tone_burst,
            tuned.diseqc_repeat,
        ) {
            log::info!("tkgs: {place} could not be tuned: {e}");
            continue;
        }
        if !locked(daemon, cancel)? {
            log::info!("tkgs: {place} did not lock");
            unlocked += 1;
            continue;
        }
        outcome.locked = true;
        say(f("Reading the list from {0}", &[&place]));
        let (table, transport) = read(daemon, cancel)?;
        outcome.sections = table.sections;
        log::info!(
            "tkgs: {} sections, {} lists, {} categories from {place}",
            table.sections,
            table.lists.len(),
            table.categories.len()
        );
        if table.lists.is_empty() {
            continue;
        }
        let mut scrambled: HashMap<u16, bool> = HashMap::new();
        for service in &transport.services {
            *scrambled.entry(service.service_id).or_default() |= service.scrambled;
        }
        let (lists, categories, marked) = fill(table, &scrambled);
        log::info!("tkgs: {marked} services marked scrambled from the transport");
        outcome.lists = lists;
        outcome.categories = categories;
        outcome.scrambled_marked = marked;
        outcome.read_from = Some(*carrier);
        return Ok(outcome);
    }
    Ok(outcome)
}

fn stop_if(cancel: &AtomicBool) -> Result<(), TkgsStop> {
    if cancel.load(Ordering::Relaxed) {
        Err(TkgsStop::Cancelled)
    } else {
        Ok(())
    }
}

/// Converts the table into rows, marking services the transport flags as scrambled, by service id.
pub fn fill(
    table: TkgsRead,
    scrambled: &HashMap<u16, bool>,
) -> (Vec<TkgsListRow>, Vec<TkgsCategoryRow>, usize) {
    let mut marked = 0;
    let lists = table
        .lists
        .into_iter()
        .map(|list| {
            let services = list
                .services
                .into_iter()
                .map(|service| {
                    let locked = scrambled.get(&service.service_id).copied().unwrap_or(false);
                    marked += usize::from(locked);
                    TkgsServiceRow {
                        service_id: service.service_id,
                        lcn: service.lcn,
                        video_pid: service.video_pid,
                        audio_pid: service.audio_pid,
                        frequency_mhz: service.frequency_mhz,
                        symbol_rate_ksps: service.symbol_rate_ksps,
                        polarisation: if service.polarisation == '\0' {
                            'V'
                        } else {
                            service.polarisation
                        },
                        service_type: service.service_type,
                        category: service.category,
                        scrambled: locked,
                        name: service.name,
                    }
                })
                .collect();
            TkgsListRow {
                list_id: list.list_id,
                name: list.name,
                services,
            }
        })
        .collect();
    let categories = table
        .categories
        .into_iter()
        .map(|category| TkgsCategoryRow {
            code: category.code,
            name: category.name,
        })
        .collect();
    (lists, categories, marked)
}

/// Waits for the carrier to lock; a timed-out status query is not the reader giving up.
fn locked(daemon: &TunerDaemonClient, cancel: &AtomicBool) -> Result<bool, TkgsStop> {
    let until = Instant::now() + LOCK_WITHIN;
    while Instant::now() < until {
        stop_if(cancel)?;
        match daemon.status(STATUS_WITHIN) {
            Ok(status) if status.locked => return Ok(true),
            Ok(_) => {}
            Err(e) => log::info!("tkgs: status not read: {e}"),
        }
        stop_if(cancel)?;
        std::thread::sleep(Duration::from_millis(250));
    }
    Ok(false)
}

/// Reads the mirror for a while. Service zero with all pids unknown lifts the mirror's filter so the tables
/// pass; the window is counted from the first datagram, not from the tune.
fn read(
    daemon: &TunerDaemonClient,
    cancel: &AtomicBool,
) -> Result<(TkgsRead, ServiceScan), TkgsStop> {
    let mut table = TkgsReader::new();
    let mut transport = ServiceScanner::new();
    let socket =
        Reader::open(daemon.options().mirror_udp_port(), 32_768).map_err(anyhow::Error::from)?;
    let result = (|| -> Result<(), TkgsStop> {
        daemon.set_channel(&ChannelPids::service(0))?;
        let deadline = Instant::now() + READ_FOR + STREAM_STARTS_WITHIN;
        let mut first: Option<Instant> = None;
        let mut packets = 0u64;
        while Instant::now() < deadline {
            stop_if(cancel)?;
            let Some(datagram) = socket.receive(Duration::from_millis(100)) else {
                continue;
            };
            let started = *first.get_or_insert_with(Instant::now);
            packets += 1;
            table.feed(&datagram);
            transport.feed(&datagram);
            if started.elapsed() >= READ_FOR {
                break;
            }
        }
        if packets == 0 {
            log::info!("tkgs: nothing arrived on the mirror socket");
        }
        Ok(())
    })();
    socket.close();
    result?;
    log::info!("tkgs: {} packets read", transport.result.packet_count);
    Ok((table.finish(), transport.result))
}

#[cfg(test)]
mod tests {
    use alptra_engine::daemon::tkgs::{TkgsCategory, TkgsList, TkgsService};

    use super::*;

    fn service(service_id: u16, polarisation: char) -> TkgsService {
        TkgsService {
            service_id,
            lcn: u32::from(service_id),
            video_pid: 0,
            audio_pid: 0,
            frequency_mhz: 12_000,
            symbol_rate_ksps: 27_500,
            polarisation,
            service_type: 1,
            category: 0,
            scrambled: false,
            name: format!("S{service_id}"),
        }
    }

    #[test]
    fn fill_marks_what_the_transport_says() {
        let table = TkgsRead {
            lists: vec![TkgsList {
                list_id: 7,
                name: "L".into(),
                services: vec![service(1, '\0'), service(2, 'H')],
            }],
            categories: vec![TkgsCategory {
                code: 3,
                name: "News".into(),
            }],
            sections: 4,
        };
        let scrambled = HashMap::from([(2u16, true), (1u16, false)]);
        let (lists, categories, marked) = fill(table, &scrambled);
        assert_eq!(marked, 1);
        assert_eq!(lists[0].services[0].polarisation, 'V');
        assert!(!lists[0].services[0].scrambled);
        assert!(lists[0].services[1].scrambled);
        assert_eq!(
            categories,
            vec![TkgsCategoryRow {
                code: 3,
                name: "News".into()
            }]
        );
        let outcome = TkgsOutcome {
            lists,
            ..Default::default()
        };
        assert_eq!(outcome.services(), 2);
    }
}
