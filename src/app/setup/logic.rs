//! Setup decisions independent of the window: usage, steps, dish dropdown options, manual satellites, and the
//! results of a scan or an operator list read.

use std::collections::HashMap;

use alptra_engine::catalog::models::{Satellite, TkgsListRow, TkgsServiceRow, Transponder};
use alptra_engine::catalog::satellites::{self, CatalogSatellite, TURKSAT_ORBITAL_TENTHS};
use alptra_engine::catalog::scan_merge::{ScanChannelRow, ShownListEntry};
use alptra_engine::catalog::tkgs_store::{TkgsCarrier, TkgsCategoryRow};
use alptra_engine::daemon::scan::ServiceScan;
use alptra_engine::daemon::tkgs::TkgsRead;

use crate::i18n::{f, t};

/// What the app is used for, as stored: flags, 1 satellite, 2 internet channels.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::app) struct Usage(pub u8);

impl Usage {
    pub const NONE: Self = Self(0);
    pub const SATELLITE: Self = Self(1);
    pub const INTERNET: Self = Self(2);
    pub const BOTH: Self = Self(3);

    pub fn satellite(self) -> bool {
        self.0 & 1 != 0
    }

    pub fn internet(self) -> bool {
        self.0 & 2 != 0
    }
}

/// The stored usage; else derived from the lists, plus whether to store it; else none, which opens the setup.
pub(super) fn decide_usage(stored: i32, satellite_channels: usize, internet: bool) -> (Usage, bool) {
    if (1..=3).contains(&stored) {
        return (Usage(stored as u8), false);
    }
    let found = Usage(u8::from(satellite_channels > 0) | if internet { 2 } else { 0 });
    (found, found != Usage::NONE)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Step {
    Welcome,
    Usage,
    Receiver,
    Satellite,
    Channels,
    Internet,
    Done,
}

pub(super) fn steps(usage: Usage) -> Vec<Step> {
    let mut steps = vec![Step::Welcome, Step::Usage];
    if usage.satellite() {
        steps.extend([Step::Receiver, Step::Satellite, Step::Channels]);
    }
    if usage.internet() {
        steps.push(Step::Internet);
    }
    steps.push(Step::Done);
    steps
}

/// Orbital positions most dishes here point at, offered first when nothing is added yet.
const USUAL: [i32; 5] = [TURKSAT_ORBITAL_TENTHS, 130, 192, 70, 160];

/// The catalogue entry offered: the home country's satellite, then the usual ones, then any; never one added.
pub(super) fn offered_satellite(all: &[CatalogSatellite], installed: &[i32], home: Option<i32>) -> usize {
    let usual = home.into_iter().chain(USUAL);
    let free = |at: &usize| !installed.contains(&all[*at].orbital_tenths);
    usual
        .filter_map(|position| all.iter().position(|s| s.orbital_tenths == position))
        .find(free)
        .or_else(|| (0..all.len()).find(free))
        .unwrap_or(0)
}

/// A catalogue entry as the dropdown lists it, marked if already added.
pub(super) fn satellite_label(entry: &CatalogSatellite, installed: &[i32]) -> String {
    if installed.contains(&entry.orbital_tenths) { format!("{entry}  ✓") } else { entry.to_string() }
}

/// DiSEqC dropdown options by stored port: none, then the switch's LNB inputs.
pub(super) const PORT_CHOICES: [&str; 5] = ["None (single LNB)", "LNB 1", "LNB 2", "LNB 3", "LNB 4"];

/// None for the first satellite; after that, the next LNB after those in use.
pub(super) fn default_port(installed: &[u32]) -> u32 {
    match installed.iter().max() {
        None => 0,
        Some(&highest) => (highest.max(1) + 1).min(4),
    }
}

/// LNBs offered for a manual satellite; the last one sets the oscillators manually.
pub(super) const LNBS: [(&str, u32, u32, u32); 5] = [
    ("Universal (9750 / 10600 MHz)", 9750, 10600, 11700),
    ("Single band, 9750 MHz", 9750, 0, 0),
    ("Single band, 10600 MHz", 10600, 0, 0),
    ("Single band, 10750 MHz", 10750, 0, 0),
    ("Other: set the oscillators", 9750, 10600, 11700),
];

/// The manual satellite form's fields.
#[derive(Clone, Debug, Default)]
pub(super) struct ByHand {
    pub name: String,
    pub degrees: String,
    pub west: bool,
    pub lnb: usize,
    pub low: String,
    pub high: String,
    pub switch: String,
}

impl ByHand {
    pub fn new() -> Self {
        Self { degrees: "0".into(), low: "9750".into(), high: "10600".into(), switch: "11700".into(), ..Self::default() }
    }
}

fn number(text: &str) -> f64 {
    text.trim().replace(',', ".").parse::<f64>().ok().filter(|v| v.is_finite()).unwrap_or(0.0)
}

/// The satellite the form describes, or why it cannot be added.
pub(super) fn by_hand_satellite(form: &ByHand, taken: &[i32]) -> Result<CatalogSatellite, String> {
    let degrees = number(&form.degrees).clamp(0.0, 180.0);
    let tenths = (degrees * 10.0).round() as i32 * if form.west { -1 } else { 1 };
    let (_, mut low, mut high, mut switch) = LNBS[form.lnb.min(LNBS.len() - 1)];
    if form.lnb == LNBS.len() - 1 {
        let oscillator = |text: &str| number(text).clamp(0.0, 15_000.0) as u32;
        (low, high, switch) = (oscillator(&form.low), oscillator(&form.high), oscillator(&form.switch));
    }
    let name = form.name.trim();
    if name.is_empty() {
        return Err(t("Give the satellite a name.").into());
    }
    if low == 0 {
        return Err(t("The LNB needs a low band oscillator.").into());
    }
    if taken.contains(&tenths) {
        return Err(f("A satellite at {0} is already added.", &[&satellites::format_position(tenths)]));
    }
    Ok(CatalogSatellite {
        name: name.to_owned(),
        orbital_tenths: tenths,
        lnb_low_mhz: low,
        lnb_high_mhz: high,
        lnb_switch_mhz: if high == 0 { 0 } else { switch },
        transponders: Vec::new(),
    })
}

/// The satellite at the operator's position, where its list is offered.
pub(super) fn turksat(dishes: &[Satellite]) -> Option<&Satellite> {
    dishes.iter().find(|dish| dish.orbital_tenths == TURKSAT_ORBITAL_TENTHS)
}

// --- operator's list ---

/// Result of one operator list read.
#[derive(Clone, Debug, Default)]
pub(super) struct TkgsOutcome {
    pub lists: Vec<TkgsListRow>,
    pub categories: Vec<TkgsCategoryRow>,
    pub sections: usize,
    pub scrambled_marked: usize,
    pub read_from: Option<TkgsCarrier>,
}

impl TkgsOutcome {
    pub fn services(&self) -> usize {
        self.lists.iter().map(|list| list.services.len()).sum()
    }
}

/// The table as rows, marked scrambled when the transport says so: the table itself has no such flag.
pub(super) fn tkgs_rows(table: &TkgsRead, transport: &ServiceScan) -> (Vec<TkgsListRow>, Vec<TkgsCategoryRow>, usize) {
    let mut scrambled: HashMap<u16, bool> = HashMap::new();
    for service in &transport.services {
        *scrambled.entry(service.service_id).or_default() |= service.scrambled;
    }
    let mut marked = 0;
    let lists = table
        .lists
        .iter()
        .map(|list| TkgsListRow {
            list_id: list.list_id,
            name: list.name.clone(),
            services: list
                .services
                .iter()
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
                        polarisation: if service.polarisation == '\0' { 'V' } else { service.polarisation },
                        service_type: service.service_type,
                        category: service.category,
                        scrambled: locked,
                        name: service.name.clone(),
                    }
                })
                .collect(),
        })
        .collect();
    let categories =
        table.categories.iter().map(|c| TkgsCategoryRow { code: c.code, name: c.name.clone() }).collect();
    (lists, categories, marked)
}

