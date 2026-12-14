//! SAT>IP receivers this device may use: their settings, the choice of one for a
//! service, and the program kept to that one service.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{anyhow, bail, Context, Result};
use serde_json::{Map, Value};

use super::sat_ip::{SatIpSession, SatIpSink, SatIpTune};
use super::{lock, Cancel, Log};

/// One receiver: where it is, and which of its inputs (1..255) carries which orbital position
/// (tenths of a degree, east positive).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SatIpProfile {
    pub id: String,
    pub name: String,
    pub host: String,
    pub port: i32,
    pub enabled: bool,
    pub sources: BTreeMap<i32, i32>,
    /// "auto", "dvbs" or "dvbs2".
    pub delivery: String,
}

/// The settings file, in the data folder.
pub fn sat_ip_store_file() -> PathBuf {
    crate::data_folder::root().join("satip-receivers.json")
}

struct StoreState {
    preferred: bool,
    profiles: Arc<Vec<SatIpProfile>>,
}

/// Device-only settings. Does not read or write the satellite database.
pub struct SatIpStore {
    path: PathBuf,
    state: Mutex<StoreState>,
}

fn field<'a>(node: &'a Value, name: &str) -> Result<&'a Value> {
    node.get(name).filter(|v| !v.is_null()).ok_or_else(|| anyhow!("Invalid SAT>IP settings: no {name}"))
}

fn whole(node: &Value) -> Result<i32> {
    node.as_i64().and_then(|n| i32::try_from(n).ok()).ok_or_else(|| anyhow!("Invalid SAT>IP settings: not a number"))
}

fn string(node: &Value) -> Result<String> {
    node.as_str().map(str::to_string).ok_or_else(|| anyhow!("Invalid SAT>IP settings: not a string"))
}

impl SatIpStore {
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self { path: path.into(), state: Mutex::new(StoreState { preferred: false, profiles: Arc::new(Vec::new()) }) }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn preferred(&self) -> bool {
        lock(&self.state).preferred
    }

    pub fn profiles(&self) -> Arc<Vec<SatIpProfile>> {
        lock(&self.state).profiles.clone()
    }

    pub fn has_servers(&self) -> bool {
        lock(&self.state).profiles.iter().any(|p| p.enabled)
    }

    /// Reads the file; nothing changes when there is none, and an error when it cannot be taken.
    pub fn load(&self) -> Result<()> {
        let mut state = lock(&self.state);
        if !self.path.exists() {
            return Ok(());
        }
        let text = fs::read_to_string(&self.path)?;
        let root: Value = serde_json::from_str(text.trim_start_matches('\u{feff}')).context("Invalid SAT>IP settings")?;
        if root.is_null() {
            bail!("Invalid SAT>IP settings");
        }
        if !root.is_object() {
            bail!("Invalid SAT>IP settings");
        }
        let mut list = Vec::new();
        if let Some(profiles) = root.get("profiles").filter(|v| !v.is_null()) {
            let profiles = profiles.as_array().ok_or_else(|| anyhow!("Invalid SAT>IP settings"))?;
            for p in profiles {
                let mut sources = BTreeMap::new();
                let pairs = field(p, "sources")?.as_object().ok_or_else(|| anyhow!("Invalid SAT>IP settings"))?;
                for (key, value) in pairs {
                    let orbital: i32 = key.trim().parse().map_err(|_| anyhow!("Invalid SAT>IP settings: {key}"))?;
                    if sources.insert(orbital, whole(value)?).is_some() {
                        bail!("Invalid SAT>IP settings: {key} twice");
                    }
                }
                let delivery = match p.get("delivery").filter(|v| !v.is_null()) {
                    Some(value) => string(value)?,
                    None => "auto".into(),
                };
                list.push(SatIpProfile {
                    id: string(field(p, "id")?)?,
                    name: string(field(p, "name")?)?,
                    host: string(field(p, "host")?)?,
                    port: whole(field(p, "port")?)?,
                    enabled: field(p, "enabled")?.as_bool().ok_or_else(|| anyhow!("Invalid SAT>IP settings"))?,
                    sources,
                    delivery,
                });
            }
        }
        Self::validate(&list)?;
        let preferred = match root.get("preferred").filter(|v| !v.is_null()) {
            Some(value) => value.as_bool().ok_or_else(|| anyhow!("Invalid SAT>IP settings"))?,
            None => false,
        };
        state.profiles = Arc::new(list);
        state.preferred = preferred;
        Ok(())
    }

