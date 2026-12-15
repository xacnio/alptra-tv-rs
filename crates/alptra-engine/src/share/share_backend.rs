//! What the server needs from the application: the receiver, its list and its streams.

use std::sync::Arc;

use serde_json::Value;

use super::share_frames::{self, json, JsonObject};
use super::share_stores::ShareChannel;
use super::share_tune::ShareSatellite;
use super::tuner_arbiter::TunerAction;

/// A programme as a status message carries it: title and UTC start and end, in Unix seconds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShareProgramme {
    pub title: String,
    pub start: i64,
    pub end: i64,
}

/// Unix seconds a date can hold: 1970 to 9999.
const LAST_SECOND: i64 = 253_402_300_799;

impl ShareProgramme {
    pub fn to_json(&self) -> JsonObject {
        json! { "title" => self.title.as_str(), "start" => self.start, "end" => self.end }
    }

    /// A programme from a server, or None. Times outside 1970-9999, an end before
    /// the start, or one more than a week long are refused here.
    pub fn from_json(node: Option<&Value>) -> Option<Self> {
        let Some(Value::Object(o)) = node else { return None };
        let title = share_frames::text(o, "title");
        if title.is_empty() {
            return None;
        }
        let start = share_frames::number(o, "start", 0);
        let end = share_frames::number(o, "end", 0);
        if !(0..=LAST_SECOND).contains(&start)
            || !(0..=LAST_SECOND).contains(&end)
            || (end != 0 && (end < start || end - start > 7 * 86400))
        {
            return None;
        }
        Some(Self { title: cut_utf16(&title, 256), start, end })
    }
}

/// A programme of the carrier's guide as the server's receiver read it: every service of the carrier, days
/// ahead. Sent to the devices watching, which have no receiver reading it.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ShareGuideEntry {
    pub sid: u16,
    /// UTC, Unix seconds.
    pub start: i64,
    pub duration: i64,
    pub title: String,
    pub text: String,
}

/// A guide message stays well under the control frame's 64 KB.
const GUIDE_MESSAGE_BYTES: usize = 48 * 1024;
/// At most this many programmes are read from one message.
const GUIDE_MESSAGE_ENTRIES: usize = 2000;

impl ShareGuideEntry {
    pub fn to_json(&self) -> JsonObject {
        json! {
            "sid" => i64::from(self.sid),
            "start" => self.start,
            "dur" => self.duration,
            "title" => self.title.as_str(),
            "text" => self.text.as_str(),
        }
    }

    /// A programme from a server, or None: no service, no title, a time outside 1970-9999 or longer than a week.
    pub fn from_json(node: &Value) -> Option<Self> {
        let Value::Object(o) = node else { return None };
        let sid = share_frames::number(o, "sid", 0);
        let start = share_frames::number(o, "start", -1);
        let duration = share_frames::number(o, "dur", 0);
        let title = share_frames::text(o, "title");
        if !(1..=0xFFFF).contains(&sid)
            || title.is_empty()
            || !(0..=LAST_SECOND).contains(&start)
            || !(1..=7 * 86400).contains(&duration)
        {
            return None;
        }
        Some(Self {
            sid: sid as u16,
            start,
            duration,
            title: cut_utf16(&title, 256),
            text: cut_utf16(&share_frames::text(o, "text"), 2048),
        })
    }
}

/// `{"t":"guide","list":[...]}` messages for the entries, each under the control frame's size.
pub fn guide_messages(entries: &[ShareGuideEntry]) -> Vec<JsonObject> {
    let mut messages = Vec::new();
    let mut list = Vec::new();
    let mut bytes = 0;
    for entry in entries {
        let item = entry.to_json();
        let size = serde_json::to_vec(&item).map_or(0, |v| v.len()) + 1;
        if size > GUIDE_MESSAGE_BYTES {
            continue;
        }
        if bytes + size > GUIDE_MESSAGE_BYTES {
            messages.push(json! { "t" => "guide", "list" => Value::Array(std::mem::take(&mut list)) });
            bytes = 0;
        }
        list.push(Value::Object(item));
        bytes += size;
    }
    if !list.is_empty() {
        messages.push(json! { "t" => "guide", "list" => Value::Array(list) });
    }
    messages
}

/// The programmes of a guide message; those that do not hold are left out.
pub fn guide_from_message(message: &JsonObject) -> Vec<ShareGuideEntry> {
    let Some(Value::Array(list)) = message.get("list") else { return Vec::new() };
    list.iter().take(GUIDE_MESSAGE_ENTRIES).filter_map(ShareGuideEntry::from_json).collect()
}

/// At most `units` UTF-16 units, never half a character.
pub(crate) fn cut_utf16(text: &str, units: usize) -> String {
    let mut out = String::new();
    let mut used = 0;
    for c in text.chars() {
        used += c.len_utf16();
        if used > units {
            break;
        }
        out.push(c);
    }
    out
}

/// Status the server sends once a second about a service being watched.
#[derive(Debug, Clone, PartialEq)]
pub struct ShareStatus {
    pub locked: bool,
    pub snr: f64,
    pub quality: i32,
    pub now: Option<ShareProgramme>,
    pub next: Option<ShareProgramme>,
    pub cam: String,
    /// The rate the receiver locked at, in symbols a second; 0 when not known.
    pub symbol_rate: u32,
}

