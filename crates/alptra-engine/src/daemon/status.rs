//! The STATUS reply: five space separated numbers, then nine tab separated fields.

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum CamState {
    #[default]
    Off = 0,
    Connecting = 1,
    Connected = 2,
    Decrypting = 3,
    Rejected = 4,
    Error = 5,
}

impl CamState {
    pub fn from_i32(value: i32) -> Self {
        match value {
            1 => Self::Connecting,
            2 => Self::Connected,
            3 => Self::Decrypting,
            4 => Self::Rejected,
            5 => Self::Error,
            _ => Self::Off,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct TunerStatus {
    pub locked: bool,
    pub fec_locked: bool,
    pub frame_locked: bool,
    pub snr_x100: i32,
    pub symbol_rate_hz: u32,
    pub date: String,
    pub time: String,
    pub now_start: String,
    pub now_end: String,
    pub now_title: String,
    pub next_start: String,
    pub next_title: String,
    pub cam_state: CamState,
    pub cam_message: String,
}

impl TunerStatus {
    pub fn snr_db(&self) -> f64 {
        self.snr_x100 as f64 / 100.0
    }

    pub fn parse(line: &str) -> Option<Self> {
        if !line.starts_with("STATUS ") {
            return None;
        }
        let parts: Vec<&str> = line.split('\t').collect();
        if parts.len() < 10 {
            return None;
        }
        let numbers: Vec<&str> = parts[0].split(' ').filter(|s| !s.is_empty()).collect();
        if numbers.len() < 6 {
            return None;
        }
        let int = |s: &str| s.trim().parse::<i32>().ok();
        Some(Self {
            locked: int(numbers[1])? != 0,
            fec_locked: int(numbers[2])? != 0,
            frame_locked: int(numbers[3])? != 0,
            snr_x100: int(numbers[4])?,
            symbol_rate_hz: numbers[5].trim().parse().ok()?,
            date: parts[1].into(),
            time: parts[2].into(),
            now_start: parts[3].into(),
            now_end: parts[4].into(),
            now_title: parts[5].into(),
            next_start: parts[6].into(),
            next_title: parts[7].into(),
            cam_state: CamState::from_i32(int(parts[8]).unwrap_or(0)),
            cam_message: parts[9].into(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_status() {
        let s = TunerStatus::parse("STATUS 1 1 1 1234 27500000\t2026-01-01\t10:00\t\t\tHaber\t\t\t3\tok").unwrap();
        assert!(s.locked);
        assert_eq!(s.snr_x100, 1234);
        assert_eq!(s.now_title, "Haber");
        assert_eq!(s.cam_state, CamState::Decrypting);
        assert!(TunerStatus::parse("STATUS 1 1").is_none());
    }
}
