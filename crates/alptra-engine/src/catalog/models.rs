use chrono::{DateTime, Duration, FixedOffset, Utc};

/// A dish setting; the LNB and DiSEqC fields turn RF frequency into TUNE arguments.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Satellite {
    pub id: i32,
    pub name: String,
    pub orbital_tenths: i32,
    pub diseqc_port: u32,
    pub lnb_low_mhz: u32,
    pub lnb_high_mhz: u32,
    pub lnb_switch_mhz: u32,
    pub diseqc_uncommitted: u32,
    pub tone_burst: u32,
    pub diseqc_repeat: u32,
    /// 0 automatic, 1 forced off, 2 forced on.
    pub tone_mode: u32,
    /// 0 off, 1 automatic from polarisation, 13 or 18 forced.
    pub lnb_power: u32,
    pub tkgs_mode: TkgsMode,
    pub selected_tkgs_list: i32,
}

impl Satellite {
    pub fn orbital_degrees(&self) -> f64 {
        self.orbital_tenths as f64 / 10.0
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum TkgsMode {
    #[default]
    Off = 0,
    Automatic = 1,
    Customisable = 2,
}

impl TkgsMode {
    pub fn from_i32(value: i32) -> Self {
        match value {
            1 => Self::Automatic,
            2 => Self::Customisable,
            _ => Self::Off,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Transponder {
    pub satellite_id: i32,
    /// -1 for a carrier only the operator list names.
    pub position: i32,
    pub frequency_mhz: u32,
    pub symbol_rate_ksps: u32,
    pub polarisation: char,
}

/// One row of the channel list as shown. Under TKGS the number and name are the
/// operator's; `position` is the stored channel row, or -1 when no scan saw it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Channel {
    pub number: i32,
    pub position: i32,
    pub satellite_id: i32,
    pub service_id: u16,
    pub pmt_pid: u16,
    pub video_pid: u16,
    pub audio_pid: u16,
    pub teletext_pid: u16,
    pub ca_system_id: u16,
    pub ca_pid: u16,
    pub has_video: bool,
    pub has_audio: bool,
    pub scrambled: bool,
    pub favourite: bool,
    pub categories: String,
    pub name: String,
    pub transponder: Transponder,
}

impl Channel {
    pub fn is_radio(&self) -> bool {
        !self.has_video && self.has_audio
    }

    pub fn badge(&self) -> &'static str {
        match (self.favourite, self.scrambled, self.is_radio()) {
            (true, true, _) => "*  CA",
            (true, false, _) => "*",
            (false, true, _) => "CA",
            (false, false, true) => "FM",
            _ => "",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TuneParameters {
    pub lband_khz: u32,
    pub symbol_rate_ksps: u32,
    pub lnb_voltage: u32,
    pub tone_khz: u32,
    pub diseqc_port: u32,
    pub diseqc_uncommitted: u32,
    pub tone_burst: u32,
    pub diseqc_repeat: u32,
}

/// One programme, in UTC as broadcast.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EpgEntry {
    pub service_id: u16,
    pub start_utc: DateTime<Utc>,
    pub duration: Duration,
    pub title: String,
    pub description: String,
}

impl EpgEntry {
    pub fn end_utc(&self) -> DateTime<Utc> {
        self.start_utc + self.duration
    }

    pub fn covers(&self, moment: DateTime<Utc>) -> bool {
        moment >= self.start_utc && moment < self.end_utc()
    }

    /// With the user's stored offset, which the native app applies to the satellite clock.
    pub fn local_range(&self, offset: FixedOffset) -> String {
        format!(
            "{}-{}",
            self.start_utc.with_timezone(&offset).format("%H:%M"),
            self.end_utc().with_timezone(&offset).format("%H:%M")
        )
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct NowNext {
    pub now: Option<EpgEntry>,
    pub next: Option<EpgEntry>,
}

/// A genre from the operator's list, or one the user made.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Category {
    pub position: i32,
    pub code: i32,
    pub name: String,
    pub user_defined: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EditResult {
    Ok,
    Failed,
    NotAllowed,
}

pub mod category_codes {
    /// Every category; not zero, since operator codes start at 0.
    pub const ALL: i32 = 0xFFFF;
    /// The user's codes start here, clear of the operator's range.
    pub const USER_BASE: i32 = 0x8000;
    pub const MAX_PER_CHANNEL: usize = 8;
    pub const MAX_PER_SATELLITE: usize = 32;

    /// Decimal codes; any run of digits is a code and anything else separates, as natively.
    pub fn parse(text: Option<&str>) -> Vec<i32> {
        let mut codes = Vec::new();
        let Some(text) = text else { return codes };
        let mut value: i32 = 0;
        let mut in_number = false;
        for ch in text.chars() {
            if let Some(digit) = ch.to_digit(10) {
                value = value.wrapping_mul(10).wrapping_add(digit as i32);
                in_number = true;
            } else if in_number {
                add(&mut codes, value);
                value = 0;
                in_number = false;
            }
        }
        if in_number {
            add(&mut codes, value);
        }
        codes
    }

    pub fn format(codes: &[i32]) -> String {
        codes.iter().map(i32::to_string).collect::<Vec<_>>().join(",")
    }

    fn add(codes: &mut Vec<i32>, code: i32) {
        if !codes.contains(&code) && codes.len() < MAX_PER_CHANNEL {
            codes.push(code);
        }
    }

    #[cfg(test)]
    mod tests {
        #[test]
        fn parses_like_native() {
            assert_eq!(super::parse(Some("16, 32;16 x 9")), vec![16, 32, 9]);
            assert_eq!(super::format(&[1, 2]), "1,2");
        }
    }
}

/// One service of an operator list as stored in `tkgs_service`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TkgsServiceRow {
    pub service_id: u16,
    pub lcn: u32,
    pub video_pid: u16,
    pub audio_pid: u16,
    pub frequency_mhz: u32,
    pub symbol_rate_ksps: u32,
    pub polarisation: char,
    pub service_type: u8,
    pub category: u16,
    pub scrambled: bool,
    pub name: String,
}

/// One list the operator broadcasts.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TkgsListRow {
    pub list_id: u32,
    pub name: String,
    pub services: Vec<TkgsServiceRow>,
}
