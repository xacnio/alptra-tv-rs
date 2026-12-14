//! Service tables (PAT, PMT, SDT, NIT) read from a transport stream, matching
//! the native `ts_services.c` so both programs produce the same channel list.

use std::collections::HashMap;

use crate::text::decode_dvb;

pub const NO_PID: u16 = 0x1FFF;

/// One operator list can carry 583 channels on Türksat HD.
pub const MAX_SERVICES: usize = 1024;
pub const MAX_NETWORK_TRANSPONDERS: usize = 128;

const MAX_SECTION: usize = 4096;
const PAT_PID: u16 = 0x0000;
const NIT_PID: u16 = 0x0010;
const SDT_PID: u16 = 0x0011;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScannedService {
    pub service_id: u16,
    pub pmt_pid: u16,
    pub video_pid: u16,
    pub audio_pid: u16,
    /// Private data with a teletext descriptor; 0x1FFF for none.
    pub teletext_pid: u16,
    pub service_type: u8,
    pub video_stream_type: u8,
    pub audio_stream_type: u8,
    pub has_video: bool,
    pub has_audio: bool,
    pub scrambled: bool,
    pub ca_system_id: u16,
    pub ca_pid: u16,
    /// Named by this carrier's PAT or PMT. SDT other lists services of other carriers.
    pub on_this_transport: bool,
    pub name: String,
    pub provider: String,
}

impl ScannedService {
    fn new(service_id: u16) -> Self {
        Self {
            service_id,
            pmt_pid: NO_PID,
            video_pid: NO_PID,
            audio_pid: NO_PID,
            teletext_pid: NO_PID,
            service_type: 0,
            video_stream_type: 0,
            audio_stream_type: 0,
            has_video: false,
            has_audio: false,
            scrambled: false,
            ca_system_id: 0,
            ca_pid: 0,
            on_this_transport: false,
            name: format!("Service {service_id}"),
            provider: String::new(),
        }
    }

    pub fn is_radio(&self) -> bool {
        self.service_type == 2
    }
}

/// A carrier the NIT announces.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct NetworkTransponder {
    pub frequency_mhz: u32,
    pub symbol_rate_ksps: u32,
    pub polarisation: char,
    /// Tenths of a degree.
    pub orbital_tenths: u32,
    pub east: bool,
    pub transport_stream_id: u16,
}

#[derive(Clone, Debug, Default)]
pub struct ServiceScan {
    pub services: Vec<ScannedService>,
    pub network_transponders: Vec<NetworkTransponder>,
    pub network_name: String,
    pub packet_count: u64,
    pub sync_errors: u64,
}

impl ServiceScan {
    pub fn on_this_carrier(&self) -> impl Iterator<Item = &ScannedService> {
        self.services.iter().filter(|s| s.on_this_transport)
    }
}

/// The conditional access system from the high byte of its id.
pub fn ca_system_name(ca_system_id: u16) -> Option<&'static str> {
    Some(match ca_system_id >> 8 {
        0x01 => "Seca/Mediaguard",
        0x05 => "Viaccess",
        0x06 => "Irdeto",
        0x09 => "NDS/Videoguard",
        0x0B => "Conax",
        0x0D => "Cryptoworks",
        0x0E => "PowerVu",
        0x10 => "Tandberg",
        0x11 => "BISS",
        0x17 => "BetaCrypt",
        0x18 => "Nagravision",
        0x26 => "BISS",
        0x27 => "BISS-CA",
        0x4A => "DRE-Crypt",
        0x56 => "Verimatrix",
        _ => return None,
    })
}

struct Section {
    data: Box<[u8; MAX_SECTION]>,
    length: usize,
    expected: usize,
    active: bool,
}

impl Section {
    fn new() -> Self {
        Self { data: Box::new([0; MAX_SECTION]), length: 0, expected: 0, active: false }
    }

    fn reset(&mut self) {
        self.length = 0;
        self.expected = 0;
        self.active = false;
    }
}

pub struct ServiceScanner {
    sections: HashMap<u16, Section>,
    by_service_id: HashMap<u16, usize>,
    pub result: ServiceScan,
}

impl Default for ServiceScanner {
    fn default() -> Self {
        Self::new()
    }
}

impl ServiceScanner {
    pub fn new() -> Self {
        let mut scanner =
            Self { sections: HashMap::new(), by_service_id: HashMap::new(), result: ServiceScan::default() };
        for pid in [PAT_PID, SDT_PID, NIT_PID] {
            scanner.sections.insert(pid, Section::new());
        }
        scanner
    }

