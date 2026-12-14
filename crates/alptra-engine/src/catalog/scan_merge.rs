//! The handover between a search and the channel table, so the scanner needs
//! nothing of this database and the database nothing of the scanner.

/// One service a scan found, in the shape the channel table stores.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScanChannelRow {
    pub transponder_position: i32,
    pub service_id: u16,
    pub pmt_pid: u16,
    pub video_pid: u16,
    pub audio_pid: u16,
    pub teletext_pid: u16,
    pub service_type: u8,
    pub video_stream_type: u8,
    pub audio_stream_type: u8,
    pub has_video: bool,
    pub has_audio: bool,
    pub scrambled: bool,
    pub ca_system_id: u16,
    pub ca_pid: u16,
    pub name: String,
    pub provider: String,
}

impl ScanChannelRow {
    pub fn from_scanned(transponder_position: i32, service: &crate::daemon::scan::ScannedService) -> Self {
        Self {
            transponder_position,
            service_id: service.service_id,
            pmt_pid: service.pmt_pid,
            video_pid: service.video_pid,
            audio_pid: service.audio_pid,
            teletext_pid: service.teletext_pid,
            service_type: service.service_type,
            video_stream_type: service.video_stream_type,
            audio_stream_type: service.audio_stream_type,
            has_video: service.has_video,
            has_audio: service.has_audio,
            scrambled: service.scrambled,
            ca_system_id: service.ca_system_id,
            ca_pid: service.ca_pid,
            name: service.name.clone(),
            provider: service.provider.clone(),
        }
    }
}

/// What a merge did, for the line the search shows when it finishes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ScanMergeReport {
    pub added: usize,
    pub updated: usize,
    pub removed: usize,
}

/// One found channel as the list on screen needs it. The operator's list keeps
/// the carrier with the entry, so the carrier travels with it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ShownListEntry {
    pub service_id: u16,
    pub video_pid: u16,
    pub audio_pid: u16,
    pub frequency_mhz: u32,
    pub symbol_rate_ksps: u32,
    pub polarisation: char,
    pub service_type: u8,
    pub scrambled: bool,
    pub name: String,
}

/// What putting a search into the list on screen did. `locked` is true when
/// that list is the operator's on Automatic, which nothing may add to.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ShownListReport {
    pub appended: usize,
    pub readded: usize,
    pub already_there: usize,
    pub operator_list: bool,
    pub locked: bool,
}