    pub fn validate(list: &[SatIpProfile]) -> Result<()> {
        let ids: HashSet<&str> = list.iter().map(|p| p.id.as_str()).collect();
        if list.len() > 32 || ids.len() != list.len() {
            bail!("Invalid SAT>IP profiles");
        }
        for p in list {
            if p.name.trim().is_empty()
                || p.host.trim().is_empty()
                || p.host.chars().any(|c| c <= ' ' || "/?#@".contains(c))
                || !(1..=65535).contains(&p.port)
                || !matches!(p.delivery.as_str(), "auto" | "dvbs" | "dvbs2")
                || p.sources.iter().any(|(k, v)| !(-1800..=1800).contains(k) || !(1..=255).contains(v))
            {
                bail!("Invalid SAT>IP profile");
            }
        }
        Ok(())
    }

    /// Writes the file whole (a temporary file, then renamed over it).
    pub fn save(&self, profiles: &[SatIpProfile], preferred: bool) -> Result<()> {
        Self::validate(profiles)?;
        let mut state = lock(&self.state);
        let array: Vec<Value> = profiles
            .iter()
            .map(|p| {
                let sources: Map<String, Value> = p.sources.iter().map(|(k, v)| (k.to_string(), Value::from(*v))).collect();
                let mut entry = Map::new();
                entry.insert("id".into(), p.id.as_str().into());
                entry.insert("name".into(), p.name.as_str().into());
                entry.insert("host".into(), p.host.as_str().into());
                entry.insert("port".into(), p.port.into());
                entry.insert("enabled".into(), p.enabled.into());
                entry.insert("sources".into(), Value::Object(sources));
                entry.insert("delivery".into(), p.delivery.as_str().into());
                Value::Object(entry)
            })
            .collect();
        let mut root = Map::new();
        root.insert("preferred".into(), preferred.into());
        root.insert("profiles".into(), Value::Array(array));
        let full = std::path::absolute(&self.path)?;
        if let Some(folder) = full.parent() {
            fs::create_dir_all(folder)?;
        }
        let mut temp = self.path.as_os_str().to_owned();
        temp.push(".tmp");
        fs::write(&temp, serde_json::to_vec(&Value::Object(root))?)?;
        fs::rename(&temp, &self.path)?;
        state.profiles = Arc::new(profiles.to_vec());
        state.preferred = preferred;
        Ok(())
    }
}

/// The whole of a choice: every receiver tried within it.
const BUDGET: Duration = Duration::from_secs(12);

/// One receiver with one delivery system.
const ATTEMPT: Duration = Duration::from_secs(5);

/// A receiver that failed is passed over this long.
const RETRY_AFTER: Duration = Duration::from_secs(30);

/// Packets this long ago or later: the session is healthy.
const HEALTHY_WITHIN: Duration = Duration::from_secs(6);

#[derive(Default)]
struct Active {
    session: Option<Arc<SatIpSession>>,
    id: Option<String>,
    name: Option<String>,
}

/// Opens a service on the first enabled receiver that has its satellite; one at a time.
pub struct SatIpReceivers {
    store: Arc<SatIpStore>,
    sink: SatIpSink,
    log: Option<Log>,
    gate: Mutex<HashMap<String, Instant>>,
    active: Mutex<Active>,
    generation: Arc<AtomicI64>,
}

impl SatIpReceivers {
    pub fn new(store: Arc<SatIpStore>, sink: SatIpSink, log: Option<Log>) -> Self {
        Self {
            store,
            sink,
            log,
            gate: Mutex::new(HashMap::new()),
            active: Mutex::new(Active::default()),
            generation: Arc::new(AtomicI64::new(0)),
        }
    }

    pub fn active_id(&self) -> Option<String> {
        lock(&self.active).id.clone()
    }