/// "11916 MHz V 30000 ksps", where the reading is.
pub(super) fn carrier_text(carrier: &TkgsCarrier) -> String {
    format!("{} MHz {} {} ksps", carrier.frequency_mhz, carrier.polarisation, carrier.symbol_rate_ksps)
}

// --- scan ---

/// Progress of one carrier in a scan.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Stage {
    Waiting,
    Tuning,
    Reading,
    Done,
    NoSignal,
    Unreachable,
    Failed,
}

#[derive(Clone, Debug)]
pub(super) struct CarrierRow {
    pub carrier: Transponder,
    pub stage: Stage,
    pub snr_db: f64,
    pub radio: usize,
    pub scrambled: usize,
    /// A carrier announced by the network that the database does not have.
    pub from_network: bool,
    pub channels: Vec<ScanChannelRow>,
}

impl CarrierRow {
    pub fn new(carrier: Transponder) -> Self {
        Self {
            carrier,
            stage: Stage::Waiting,
            snr_db: 0.0,
            radio: 0,
            scrambled: 0,
            from_network: false,
            channels: Vec::new(),
        }
    }

    pub fn title(&self) -> String {
        format!(
            "{} MHz {}  ·  {} ksps",
            self.carrier.frequency_mhz, self.carrier.polarisation, self.carrier.symbol_rate_ksps
        )
    }