    /// Whole 188-byte packets; a torn packet at the end is dropped.
    pub fn feed(&mut self, data: &[u8]) {
        for packet in data.as_chunks::<188>().0 {
            self.result.packet_count += 1;
            if packet[0] != 0x47 {
                self.result.sync_errors += 1;
                continue;
            }
            let pid = (((packet[1] & 0x1F) as u16) << 8) | packet[2] as u16;
            if !self.sections.contains_key(&pid) {
                continue;
            }
            let control = (packet[3] >> 4) & 3;
            if control == 0 || control == 2 {
                continue;
            }
            let mut offset = 4;
            if control == 3 {
                offset += 1 + packet[4] as usize;
                if offset > packet.len() {
                    continue;
                }
            }
            self.payload(pid, &packet[offset..], packet[1] & 0x40 != 0);
        }
    }

    /// One NIT section, validated as on the live path.
    pub fn read_nit(&mut self, section: &[u8]) -> bool {
        if section.len() < 16 || section[0] != 0x40 || section.len() != 3 + section_length(section) {
            return false;
        }
        if !crc_holds(section) {
            return false;
        }
        self.parse_nit(section);
        true
    }

    pub fn read_pmt(&mut self, section: &[u8]) -> bool {
        if section.len() < 16 || section[0] != 0x02 || !crc_holds(section) {
            return false;
        }
        self.parse_pmt(section);
        true
    }

    fn payload(&mut self, pid: u16, payload: &[u8], starts: bool) {
        if payload.is_empty() {
            return;
        }
        let mut pos = 0;
        if starts {
            let pointer = payload[0] as usize;
            pos = 1;
            if pointer > payload.len() - pos {
                if let Some(s) = self.sections.get_mut(&pid) {
                    s.reset();
                }
                return;
            }
            let active = self.sections.get(&pid).is_some_and(|s| s.active);
            if active && pointer > 0 {
                self.append(pid, &payload[pos..pos + pointer]);
            }
            if let Some(s) = self.sections.get_mut(&pid) {
                s.reset();
            }
            pos += pointer;
        }
        while pos < payload.len() {
            let used = self.append(pid, &payload[pos..]);
            if used == 0 {
                break;
            }
            pos += used;
        }
    }

    fn append(&mut self, pid: u16, data: &[u8]) -> usize {
        let mut consumed = 0;
        let mut complete: Option<Vec<u8>> = None;
        {
            let Some(section) = self.sections.get_mut(&pid) else { return data.len() };
            if !section.active && !data.is_empty() {
                // Stuffing after the last section.
                if data[0] == 0xFF {
                    return data.len();
                }
                section.active = true;
            }
            while consumed < data.len() && section.active {
                if section.length < 3 {
                    section.data[section.length] = data[consumed];
                    section.length += 1;
                    consumed += 1;
                    if section.length == 3 {
                        section.expected = 3 + section_length(&section.data[..3]);
                        if section.expected > MAX_SECTION {
                            section.reset();
                            return consumed;
                        }
                    }
                } else {
                    let need = section.expected - section.length;
                    let take = need.min(data.len() - consumed);
                    section.data[section.length..section.length + take]
                        .copy_from_slice(&data[consumed..consumed + take]);
                    section.length += take;
                    consumed += take;
                }
                if section.expected > 0 && section.length == section.expected {
                    complete = Some(section.data[..section.expected].to_vec());
                    section.reset();
                    break;
                }
            }
        }
        if let Some(bytes) = complete {
            self.parse(&bytes);
        }
        consumed
    }

    fn parse(&mut self, section: &[u8]) {
        if section.len() < 3 || section.len() != 3 + section_length(section) {
            return;
        }
        // Noise passes the length check often enough; every table ends in a CRC.
        if !crc_holds(section) {
            return;
        }
        match section[0] {
            0x00 => self.parse_pat(section),
            0x02 => self.parse_pmt(section),
            0x42 | 0x46 => self.parse_sdt(section),
            0x40 | 0x41 => self.parse_nit(section),
            _ => {}
        }
    }

