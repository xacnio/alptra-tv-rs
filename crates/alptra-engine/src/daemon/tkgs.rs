//! The operator's channel list (TKGS): Türksat's private table 0xA7 on pid 8181, matching the native `dtv_tkgs.c`.
//! The record layouts are non-standard, recovered from the vendor library and checked against a real receiver.

use crate::text::decode_dtv;

pub const TKGS_PID: u16 = 8181;

const TABLE_ID: u8 = 0xA7;
const MAX_SECTION: usize = 4096;
const MAX_SECTIONS_PER_LIST: usize = 32;
const MAX_LISTS: usize = 16;
const MAX_SERVICES: usize = 700;
const MAX_CATEGORIES: usize = 32;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TkgsService {
    pub service_id: u16,
    /// The operator's on-screen number.
    pub lcn: u32,
    pub video_pid: u16,
    pub audio_pid: u16,
    /// Zero when the list did not say.
    pub frequency_mhz: u32,
    pub symbol_rate_ksps: u32,
    pub polarisation: char,
    /// 0x19 HD, 0x16 SD, 0x01 TV, 0x02 radio, 0x0C data carousel.
    pub service_type: u8,
    pub category: u16,
    /// TKGS has no scrambled flag; filled in from SDT and corrected from the PMT.
    pub scrambled: bool,
    pub name: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TkgsCategory {
    pub code: u16,
    pub name: String,
}

#[derive(Clone, Debug, Default)]
pub struct TkgsList {
    pub list_id: u32,
    pub name: String,
    pub services: Vec<TkgsService>,
}

#[derive(Clone, Debug, Default)]
pub struct TkgsRead {
    pub lists: Vec<TkgsList>,
    pub categories: Vec<TkgsCategory>,
    pub sections: usize,
}

/// Sections grouped by table id extension: one pid carries one table per region or provider.
struct Bucket {
    extension: u16,
    version: u8,
    last_section: usize,
    have_last: bool,
    complete: bool,
    payload: Vec<Option<Vec<u8>>>,
}

pub struct TkgsReader {
    buckets: Vec<Bucket>,
    section: Box<[u8; MAX_SECTION]>,
    length: usize,
    expected: usize,
    pub result: TkgsRead,
}

impl Default for TkgsReader {
    fn default() -> Self {
        Self::new()
    }
}

impl TkgsReader {
    pub fn new() -> Self {
        Self {
            buckets: Vec::new(),
            section: Box::new([0; MAX_SECTION]),
            length: 0,
            expected: 0,
            result: TkgsRead::default(),
        }
    }

    pub fn feed(&mut self, data: &[u8]) {
        for packet in data.as_chunks::<188>().0 {
            if packet[0] != 0x47 {
                continue;
            }
            let pid = (((packet[1] & 0x1F) as u16) << 8) | packet[2] as u16;
            if pid != TKGS_PID {
                continue;
            }
            let control = (packet[3] >> 4) & 3;
            if control == 0 || control == 2 {
                continue;
            }
            let mut pos = 4;
            if control == 3 {
                pos += 1 + packet[4] as usize;
                if pos >= packet.len() {
                    continue;
                }
            }
            self.payload(&packet[pos..], packet[1] & 0x40 != 0);
        }
    }

    fn complete_section(&mut self) {
        if self.section[0] == TABLE_ID {
            let bytes = self.section[..self.length].to_vec();
            self.file_section(&bytes);
            self.result.sections += 1;
        }
    }

    fn payload(&mut self, mut payload: &[u8], starts: bool) {
        if starts {
            if payload.is_empty() {
                return;
            }
            let pointer = payload[0] as usize;
            if self.length > 0 && pointer > 0 && pointer < payload.len() {
                let take = pointer.min(MAX_SECTION - self.length);
                self.section[self.length..self.length + take].copy_from_slice(&payload[1..1 + take]);
                self.length += take;
            }
            if self.expected > 0 && self.length == self.expected {
                self.complete_section();
            }
            self.length = 0;
            self.expected = 0;
            if 1 + pointer >= payload.len() {
                return;
            }
            payload = &payload[1 + pointer..];
        }
        while !payload.is_empty() {
            if self.length == 0 && payload.len() >= 3 {
                self.expected = 3 + ((((payload[1] & 0x0F) as usize) << 8) | payload[2] as usize);
                if self.expected > MAX_SECTION {
                    self.expected = 0;
                    return;
                }
            }
            let need = if self.expected > 0 { self.expected - self.length } else { 3 - self.length };
            let taken = payload.len().min(need);
            self.section[self.length..self.length + taken].copy_from_slice(&payload[..taken]);
            self.length += taken;
            payload = &payload[taken..];
            if self.length >= 3 && self.expected == 0 {
                self.expected = 3 + ((((self.section[1] & 0x0F) as usize) << 8) | self.section[2] as usize);
                if self.expected > MAX_SECTION {
                    self.length = 0;
                    self.expected = 0;
                    return;
                }
            }
            if self.expected > 0 && self.length == self.expected {
                self.complete_section();
                self.length = 0;
                self.expected = 0;
            }
        }
    }

    /// Private section form: id, length, extension, version, number, last, payload, CRC.
    fn file_section(&mut self, section: &[u8]) {
        if section.len() < 12 || section[1] & 0x80 == 0 {
            return;
        }
        let extension = u16::from_be_bytes([section[3], section[4]]);
        let version = (section[5] >> 1) & 0x1F;
        let current = section[5] & 0x01 != 0;
        let number = section[6] as usize;
        let last = section[7] as usize;
        if !current || last >= MAX_SECTIONS_PER_LIST || number > last {
            return;
        }
        let start = 8;
        let end = section.len() - 4;
        if end <= start {
            return;
        }
        let index = match self.buckets.iter().position(|b| b.extension == extension) {
            Some(index) => index,
            None => {
                if self.buckets.len() >= MAX_LISTS {
                    return;
                }
                self.buckets.push(Bucket {
                    extension,
                    version,
                    last_section: 0,
                    have_last: false,
                    complete: false,
                    payload: vec![None; MAX_SECTIONS_PER_LIST],
                });
                self.buckets.len() - 1
            }
        };
        let bucket = &mut self.buckets[index];
        if bucket.complete {
            return;
        }
        // A new version is a different list.
        if bucket.have_last && bucket.version != version {
            bucket.payload.iter_mut().for_each(|p| *p = None);
            bucket.version = version;
            bucket.have_last = false;
        }
        bucket.last_section = last;
        bucket.have_last = true;
        if bucket.payload[number].is_some() {
            return;
        }
        bucket.payload[number] = Some(section[start..end].to_vec());
        if bucket.payload[..=bucket.last_section].iter().all(Option::is_some) {
            bucket.complete = true;
        }
    }

    /// Builds the lists once the reading window has closed. A table with
    /// sections missing is still read, as the native reader does.
    pub fn finish(mut self) -> TkgsRead {
        let buckets = std::mem::take(&mut self.buckets);
        for bucket in &buckets {
            if !bucket.have_last || self.result.lists.len() >= MAX_LISTS {
                continue;
            }
            let blob: Vec<u8> = bucket.payload.iter().flatten().flatten().copied().collect();
            if blob.is_empty() {
                continue;
            }
            self.build(bucket.extension, &blob);
        }
        self.result
    }

    fn build(&mut self, extension: u16, blob: &[u8]) {
        if self.result.categories.is_empty() {
            self.result.categories = read_categories(blob);
        }
        let pids = read_pids(blob);
        let services = read_services(blob, &pids);
        if services.is_empty() {
            return;
        }
        let name = list_name(blob);
        // Each named ordering profile (HD, SD) is a list of its own.
        let mut written = 0u32;
        for profile in read_profiles(blob) {
            let mut list = TkgsList {
                list_id: extension as u32 + written + 1,
                name: format!("{name} ({})", profile.name),
                services: Vec::new(),
            };
            for &(position, base_lcn) in &profile.entries {
                if base_lcn == 0 {
                    continue;
                }
                let Some(service) = services.iter().find(|s| s.lcn != 0 && s.lcn == base_lcn) else { continue };
                list.services.push(TkgsService { lcn: position, scrambled: false, ..service.clone() });
                if list.services.len() >= MAX_SERVICES {
                    break;
                }
            }
            if list.services.is_empty() {
                continue;
            }
            self.result.lists.push(list);
            written += 1;
        }
        if written == 0 {
            self.result.lists.push(TkgsList { list_id: extension as u32, name, services });
        }
    }
}

/// Bounds-checked byte; out of range reads as a value that matches no marker.
fn at(blob: &[u8], index: usize) -> Option<u8> {
    blob.get(index).copied()
}

fn is_tur(blob: &[u8], index: usize) -> bool {
    blob.get(index..index + 3) == Some(b"TUR")
}

/// The title: "TUR", a length, then that many bytes, the one holding "Listesi".
fn list_name(blob: &[u8]) -> String {
    let mut i = 0;
    while i + 4 < blob.len() {
        if is_tur(blob, i) {
            let length = blob[i + 3] as usize;
            let start = i + 4;
            if length != 0 && start + length <= blob.len() {
                let text = text(&blob[start..start + length]);
                if text.contains("Listesi") {
                    return text;
                }
            }
        }
        i += 1;
    }
    "TKGS".into()
}

struct PidRecord {
    service_id: u16,
    video_pid: u16,
    audio_pid: u16,
    base_lcn: u32,
}

/// `02 80 len`, service id, `01`, clock entry, then `00 00 type pid` per stream;
/// the base channel number sits in the two bytes before the marker.
fn read_pids(blob: &[u8]) -> Vec<PidRecord> {
    let mut records = Vec::new();
    let mut i = 0;
    while records.len() < MAX_SERVICES && i + 3 <= blob.len() {
        if blob[i] != 0x02 || blob[i + 1] != 0x80 {
            i += 1;
            continue;
        }
        let length = blob[i + 2] as usize;
        let end = i + 3 + length;
        if length < 8 || end > blob.len() || blob[i + 5] != 0x01 {
            i += 1;
            continue;
        }
        let mut record = PidRecord {
            service_id: u16::from_be_bytes([blob[i + 3], blob[i + 4]]),
            video_pid: 0,
            audio_pid: 0,
            base_lcn: 0,
        };
        if i >= 2 {
            let number = u16::from_be_bytes([blob[i - 2], blob[i - 1]]) as u32;
            if (1..=2000).contains(&number) {
                record.base_lcn = number;
            }
        }
        let mut p = i + 10;
        while p + 5 <= end {
            if blob[p] != 0 || blob[p + 1] != 0 {
                break;
            }
            let kind = blob[p + 2];
            let pid = u16::from_be_bytes([blob[p + 3], blob[p + 4]]);
            if record.video_pid == 0 && is_video(kind) {
                record.video_pid = pid;
            } else if record.audio_pid == 0 && is_audio(kind) {
                record.audio_pid = pid;
            }
            p += 5;
        }
        records.push(record);
        i = end;
    }
    records
}

/// 0x92 records: code, "TUR", name. The length must account for exactly these fields.
fn read_categories(blob: &[u8]) -> Vec<TkgsCategory> {
    let mut categories: Vec<TkgsCategory> = Vec::new();
    let mut i = 0;
    while i + 2 <= blob.len() && categories.len() < MAX_CATEGORIES {
        let length = blob[i + 1] as usize;
        if blob[i] != 0x92 || length < 7 || i + 2 + length > blob.len() || !is_tur(blob, i + 4) {
            i += 1;
            continue;
        }
        let name_length = blob[i + 7] as usize;
        if name_length == 0 || length != 6 + name_length {
            i += 1;
            continue;
        }
        let code = u16::from_be_bytes([blob[i + 2], blob[i + 3]]);
        if categories.iter().all(|c| c.code != code) {
            categories.push(TkgsCategory { code, name: text(&blob[i + 8..i + 8 + name_length]) });
        }
        i += 2 + length;
    }
    categories
}

struct Profile {
    name: String,
    entries: Vec<(u32, u32)>,
}

/// A 0x93 record names a profile; the 0x94 records after it map positions to base numbers.
fn read_profiles(blob: &[u8]) -> Vec<Profile> {
    let mut profiles = Vec::new();
    let mut i = 0;
    while i + 2 <= blob.len() {
        if blob[i] != 0x93 {
            i += 1;
            continue;
        }
        let length = blob[i + 1] as usize;
        if length < 4 || i + 2 + length > blob.len() || !is_tur(blob, i + 2) {
            i += 1;
            continue;
        }
        let name_length = blob[i + 5] as usize;
        if name_length == 0 || 4 + name_length > length {
            i += 1;
            continue;
        }
        let mut profile = Profile { name: text(&blob[i + 6..i + 6 + name_length]), entries: Vec::new() };
        i += 2 + length;
        while i + 6 <= blob.len() && blob[i] == 0x94 && blob[i + 1] == 0x04 {
            profile.entries.push((
                u16::from_be_bytes([blob[i + 2], blob[i + 3]]) as u32,
                u16::from_be_bytes([blob[i + 4], blob[i + 5]]) as u32,
            ));
            i += 6;
        }
        if !profile.entries.is_empty() {
            profiles.push(profile);
        }
    }
    profiles
}

/// Service records grouped by carrier: a satellite delivery descriptor starts a group.
fn read_services(blob: &[u8], pids: &[PidRecord]) -> Vec<TkgsService> {
    let mut services: Vec<TkgsService> = Vec::new();
    let (mut frequency, mut symbol_rate, mut polarisation) = (0u32, 0u32, '\0');
    let mut i = 0;
    while services.len() < MAX_SERVICES && i + 8 <= blob.len() {
        if blob[i] == 0x43 && blob[i + 1] == 0x0B && i + 13 <= blob.len() {
            let carrier = bcd(blob, i + 2, 4) / 100;
            let rate = (bcd(blob, i + 9, 3) * 10 + (blob[i + 12] >> 4) as u32) / 10;
            if (10_000..=13_000).contains(&carrier) && (1_000..=45_000).contains(&rate) {
                frequency = carrier;
                symbol_rate = rate;
                polarisation = if (blob[i + 8] >> 5) & 1 != 0 { 'V' } else { 'H' };
                i += 13;
                continue;
            }
        }
        if at(blob, i + 3) != Some(0x80) || at(blob, i + 5) != Some(0x48) {
            i += 1;
            continue;
        }
        let outer = blob[i + 4] as usize;
        let descriptor_length = blob[i + 6] as usize;
        let end = i + 5 + outer;
        if end > blob.len() || descriptor_length < 3 {
            i += 1;
            continue;
        }
        let Some(service_type) = at(blob, i + 7) else { break };
        let Some(provider_length) = at(blob, i + 8).map(usize::from) else { break };
        let name_position = i + 9 + provider_length;
        if name_position >= blob.len() || 3 + provider_length + blob[name_position] as usize != descriptor_length {
            i += 1;
            continue;
        }
        let name_length = blob[name_position] as usize;
        if name_length == 0 || name_length >= 64 || name_position + 1 + name_length > blob.len() {
            i += 1;
            continue;
        }
        let service_id = u16::from_be_bytes([blob[i], blob[i + 1]]);
        // 0x0C is the operator's data carousel.
        if service_type != 0x0C && services.iter().all(|s| s.service_id != service_id) {
            let record = pids.iter().find(|r| r.service_id == service_id);
            let mut service = TkgsService {
                service_id,
                service_type,
                frequency_mhz: frequency,
                symbol_rate_ksps: symbol_rate,
                polarisation,
                video_pid: record.map_or(0, |r| r.video_pid),
                audio_pid: record.map_or(0, |r| r.audio_pid),
                // Zero stays zero: a made-up number would take a real channel's place.
                lcn: record.map_or(0, |r| r.base_lcn),
                name: text(&blob[name_position + 1..name_position + 1 + name_length]),
                ..Default::default()
            };
            let mut q = name_position + 1 + name_length;
            while q + 1 < end {
                if blob[q] == 0x95 {
                    let length = blob[q + 1] as usize;
                    if length >= 8 && q + 2 + length <= end && is_tur(blob, q + 5) {
                        service.category = u16::from_be_bytes([blob[q + 8], blob[q + 9]]);
                    }
                    break;
                }
                q += 1;
            }
            services.push(service);
        }
        i = end;
    }
    services
}

/// Two digits a byte; a byte that is not packed decimal makes the value zero.
fn bcd(data: &[u8], start: usize, count: usize) -> u32 {
    let mut value = 0u32;
    for i in 0..count {
        let Some(&byte) = data.get(start + i) else { return 0 };
        let (high, low) = ((byte >> 4) as u32, (byte & 0x0F) as u32);
        if high > 9 || low > 9 {
            return 0;
        }
        value = value * 100 + high * 10 + low;
    }
    value
}

/// Single-byte Turkish with no DVB selector, as the native app copies it.
fn text(bytes: &[u8]) -> String {
    decode_dtv(bytes)
}

fn is_video(kind: u8) -> bool {
    matches!(kind, 0x01 | 0x02 | 0x10 | 0x1B | 0x24 | 0x42)
}

fn is_audio(kind: u8) -> bool {
    matches!(kind, 0x03 | 0x04 | 0x0F | 0x11 | 0x81 | 0x87)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_a_service_group_and_profile() {
        let mut blob = Vec::new();
        // List title.
        blob.extend_from_slice(b"TUR\x0eG\xfcncel Listesi");
        // Category dictionary.
        blob.extend_from_slice(&[0x92, 0x0A, 0x00, 0x20, b'T', b'U', b'R', 4]);
        blob.extend_from_slice(b"HABE");
        // Carrier 11.958 GHz V, 27500.
        blob.extend_from_slice(&[0x43, 0x0B, 0x01, 0x19, 0x58, 0x00, 0x04, 0x20, 0xA1, 0x02, 0x75, 0x00, 0x03]);
        // Service record 0x2969, type 0x19, provider "T", name "TRT 1 HD".
        let name = b"TRT 1 HD";
        let descriptor_length = 3 + 1 + name.len();
        let mut record = vec![0x29, 0x69, 0x00, 0x80, 0, 0x48, descriptor_length as u8, 0x19, 1, b'T', name.len() as u8];
        record.extend_from_slice(name);
        record.extend_from_slice(&[0x95, 0x08, 0, 0, 0, b'T', b'U', b'R', 0x00, 0x20]);
        record[4] = (record.len() - 5) as u8;
        blob.extend_from_slice(&record);
        // Stream record with base number 1.
        blob.extend_from_slice(&[0x00, 0x01, 0x02, 0x80, 17, 0x29, 0x69, 0x01, 0, 0, 0x1F, 0xFF]);
        blob.extend_from_slice(&[0, 0, 0x1B, 0x06, 0x41, 0, 0, 0x03, 0x06, 0xA5]);
        // Profile "HD": position 1 -> base 1.
        blob.extend_from_slice(&[0x93, 0x06, b'T', b'U', b'R', 2, b'H', b'D', 0x94, 0x04, 0, 1, 0, 1]);

        let mut reader = TkgsReader::new();
        reader.build(100, &blob);
        let read = reader.result;
        assert_eq!(read.categories, vec![TkgsCategory { code: 0x20, name: "HABE".into() }]);
        assert_eq!(read.lists.len(), 1);
        let list = &read.lists[0];
        assert_eq!(list.name, "Güncel Listesi (HD)");
        assert_eq!(list.list_id, 101);
        let s = &list.services[0];
        assert_eq!((s.service_id, s.lcn, s.video_pid, s.audio_pid), (0x2969, 1, 0x0641, 0x06A5));
        assert_eq!((s.frequency_mhz, s.symbol_rate_ksps, s.polarisation), (11958, 27500, 'V'));
        assert_eq!(s.category, 0x20);
        assert_eq!(s.name, "TRT 1 HD");
    }
}