    pub fn state(&self) -> String {
        match self.stage {
            Stage::Waiting => t("Waiting").into(),
            Stage::Tuning => t("Tuning").into(),
            Stage::Reading => f("Reading, SNR {0} dB", &[&format!("{:.1}", self.snr_db)]),
            Stage::NoSignal => t("No signal on this carrier").into(),
            Stage::Unreachable => t("outside what this dish can reach").into(),
            Stage::Failed => t("This carrier could not be read").into(),
            Stage::Done => format!(
                "{}  ·  {}  ·  {}",
                f("SNR {0} dB", &[&format!("{:.1}", self.snr_db)]),
                f("{0} radio", &[&self.radio]),
                f("{0} scrambled", &[&self.scrambled])
            ),
        }
    }
}

/// A scan in progress or finished; `next` is where a paused one resumes.
#[derive(Clone, Debug, Default)]
pub(super) struct SearchOutcome {
    pub rows: Vec<CarrierRow>,
    pub added_carriers: usize,
    pub network_name: String,
    pub next: usize,
}

impl SearchOutcome {
    pub fn new(carriers: Vec<Transponder>) -> Self {
        Self { rows: carriers.into_iter().map(CarrierRow::new).collect(), ..Self::default() }
    }

    fn channels(&self) -> impl Iterator<Item = &ScanChannelRow> {
        self.rows.iter().flat_map(|row| &row.channels)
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

    /// Carriers scanned, whatever they yielded.
    pub fn finished(&self) -> usize {
        self.rows.iter().filter(|r| !matches!(r.stage, Stage::Waiting | Stage::Tuning | Stage::Reading)).count()
    }
}

/// Takes the services named in this carrier's PAT that have video or audio.
pub(super) fn collect(row: &mut CarrierRow, scan: &ServiceScan) {
    for service in scan.on_this_carrier().filter(|s| s.has_video || s.has_audio) {
        row.channels.push(ScanChannelRow::from_scanned(row.carrier.position, service));
        row.radio += usize::from(service.is_radio());
        row.scrambled += usize::from(service.scrambled);
    }
    row.stage = Stage::Done;
}

/// Adds carriers the network announced at this dish's position that the scan does not have yet.
pub(super) fn follow_network(outcome: &mut SearchOutcome, scan: &ServiceScan, satellite: &Satellite) {
    outcome.network_name = scan.network_name.clone();
    let wanted = satellite.orbital_tenths.abs();
    for announced in &scan.network_transponders {
        let at = announced.orbital_tenths as i32;
        if wanted != 0 && at != 0 && (at - wanted).abs() > 5 {
            continue;
        }
        let known = outcome.rows.iter().any(|row| {
            row.carrier.frequency_mhz == announced.frequency_mhz && row.carrier.polarisation == announced.polarisation
        });
        if known {
            continue;
        }
        let carrier = Transponder {
            satellite_id: satellite.id,
            position: -1,
            frequency_mhz: announced.frequency_mhz,
            symbol_rate_ksps: announced.symbol_rate_ksps,
            polarisation: announced.polarisation,
        };
        outcome.added_carriers += 1;
        outcome.rows.push(CarrierRow { from_network: true, ..CarrierRow::new(carrier) });
    }
}

/// Whether a channel is offered: scrambled ones are skipped when only free ones are wanted.
pub(super) fn offered(channel: &ScanChannelRow, free_only: bool) -> bool {
    !(free_only && channel.scrambled)
}

/// The shown list's entry for a carrier's channel.
pub(super) fn shown_entry(row: &CarrierRow, channel: &ScanChannelRow) -> ShownListEntry {
    ShownListEntry {
        service_id: channel.service_id,
        video_pid: channel.video_pid,
        audio_pid: channel.audio_pid,
        frequency_mhz: row.carrier.frequency_mhz,
        symbol_rate_ksps: row.carrier.symbol_rate_ksps,
        polarisation: row.carrier.polarisation,
        service_type: channel.service_type,
        scrambled: channel.scrambled,
        name: channel.name.clone(),
    }
}

/// Seconds per carrier, and the extra for reading the network's own list on the first one.
pub(super) const CARRIER_SECONDS: usize = 5;
pub(super) const NETWORK_EXTRA_SECONDS: usize = 12;

pub(super) fn estimate(carriers: usize, network: bool) -> String {
    let seconds = carriers * CARRIER_SECONDS + if network { NETWORK_EXTRA_SECONDS } else { 0 };
    let mut text = if seconds >= 120 {
        f("About {0} minutes.", &[&seconds.div_ceil(60)])
    } else {
        f("About {0} seconds.", &[&seconds])
    };
    if network {
        text.push(' ');
        text.push_str(&f(
            "Network search can announce more; each additional transponder adds about {0} seconds.",
            &[&CARRIER_SECONDS],
        ));
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;
    use alptra_engine::catalog::models::TkgsMode;
    use alptra_engine::daemon::scan::{NetworkTransponder, ScannedService};
    use alptra_engine::daemon::tkgs::{TkgsCategory, TkgsList, TkgsService};

    fn entry(name: &str, tenths: i32) -> CatalogSatellite {
        CatalogSatellite {
            name: name.into(),
            orbital_tenths: tenths,
            lnb_low_mhz: 9750,
            lnb_high_mhz: 10600,
            lnb_switch_mhz: 11700,
            transponders: Vec::new(),
        }
    }

    fn dish(tenths: i32) -> Satellite {
        Satellite {
            id: 7,
            name: "Dish".into(),
            orbital_tenths: tenths,
            diseqc_port: 0,
            lnb_low_mhz: 9750,
            lnb_high_mhz: 10600,
            lnb_switch_mhz: 11700,
            diseqc_uncommitted: 0,
            tone_burst: 0,
            diseqc_repeat: 0,
            tone_mode: 0,
            lnb_power: 1,
            tkgs_mode: TkgsMode::Off,
            selected_tkgs_list: 0,
        }
    }

    fn service(id: u16, video: bool, audio: bool, scrambled: bool) -> ScannedService {
        ScannedService {
            service_id: id,
            pmt_pid: 0x100,
            video_pid: if video { 0x101 } else { 0x1FFF },
            audio_pid: if audio { 0x102 } else { 0x1FFF },
            teletext_pid: 0x1FFF,
            service_type: if video { 1 } else { 2 },
            video_stream_type: 0,
            audio_stream_type: 0,
            has_video: video,
            has_audio: audio,
            scrambled,
            ca_system_id: 0,
            ca_pid: 0x1FFF,
            on_this_transport: true,
            name: format!("S{id}"),
            provider: String::new(),
        }
    }

    fn carrier(frequency: u32, polarisation: char) -> Transponder {
        Transponder { satellite_id: 7, position: 0, frequency_mhz: frequency, symbol_rate_ksps: 27500, polarisation }
    }

    #[test]
    fn usage_follows_the_store_then_the_lists() {
        assert_eq!(decide_usage(2, 10, false), (Usage::INTERNET, false));
        assert_eq!(decide_usage(0, 0, false), (Usage::NONE, false));
        assert_eq!(decide_usage(0, 5, false), (Usage::SATELLITE, true));
        assert_eq!(decide_usage(9, 5, true), (Usage::BOTH, true));
        assert_eq!(decide_usage(0, 0, true), (Usage::INTERNET, true));
    }

    #[test]
    fn steps_follow_the_usage() {
        assert_eq!(steps(Usage::NONE), [Step::Welcome, Step::Usage, Step::Done]);
        assert_eq!(steps(Usage::INTERNET), [Step::Welcome, Step::Usage, Step::Internet, Step::Done]);
        assert_eq!(steps(Usage::BOTH).len(), 7);
    }

    #[test]
    fn the_satellite_offered_skips_those_added() {
        let all = [entry("A", 70), entry("T", 420), entry("H", 130), entry("X", 282)];
        assert_eq!(offered_satellite(&all, &[], None), 1);
        assert_eq!(offered_satellite(&all, &[], Some(282)), 3);
        assert_eq!(offered_satellite(&all, &[420], None), 2);
        assert_eq!(offered_satellite(&all, &[420, 130, 70], None), 3);
        assert_eq!(offered_satellite(&all, &[420, 130, 70, 282], None), 0);
        assert!(satellite_label(&all[1], &[420]).ends_with("  ✓"));
    }

    #[test]
    fn the_port_offered_follows_those_in_use() {
        assert_eq!(default_port(&[]), 0);
        assert_eq!(default_port(&[0]), 2);
        assert_eq!(default_port(&[1]), 2);
        assert_eq!(default_port(&[1, 3]), 4);
        assert_eq!(default_port(&[4]), 4);
    }

    #[test]
    fn a_satellite_by_hand_is_checked() {
        let mut form = ByHand::new();
        assert!(by_hand_satellite(&form, &[]).is_err());
        form.name = "  Own  ".into();
        form.degrees = "4,8".into();
        form.west = true;
        let made = by_hand_satellite(&form, &[]).unwrap();
        assert_eq!((made.name.as_str(), made.orbital_tenths, made.lnb_switch_mhz), ("Own", -48, 11700));
        assert!(by_hand_satellite(&form, &[-48]).is_err());
        form.lnb = 2;
        let single = by_hand_satellite(&form, &[]).unwrap();
        assert_eq!((single.lnb_low_mhz, single.lnb_high_mhz, single.lnb_switch_mhz), (10600, 0, 0));
        form.lnb = 4;
        form.low = "0".into();
        assert!(by_hand_satellite(&form, &[]).is_err());
    }

    #[test]
    fn the_operator_list_is_marked_from_the_transport() {
        let table = TkgsRead {
            lists: vec![TkgsList {
                list_id: 1,
                name: "Main".into(),
                services: vec![
                    TkgsService { service_id: 10, polarisation: '\0', name: "A".into(), ..Default::default() },
                    TkgsService { service_id: 11, polarisation: 'H', name: "B".into(), ..Default::default() },
                ],
            }],
            categories: vec![TkgsCategory { code: 3, name: "News".into() }],
            sections: 4,
        };
        let transport = ServiceScan { services: vec![service(11, true, true, true)], ..Default::default() };
        let (lists, categories, marked) = tkgs_rows(&table, &transport);
        assert_eq!(marked, 1);
        assert_eq!(lists[0].services[0].polarisation, 'V');
        assert!(!lists[0].services[0].scrambled && lists[0].services[1].scrambled);
        assert_eq!(categories, [TkgsCategoryRow { code: 3, name: "News".into() }]);
    }

    #[test]
    fn a_carrier_keeps_what_has_a_picture_or_a_sound() {
        let scan = ServiceScan {
            services: vec![service(1, true, true, false), service(2, false, true, true), service(3, false, false, false)],
            ..Default::default()
        };
        let mut row = CarrierRow::new(carrier(11000, 'V'));
        collect(&mut row, &scan);
        assert_eq!(row.stage, Stage::Done);
        assert_eq!(row.channels.len(), 2);
        assert_eq!((row.radio, row.scrambled), (1, 1));
        assert!(offered(&row.channels[0], true) && !offered(&row.channels[1], true));
    }

    #[test]
    fn the_network_adds_only_new_carriers_at_this_position() {
        let mut outcome = SearchOutcome::new(vec![carrier(11000, 'V')]);
        let announced = |frequency, polarisation, tenths| NetworkTransponder {
            frequency_mhz: frequency,
            symbol_rate_ksps: 30000,
            polarisation,
            orbital_tenths: tenths,
            east: true,
            transport_stream_id: 0,
        };
        let scan = ServiceScan {
            network_transponders: vec![
                announced(11000, 'V', 420),
                announced(11050, 'H', 422),
                announced(11100, 'H', 310),
            ],
            network_name: "Net".into(),
            ..Default::default()
        };
        follow_network(&mut outcome, &scan, &dish(420));
        assert_eq!(outcome.rows.len(), 2);
        assert_eq!(outcome.added_carriers, 1);
        assert!(outcome.rows[1].from_network && outcome.rows[1].carrier.position == -1);
        assert_eq!(outcome.network_name, "Net");
    }
}