    fn parse_pat(&mut self, section: &[u8]) {
        if section.len() < 12 {
            return;
        }
        let mut pos = 8;
        while pos + 4 <= section.len() - 4 {
            let service_id = u16::from_be_bytes([section[pos], section[pos + 1]]);
            let pid = (((section[pos + 2] & 0x1F) as u16) << 8) | section[pos + 3] as u16;
            pos += 4;
            if service_id == 0 {
                continue;
            }
            let Some(service) = self.service(service_id) else { continue };
            service.pmt_pid = pid;
            service.on_this_transport = true;
            self.sections.entry(pid).or_insert_with(Section::new);
        }
    }

    fn parse_sdt(&mut self, section: &[u8]) {
        if section.len() < 15 {
            return;
        }
        let mut pos = 11;
        while pos + 5 <= section.len() - 4 {
            let service_id = u16::from_be_bytes([section[pos], section[pos + 1]]);
            let descriptor_length = (((section[pos + 3] & 0x0F) as usize) << 8) | section[pos + 4] as usize;
            let mut desc = pos + 5;
            let desc_end = desc + descriptor_length;
            if desc_end > section.len() - 4 {
                break;
            }
            let free_ca = (section[pos + 3] >> 4) & 1 != 0;
            if let Some(service) = self.service(service_id) {
                // Only ever adds: a later SDT must not clear what the PMT found.
                if free_ca {
                    service.scrambled = true;
                }
                while desc + 2 <= desc_end {
                    let tag = section[desc];
                    let length = section[desc + 1] as usize;
                    if desc + 2 + length > desc_end {
                        break;
                    }
                    let data = &section[desc + 2..desc + 2 + length];
                    if tag == 0x48 && length >= 3 {
                        let provider_length = data[1] as usize;
                        if 2 + provider_length < length {
                            let available = length - 3 - provider_length;
                            let name_length = (data[2 + provider_length] as usize).min(available);
                            service.service_type = data[0];
                            service.provider = decode_dvb(&data[2..2 + provider_length]);
                            service.name = decode_dvb(&data[3 + provider_length..3 + provider_length + name_length]);
                        }
                    }
                    desc += 2 + length;
                }
            }
            pos = desc_end;
        }
    }

    fn parse_pmt(&mut self, section: &[u8]) {
        if section.len() < 16 {
            return;
        }
        let service_id = u16::from_be_bytes([section[3], section[4]]);
        let Some(service) = self.service(service_id) else { return };
        service.on_this_transport = true;

        let program_info_length = (((section[10] & 0x0F) as usize) << 8) | section[11] as usize;
        let mut pos = 12 + program_info_length;
        if pos + 4 <= section.len() {
            read_ca_descriptors(service, section, 12, pos);
        }
        while pos + 5 <= section.len() - 4 {
            let stream_type = section[pos];
            let pid = (((section[pos + 1] & 0x1F) as u16) << 8) | section[pos + 2] as u16;
            let info_length = (((section[pos + 3] & 0x0F) as usize) << 8) | section[pos + 4] as usize;
            if pos + 5 + info_length > section.len() - 4 {
                break;
            }
            // Teletext is private data (0x06) with descriptor 0x56, or 0x46 for VBI.
            if stream_type == 0x06 && service.teletext_pid >= NO_PID {
                let mut d = pos + 5;
                let end = pos + 5 + info_length;
                while d + 2 <= end {
                    let tag = section[d];
                    let length = section[d + 1] as usize;
                    if d + 2 + length > end {
                        break;
                    }
                    if tag == 0x56 || tag == 0x46 {
                        service.teletext_pid = pid;
                    }
                    d += 2 + length;
                }
            }
            read_ca_descriptors(service, section, pos + 5, pos + 5 + info_length);
            if !service.has_video && is_video(stream_type) {
                service.video_pid = pid;
                service.video_stream_type = stream_type;
                service.has_video = true;
            } else if !service.has_audio && is_audio(stream_type) {
                service.audio_pid = pid;
                service.audio_stream_type = stream_type;
                service.has_audio = true;
            }
            pos += 5 + info_length;
        }
    }

