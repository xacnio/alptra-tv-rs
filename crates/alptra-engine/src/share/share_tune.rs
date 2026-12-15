//! A service named by where it is rather than by a key of the server's list: for a device that keeps its own
//! list and borrows the server's receiver. The server tunes it with its own dish settings and stores nothing.

use serde_json::Value;

use super::share_frames::{self, json, JsonObject};

/// A carrier at an orbital position, and a service on it; service 0 is the whole carrier.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TuneTarget {
    /// Tenths of a degree, east positive.
    pub orbital: i32,
    pub frequency_mhz: u32,
    /// 0 lets the receiver find the rate itself.
    pub symbol_rate_ksps: u32,
    /// 'H' or 'V'.
    pub polarisation: char,
    pub sid: u16,
    /// 0 when not known.
    pub pmt: u16,
    pub scrambled: bool,
}

impl TuneTarget {
    pub fn whole(&self) -> bool {
        self.sid == 0
    }

    fn valid(&self) -> bool {
        (-1800..=1800).contains(&self.orbital)
            && (3000..=13_000).contains(&self.frequency_mhz)
            && self.symbol_rate_ksps <= 100_000
            && matches!(self.polarisation, 'H' | 'V')
            && self.pmt < 8191
    }

    pub fn to_json(&self) -> JsonObject {
        json! {
            "orbital" => self.orbital,
            "freq" => self.frequency_mhz,
            "sr" => self.symbol_rate_ksps,
            "pol" => self.polarisation.to_string(),
            "sid" => self.sid,
            "pmt" => self.pmt,
            "scrambled" => self.scrambled,
        }
    }

    pub fn from_json(o: &JsonObject) -> Option<Self> {
        let number = |name: &str| o.get(name).and_then(Value::as_i64);
        let target = Self {
            orbital: i32::try_from(number("orbital")?).ok()?,
            frequency_mhz: u32::try_from(number("freq")?).ok()?,
            symbol_rate_ksps: u32::try_from(number("sr")?).ok()?,
            polarisation: share_frames::text(o, "pol").chars().next()?.to_ascii_uppercase(),
            sid: u16::try_from(number("sid")?).ok()?,
            pmt: u16::try_from(number("pmt").unwrap_or(0)).ok()?,
            scrambled: share_frames::flag(o, "scrambled"),
        };
        target.valid().then_some(target)
    }

    /// The key the server's arbiter and backend know it by; everything needed to tune is in it.
    pub fn key(&self) -> String {
        format!(
            "tune:{}:{}:{}:{}:{}:{}:{}",
            self.orbital,
            self.frequency_mhz,
            self.polarisation,
            self.symbol_rate_ksps,
            self.sid,
            self.pmt,
            u8::from(self.scrambled)
        )
    }

    pub fn from_key(key: &str) -> Option<Self> {
        let parts: Vec<&str> = key.strip_prefix("tune:")?.split(':').collect();
        let [orbital, frequency, polarisation, rate, sid, pmt, scrambled] = parts.as_slice() else { return None };
        let target = Self {
            orbital: orbital.parse().ok()?,
            frequency_mhz: frequency.parse().ok()?,
            symbol_rate_ksps: rate.parse().ok()?,
            polarisation: polarisation.chars().next()?,
            sid: sid.parse().ok()?,
            pmt: pmt.parse().ok()?,
            scrambled: *scrambled == "1",
        };
        target.valid().then_some(target)
    }
}

/// A satellite the server's dish reaches.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShareSatellite {
    /// The server's own id for it; never sent.
    pub id: i32,
    pub orbital: i32,
    pub name: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn target_round_trips_and_is_bounded() {
        let target = TuneTarget {
            orbital: 420,
            frequency_mhz: 11_096,
            symbol_rate_ksps: 30_000,
            polarisation: 'V',
            sid: 7,
            pmt: 256,
            scrambled: true,
        };
        assert_eq!(TuneTarget::from_json(&target.to_json()), Some(target.clone()));
        assert_eq!(TuneTarget::from_key(&target.key()), Some(target.clone()));
        let mut bad = target.to_json();
        bad.insert("pol".into(), "x".into());
        assert_eq!(TuneTarget::from_json(&bad), None);
        let mut bad = target.to_json();
        bad.insert("orbital".into(), 5000.into());
        assert_eq!(TuneTarget::from_json(&bad), None);
        assert_eq!(TuneTarget::from_key("tune:420:11096:V:30000"), None);
        assert_eq!(TuneTarget::from_key("sat:1:2"), None);
    }
}