impl ShareStatus {
    pub fn to_json(&self) -> JsonObject {
        let mut message = json! {
            "t" => "status",
            "locked" => self.locked,
            "snr" => round_one(self.snr),
            "quality" => self.quality,
        };
        if let Some(now) = &self.now {
            message.insert("now".into(), Value::Object(now.to_json()));
        }
        if let Some(next) = &self.next {
            message.insert("next".into(), Value::Object(next.to_json()));
        }
        message.insert("cam".into(), Value::from(self.cam.as_str()));
        if self.symbol_rate > 0 {
            message.insert("sr".into(), Value::from(self.symbol_rate));
        }
        message
    }

    pub fn from_json(message: &JsonObject) -> Self {
        Self {
            locked: share_frames::flag(message, "locked"),
            snr: share_frames::real(message, "snr", 0.0).clamp(-100.0, 100.0),
            quality: share_frames::number(message, "quality", 0).clamp(0, 100) as i32,
            now: ShareProgramme::from_json(message.get("now")),
            next: ShareProgramme::from_json(message.get("next")),
            cam: share_frames::text(message, "cam"),
            symbol_rate: share_frames::number(message, "sr", 0).clamp(0, 200_000_000) as u32,
        }
    }
}

/// One decimal, halves to even; a whole value is written without a fraction.
fn round_one(value: f64) -> Value {
    let rounded = (value * 10.0).round_ties_even() / 10.0;
    if rounded.fract() == 0.0 && rounded.abs() < 1e15 {
        Value::from(rounded as i64)
    } else {
        serde_json::Number::from_f64(rounded).map(Value::Number).unwrap_or(Value::from(0))
    }
}

/// The receiver as the server sees it. The application implements this with
/// its engine (TUNE, CHANNEL, EXTRA, STOP, STATUS); the tests with a stand-in.
/// Nothing here takes frequencies or card-server settings from the network:
/// a client only ever names a key of [`ShareBackend::channels`] (rule 5).
pub trait ShareBackend: Send + Sync {
    /// This device's name, as clients and the "busy" answer show it.
    fn device_name(&self) -> String;

    /// The receiver is taken by something that cannot share it (a search, the multi-channel window).
    fn local_exclusive(&self) -> bool;

    /// The server's satellite list as it shows it, with a version that changes when the list does.
    fn channels(&self) -> (String, Arc<Vec<ShareChannel>>);

    /// Carries the commands out, in order; false when the receiver could not be had.
    fn apply(&self, actions: &[TunerAction]) -> bool;

    /// The signal and the guide for a service being watched; None when nothing can be said.
    fn status(&self, key: &str) -> Option<ShareStatus>;

    /// The server's own player was moved to another slot (it took the main one over).
    fn local_slot_moved(&self, slot: i32);

    /// The satellites its dish reaches, for devices that tune by position (`watch_tune`).
    fn satellites(&self) -> Vec<ShareSatellite> {
        Vec::new()
    }
}

/// Called for every datagram on the receiving thread; must be quick.
pub type ShareDatagramHandler = Arc<dyn Fn(&[u8]) + Send + Sync>;

/// Where the server reads its engine's output: wire slot 0 is the main
/// service, 1..9 the EXTRA slots 0..8. Dropping the returned value unsubscribes.
pub trait ShareStreamSource: Send + Sync {
    fn subscribe(&self, wire_slot: i32, handler: ShareDatagramHandler) -> anyhow::Result<Box<dyn Send>>;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hostile_status_is_bounded() {
        let message = share_frames::parse_control(
            br#"{"t":"status","locked":true,"snr":1e9,"quality":-5,"now":{"title":"News","start":-1,"end":5},
                "next":{"title":"Film","start":1000,"end":999999999},"cam":"ok"}"#,
        )
        .unwrap();
        let status = ShareStatus::from_json(&message);
        assert!(status.locked && status.snr == 100.0 && status.quality == 0);
        assert!(status.now.is_none() && status.next.is_none());
        let good = ShareStatus {
            locked: false,
            snr: 12.25,
            quality: 70,
            now: Some(ShareProgramme { title: "News".into(), start: 1000, end: 2000 }),
            next: None,
            cam: String::new(),
            symbol_rate: 0,
        };
        let text = serde_json::to_string(&good.to_json()).unwrap();
        assert_eq!(
            text,
            r#"{"t":"status","locked":false,"snr":12.2,"quality":70,"now":{"title":"News","start":1000,"end":2000},"cam":""}"#
        );
        assert_eq!(ShareStatus::from_json(&good.to_json()).now, good.now);
        let locked_at = ShareStatus { symbol_rate: 27_500_000, ..good };
        assert_eq!(ShareStatus::from_json(&locked_at.to_json()).symbol_rate, 27_500_000);
    }

    #[test]
    fn guide_goes_in_frames_and_comes_back() {
        let entries: Vec<ShareGuideEntry> = (0..3000)
            .map(|i| ShareGuideEntry {
                sid: 10601,
                start: 1_800_000_000 + i * 1800,
                duration: 1800,
                title: format!("Programme {i}"),
                text: "x".repeat(100),
            })
            .collect();
        let messages = guide_messages(&entries);
        assert!(messages.len() > 1);
        let mut back = Vec::new();
        for message in &messages {
            assert!(serde_json::to_vec(message).unwrap().len() < super::super::share_protocol::MAX_CONTROL);
            back.extend(guide_from_message(message));
        }
        assert_eq!(back, entries);
        let bad = json! { "t" => "guide", "list" => Value::Array(vec![
            Value::Object(json! { "sid" => 0, "start" => 1, "dur" => 60, "title" => "No service" }),
            Value::Object(json! { "sid" => 5, "start" => 1, "dur" => 8 * 86400, "title" => "Too long" }),
            Value::Object(json! { "sid" => 5, "start" => 1, "dur" => 60, "title" => "" }),
        ]) };
        assert!(guide_from_message(&bad).is_empty());
    }
}