    /// NIT actual only: NIT other may be another orbital position.
    fn parse_nit(&mut self, section: &[u8]) {
        if section.len() < 16 || section[0] != 0x40 {
            return;
        }
        let network_descriptor_length = (((section[8] & 0x0F) as usize) << 8) | section[9] as usize;
        let mut pos = 10;
        let mut end = pos + network_descriptor_length;
        if end + 2 > section.len() - 4 {
            return;
        }
        while pos + 2 <= end {
            let tag = section[pos];
            let length = section[pos + 1] as usize;
            if pos + 2 + length > end {
                break;
            }
            if tag == 0x40 && length > 0 && self.result.network_name.is_empty() {
                self.result.network_name = decode_dvb(&section[pos + 2..pos + 2 + length]);
            }
            pos += 2 + length;
        }
        pos = end;
        let loop_length = (((section[pos] & 0x0F) as usize) << 8) | section[pos + 1] as usize;
        pos += 2;
        end = (pos + loop_length).min(section.len() - 4);
        while pos + 6 <= end {
            let tsid = u16::from_be_bytes([section[pos], section[pos + 1]]);
            let descriptors = (((section[pos + 4] & 0x0F) as usize) << 8) | section[pos + 5] as usize;
            let mut desc = pos + 6;
            let desc_end = desc + descriptors;
            if desc_end > end {
                break;
            }
            while desc + 2 <= desc_end {
                let tag = section[desc];
                let length = section[desc + 1] as usize;
                if desc + 2 + length > desc_end {
                    break;
                }
                if tag == 0x43 && self.result.network_transponders.len() < MAX_NETWORK_TRANSPONDERS {
                    let mut entry = NetworkTransponder { transport_stream_id: tsid, ..Default::default() };
                    read_satellite_descriptor(&section[desc + 2..desc + 2 + length], &mut entry);
                    if entry.frequency_mhz == 0 || entry.symbol_rate_ksps == 0 {
                        break;
                    }
                    let known = self.result.network_transponders.iter().any(|other| {
                        other.frequency_mhz == entry.frequency_mhz && other.polarisation == entry.polarisation
                    });
                    if !known {
                        self.result.network_transponders.push(entry);
                    }
                }
                desc += 2 + length;
            }
            pos += 6 + descriptors;
        }
    }

    fn service(&mut self, service_id: u16) -> Option<&mut ScannedService> {
        if let Some(&index) = self.by_service_id.get(&service_id) {
            return self.result.services.get_mut(index);
        }
        if self.result.services.len() >= MAX_SERVICES {
            return None;
        }
        self.result.services.push(ScannedService::new(service_id));
        let index = self.result.services.len() - 1;
        self.by_service_id.insert(service_id, index);
        self.result.services.get_mut(index)
    }
}

fn section_length(section: &[u8]) -> usize {
    (((section[1] & 0x0F) as usize) << 8) | section[2] as usize
}

/// The first CA descriptor (0x09) wins; naming a system marks the service scrambled.
fn read_ca_descriptors(service: &mut ScannedService, section: &[u8], start: usize, end: usize) {
    if service.ca_system_id != 0 {
        return;
    }
    let mut d = start;
    while d + 2 <= end && end <= section.len() {
        let length = section[d + 1] as usize;
        if d + 2 + length > end {
            break;
        }
        if section[d] == 0x09 && length >= 4 {
            service.ca_system_id = u16::from_be_bytes([section[d + 2], section[d + 3]]);
            service.ca_pid = (((section[d + 4] & 0x1F) as u16) << 8) | section[d + 5] as u16;
            service.scrambled = true;
            return;
        }
        d += 2 + length;
    }
}

/// Satellite delivery system descriptor (0x43): BCD frequency, orbit and symbol rate.
fn read_satellite_descriptor(data: &[u8], into: &mut NetworkTransponder) {
    if data.len() < 11 {
        return;
    }
    into.frequency_mhz = bcd(data, 0, 8) / 100;
    into.orbital_tenths = bcd(data, 4, 4);
    into.east = (data[6] >> 7) & 1 != 0;
    into.polarisation = if (data[6] >> 5) & 3 == 0 { 'H' } else { 'V' };
    into.symbol_rate_ksps = bcd(data, 7, 7) / 10;
}

fn bcd(data: &[u8], start: usize, nibbles: usize) -> u32 {
    let mut value = 0u32;
    for i in 0..nibbles {
        let at = start + i / 2;
        if at >= data.len() {
            break;
        }
        let mut digit = if i & 1 != 0 { data[at] & 0x0F } else { data[at] >> 4 } as u32;
        if digit > 9 {
            digit = 0;
        }
        value = value.wrapping_mul(10).wrapping_add(digit);
    }
    value
}

fn is_video(stream_type: u8) -> bool {
    matches!(stream_type, 0x01 | 0x02 | 0x10 | 0x1B | 0x24 | 0x42)
}