    pub fn active_name(&self) -> Option<String> {
        lock(&self.active).name.clone()
    }

    pub fn healthy(&self) -> bool {
        lock(&self.active).session.as_ref().is_some_and(|s| {
            s.is_open() && s.last_packet_at().is_some_and(|at| at.elapsed() < HEALTHY_WITHIN)
        })
    }

    /// Tunes `service` (with its PMT pid) on `orbital`. False when no receiver could;
    /// an error when `cancel` fired or the service is not a valid one.
    pub fn open(
        &self,
        orbital: i32,
        tune: &SatIpTune,
        service: i32,
        pmt: i32,
        exclude: Option<&HashSet<String>>,
        cancel: Option<&Cancel>,
    ) -> Result<bool> {
        let token = self.generation.fetch_add(1, Ordering::SeqCst) + 1;
        let budget = Instant::now() + BUDGET;
        let cancelled = || cancel.is_some_and(Cancel::is_cancelled);
        let mut retry = lock(&self.gate);
        if cancelled() {
            bail!("cancelled");
        }
        if token != self.generation.load(Ordering::SeqCst) {
            return Ok(false);
        }
        self.close_session();
        let profiles = self.store.profiles();
        for profile in profiles.iter().filter(|p| p.enabled && !exclude.is_some_and(|e| e.contains(&p.id))) {
            if cancelled() {
                bail!("cancelled");
            }
            if Instant::now() >= budget || token != self.generation.load(Ordering::SeqCst) {
                return Ok(false);
            }
            let Some(&input) = profile.sources.get(&orbital) else { continue };
            if retry.get(&profile.id).is_some_and(|at| *at > Instant::now()) {
                continue;
            }
            let deliveries: Vec<&str> =
                if profile.delivery == "auto" { vec!["dvbs2", "dvbs"] } else { vec![profile.delivery.as_str()] };
            for delivery in deliveries {
                let program = Mutex::new(SatIpProgram::new(service, pmt)?);
                let (sink, generation) = (self.sink.clone(), self.generation.clone());
                let candidate = SatIpSession::new(Arc::new(move |bytes: &[u8]| {
                    if token == generation.load(Ordering::SeqCst) {
                        let selected = lock(&program).select(bytes);
                        sink(&selected);
                    }
                }));
                let tune = SatIpTune { source: input, delivery: delivery.into(), ..tune.clone() };
                let within = ATTEMPT.min(budget.saturating_duration_since(Instant::now()));
                match candidate.open(&profile.host, profile.port, &tune, within, cancel) {
                    Ok(()) => {
                        if token != self.generation.load(Ordering::SeqCst) {
                            candidate.dispose();
                            return Ok(false);
                        }
                        let mut active = lock(&self.active);
                        active.session = Some(candidate);
                        active.id = Some(profile.id.clone());
                        active.name = Some(profile.name.clone());
                        return Ok(true);
                    }
                    Err(_) if cancelled() => {
                        candidate.dispose();
                        bail!("cancelled");
                    }
                    Err(e) => {
                        candidate.dispose();
                        if let Some(log) = &self.log {
                            log(&format!("SAT>IP {}: {e}", profile.name));
                        }
                    }
                }
            }
            retry.insert(profile.id.clone(), Instant::now() + RETRY_AFTER);
        }
        Ok(false)
    }

    pub fn stop(&self) {
        let token = self.generation.fetch_add(1, Ordering::SeqCst) + 1;
        let _gate = lock(&self.gate);
        if token == self.generation.load(Ordering::SeqCst) {
            self.close_session();
        }
    }

    fn close_session(&self) {
        let old = {
            let mut active = lock(&self.active);
            active.id = None;
            active.name = None;
            active.session.take()
        };
        if let Some(old) = old {
            old.dispose();
        }
    }
}

/// CRC-32/MPEG-2 over `bytes`, from `crc`.
fn crc32(mut crc: u32, bytes: &[u8]) -> u32 {
    for &b in bytes {
        crc ^= (b as u32) << 24;
        for _ in 0..8 {
            crc = if crc & 0x8000_0000 != 0 { (crc << 1) ^ 0x04c1_1db7 } else { crc << 1 };
        }
    }
    crc
}