fn is_audio(stream_type: u8) -> bool {
    matches!(stream_type, 0x03 | 0x04 | 0x0F | 0x11 | 0x81 | 0x87)
}

fn crc_holds(section: &[u8]) -> bool {
    if section.len() < 4 {
        return false;
    }
    let n = section.len();
    let declared = u32::from_be_bytes([section[n - 4], section[n - 3], section[n - 2], section[n - 1]]);
    crc32(&section[..n - 4]) == declared
}

pub fn crc32(data: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &value in data {
        crc ^= (value as u32) << 24;
        for _ in 0..8 {
            crc = if crc & 0x8000_0000 != 0 { (crc << 1) ^ 0x04C1_1DB7 } else { crc << 1 };
        }
    }
    crc
}

#[cfg(test)]
mod tests {
    use super::*;

    fn with_crc(mut body: Vec<u8>) -> Vec<u8> {
        let length = body.len() + 4 - 3;
        body[1] = (body[1] & 0xF0) | ((length >> 8) as u8 & 0x0F);
        body[2] = length as u8;
        let crc = crc32(&body);
        body.extend_from_slice(&crc.to_be_bytes());
        body
    }

    fn packets(pid: u16, section: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        let mut first = true;
        let mut rest = section;
        while first || !rest.is_empty() {
            let mut packet = vec![0xFFu8; 188];
            packet[0] = 0x47;
            packet[1] = ((pid >> 8) as u8 & 0x1F) | if first { 0x40 } else { 0 };
            packet[2] = pid as u8;
            packet[3] = 0x10;
            let mut at = 4;
            if first {
                packet[4] = 0;
                at = 5;
            }
            let take = rest.len().min(188 - at);
            packet[at..at + take].copy_from_slice(&rest[..take]);
            rest = &rest[take..];
            out.extend_from_slice(&packet);
            first = false;
        }
        out
    }

    #[test]
    fn pat_pmt_sdt() {
        let pat = with_crc(vec![0x00, 0xB0, 0, 0x00, 0x01, 0xC1, 0, 0, 0x00, 0x0A, 0xE1, 0x00]);
        let pmt = with_crc(vec![
            0x02, 0xB0, 0, 0x00, 0x0A, 0xC1, 0, 0, 0xE1, 0x01, 0xF0, 0x00, 0x1B, 0xE1, 0x01, 0xF0, 0x00, 0x03, 0xE1,
            0x02, 0xF0, 0x00, 0x06, 0xE1, 0x03, 0xF0, 0x02, 0x56, 0x00,
        ]);
        let name = b"\x05TRT \xDDzmir";
        let mut descriptor = vec![0x48, 0, 0x01, 3, b'T', b'R', b'T', name.len() as u8];
        descriptor.extend_from_slice(name);
        descriptor[1] = (descriptor.len() - 2) as u8;
        let mut sdt = vec![0x42, 0xF0, 0, 0x00, 0x01, 0xC1, 0, 0, 0x00, 0x01, 0xFF, 0x00, 0x0A, 0xFC, 0x80];
        sdt.push(descriptor.len() as u8);
        sdt.extend_from_slice(&descriptor);
        let sdt = with_crc(sdt);

        let mut scanner = ServiceScanner::new();
        scanner.feed(&packets(0, &pat));
        scanner.feed(&packets(0x100, &pmt));
        scanner.feed(&packets(0x11, &sdt));
        let s = &scanner.result.services[0];
        assert_eq!(s.service_id, 10);
        assert_eq!(s.pmt_pid, 0x100);
        assert_eq!(s.video_pid, 0x101);
        assert_eq!(s.audio_pid, 0x102);
        assert_eq!(s.teletext_pid, 0x103);
        assert_eq!(s.name, "TRT İzmir");
        assert_eq!(s.provider, "TRT");
        assert!(s.on_this_transport && !s.scrambled);
    }

    #[test]
    fn satellite_descriptor_bcd() {
        let data = [0x01, 0x24, 0x58, 0x00, 0x04, 0x20, 0x80 | 0x20 | 0x01, 0x02, 0x75, 0x00, 0x03];
        let mut t = NetworkTransponder::default();
        read_satellite_descriptor(&data, &mut t);
        assert_eq!((t.frequency_mhz, t.orbital_tenths, t.east, t.polarisation, t.symbol_rate_ksps), (12458, 420, true, 'V', 27500));
    }
}