/// Keeps a multi-program transport stream to one service: the PAT is replaced by one
/// naming that service alone (its PMT pid read from the receiver's own PAT).
pub struct SatIpProgram {
    service: i32,
    pmt: i32,
    pat: Box<[u8; 4096]>,
    pat_length: usize,
    pat_expected: usize,
    counter: u8,
}

impl SatIpProgram {
    pub fn new(service: i32, pmt: i32) -> Result<Self> {
        if !(1..=65535).contains(&service) {
            bail!("Invalid satellite service");
        }
        let pmt = if pmt > 0 && pmt < 8191 { pmt } else { 8191 };
        Ok(Self { service, pmt, pat: Box::new([0; 4096]), pat_length: 0, pat_expected: 0, counter: 0 })
    }

    fn reset(&mut self) {
        self.pat_length = 0;
        self.pat_expected = 0;
    }

    fn parse(&mut self) {
        let length = self.pat_length;
        if length < 12 || self.pat[0] != 0 || self.pat[5] & 1 == 0 {
            return;
        }
        if crc32(u32::MAX, &self.pat[..length]) != 0 {
            return;
        }
        let mut k = 8;
        while k + 3 < length - 4 {
            if ((self.pat[k] as i32) << 8 | self.pat[k + 1] as i32) == self.service {
                self.pmt = ((self.pat[k + 2] as i32 & 31) << 8) | self.pat[k + 3] as i32;
            }
            k += 4;
        }
    }

    fn append(&mut self, data: &[u8]) {
        for &b in data {
            if self.pat_length == 0 && b == 255 {
                return;
            }
            if self.pat_length >= 4096 {
                self.reset();
                return;
            }
            self.pat[self.pat_length] = b;
            self.pat_length += 1;
            if self.pat_length == 3 {
                self.pat_expected = 3 + (((self.pat[1] & 15) as usize) << 8) + self.pat[2] as usize;
                if self.pat_expected > 4096 {
                    self.reset();
                    return;
                }
            }
            if self.pat_expected > 0 && self.pat_length == self.pat_expected {
                self.parse();
                self.reset();
            }
        }
    }

    fn read_pat(&mut self, packet: &[u8]) {
        let control = (packet[3] >> 4) & 3;
        if control == 0 || control == 2 {
            return;
        }
        let mut at = 4 + if control == 3 { 1 + packet[4] as usize } else { 0 };
        if at >= 188 {
            return;
        }
        if packet[1] & 64 != 0 {
            let pointer = packet[at] as usize;
            at += 1;
            if at + pointer > 188 {
                self.reset();
                return;
            }
            if self.pat_length > 0 {
                self.append(&packet[at..at + pointer]);
            }
            self.reset();
            at += pointer;
        }
        self.append(&packet[at..188]);
    }

    /// The packets with every PAT replaced by this service's own.
    pub fn select(&mut self, source: &[u8]) -> Vec<u8> {
        let mut output = source.to_vec();
        let mut at = 0;
        while at + 188 <= output.len() {
            if output[at + 1] & 31 != 0 || output[at + 2] != 0 {
                at += 188;
                continue;
            }
            let packet: [u8; 188] = output[at..at + 188].try_into().expect("188 bytes");
            self.read_pat(&packet);
            if !(1..=8190).contains(&self.pmt) {
                output[at + 1] = 0x1f;
                output[at + 2] = 255;
                at += 188;
                continue;
            }
            let (service, pmt) = (self.service, self.pmt);
            let section = [
                0,
                0xb0,
                13,
                0,
                1,
                0xc1,
                0,
                0,
                (service >> 8) as u8,
                service as u8,
                (0xe0 | (pmt >> 8)) as u8,
                pmt as u8,
            ];
            let crc = crc32(u32::MAX, &section);
            output[at..at + 188].fill(255);
            output[at] = 0x47;
            output[at + 1] = 0x40;
            output[at + 2] = 0;
            output[at + 3] = 0x10 | (self.counter & 15);
            self.counter = self.counter.wrapping_add(1);
            output[at + 4] = 0;
            output[at + 5..at + 17].copy_from_slice(&section);
            output[at + 17..at + 21].copy_from_slice(&crc.to_be_bytes());
            at += 188;
        }
        output
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn profile(id: &str) -> SatIpProfile {
        SatIpProfile {
            id: id.into(),
            name: "Box".into(),
            host: "192.168.1.20".into(),
            port: 554,
            enabled: true,
            sources: BTreeMap::from([(192, 1), (-50, 2)]),
            delivery: "auto".into(),
        }
    }

    #[test]
    fn store_round_trip_and_checks() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("satip-receivers.json");
        let store = SatIpStore::new(&path);
        store.load().unwrap();
        assert!(!store.has_servers());
        store.save(&[profile("a"), profile("b")], true).unwrap();
        let text = fs::read_to_string(&path).unwrap();
        assert!(text.starts_with(r#"{"preferred":true,"profiles":[{"id":"a","name":"Box","host":"192.168.1.20","port":554,"enabled":true,"sources":{"#));
        let again = SatIpStore::new(&path);
        again.load().unwrap();
        assert!(again.preferred() && again.has_servers());
        assert_eq!(*again.profiles(), vec![profile("a"), profile("b")]);

        assert!(store.save(&[profile("a"), profile("a")], false).is_err());
        let mut bad = profile("c");
        bad.host = "a/b".into();
        assert!(SatIpStore::validate(&[bad]).is_err());
        let mut bad = profile("c");
        bad.sources.insert(1900, 1);
        assert!(SatIpStore::validate(&[bad]).is_err());

        // A file it cannot take is an error, and what was loaded stays.
        fs::write(&path, r#"{"profiles":[{"id":"x"}]}"#).unwrap();
        assert!(again.load().is_err());
        assert_eq!(again.profiles().len(), 2);
        fs::write(&path, r#"{"profiles":[{"id":"x","name":"N","host":"h","port":1,"enabled":false,"sources":{"10":3}}]}"#)
            .unwrap();
        again.load().unwrap();
        assert_eq!(again.profiles()[0].delivery, "auto");
        assert!(!again.preferred() && !again.has_servers());
    }

    fn pat_packet(service: u16, pmt: u16) -> Vec<u8> {
        let mut section = vec![0u8, 0xb0, 17, 0, 1, 0xc1, 0, 0, 0, 0, 0xe0, 0x10];
        section.extend_from_slice(&[(service >> 8) as u8, service as u8, 0xe0 | (pmt >> 8) as u8, pmt as u8]);
        let crc = crc32(u32::MAX, &section);
        section.extend_from_slice(&crc.to_be_bytes());
        let mut packet = vec![0x47, 0x40, 0, 0x10, 0];
        packet.extend_from_slice(&section);
        packet.resize(188, 255);
        packet
    }

    #[test]
    fn the_pat_names_one_service() {
        assert!(SatIpProgram::new(0, 100).is_err());
        let mut program = SatIpProgram::new(0x1234, 0);
        let program = program.as_mut().unwrap();
        let mut other = vec![0u8; 188];
        other[0] = 0x47;
        other[1] = 0x01;
        let mut input = pat_packet(0x1234, 0x0abc);
        input.extend_from_slice(&other);
        let output = program.select(&input);
        assert_eq!(&output[188..], &other[..]);
        let section = &output[5..17];
        assert_eq!(section, &[0, 0xb0, 13, 0, 1, 0xc1, 0, 0, 0x12, 0x34, 0xe0 | 0x0a, 0xbc]);
        assert_eq!(crc32(u32::MAX, &output[5..21]), 0);
        assert_eq!(output[3], 0x10);
        assert!(output[21..188].iter().all(|b| *b == 255));
        assert_eq!(program.select(&pat_packet(0x1234, 0x0abc))[3], 0x11);

        // No PMT known: the PAT is turned into a null packet.
        let mut unknown = SatIpProgram::new(0x9999, 0).unwrap();
        let output = unknown.select(&pat_packet(0x1234, 0x0abc));
        assert_eq!((output[1], output[2]), (0x1f, 255));
    }
}
