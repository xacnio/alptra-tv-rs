//! Sync format 1, which the Android application reads and writes too: the files, the merge, the keys
//! and the account fingerprint. Nothing here knows the database (that is `iptv_sync_adapter`).
//!
//! JSON is written as the first Windows version writes it (compact, non-ASCII and HTML-sensitive characters as
//! `\uXXXX`, doubles in their shortest round-trip form), so a file and its hash come out byte for byte the same.

use std::cmp::Ordering;
use std::collections::BTreeMap;
use std::fmt::Write as _;

use serde_json::{Map, Number, Value};
use sha2::{Digest, Sha256};

use crate::iptv::refresher::{escape_data_string, unescape_data_string};

pub type JsonObject = Map<String, Value>;

/// Records by key.
pub type Records = BTreeMap<String, SyncRecord>;

pub const FORMAT: i64 = 1;

pub const FILE_PREFIX: &str = "alptra-sync-v1-";

/// Deletions are kept this long (90 days), then dropped when a file is written.
pub const TOMBSTONE_MS: i64 = 90 * 24 * 60 * 60 * 1000;

/// One record of a sync file: a key, when it last changed and on which device, and its
/// value, or none for a deletion. `raw` is the record as it was read, so fields this version does not know are
/// written back as they came.
#[derive(Clone, Debug, PartialEq)]
pub struct SyncRecord {
    pub key: String,
    /// Unix milliseconds, from the clock of the device that made the change.
    pub time: i64,
    pub device: String,
    /// The value; none for a deletion.
    pub value: Option<JsonObject>,
    pub raw: Option<JsonObject>,
}

impl SyncRecord {
    pub fn new(key: impl Into<String>, time: i64, device: impl Into<String>, value: Option<JsonObject>) -> Self {
        Self { key: key.into(), time, device: device.into(), value, raw: None }
    }

    pub fn deleted(&self) -> bool {
        self.value.is_none()
    }

    pub fn to_json(&self) -> JsonObject {
        let mut json = self.raw.clone().unwrap_or_default();
        json.insert("k".into(), Value::String(self.key.clone()));
        json.insert("t".into(), Value::from(self.time));
        json.insert("dev".into(), Value::String(self.device.clone()));
        match &self.value {
            None => {
                json.insert("d".into(), Value::Bool(true));
                json.shift_remove("v");
            }
            Some(value) => {
                json.insert("v".into(), Value::Object(value.clone()));
                json.shift_remove("d");
            }
        }
        json
    }

    /// The same meaning: both deletions, or the same value as canonical JSON.
    pub fn same_as(&self, other: Option<&SyncRecord>) -> bool {
        other.is_some_and(|other| {
            self.deleted() == other.deleted()
                && (self.deleted() || canonical_object(self.value.as_ref()) == canonical_object(other.value.as_ref()))
        })
    }

    pub fn from_json(json: &JsonObject) -> Option<SyncRecord> {
        let key = text(json, "k").filter(|key| !key.is_empty())?;
        let deleted = matches!(json.get("d"), Some(Value::Bool(true)));
        let value = (!deleted).then(|| match json.get("v") {
            Some(Value::Object(value)) => value.clone(),
            _ => JsonObject::new(),
        });
        Some(SyncRecord {
            key: key.to_owned(),
            time: number(json, "t"),
            device: text(json, "dev").unwrap_or_default().to_owned(),
            value,
            raw: Some(json.clone()),
        })
    }
}

pub(crate) fn text<'a>(json: &'a JsonObject, name: &str) -> Option<&'a str> {
    json.get(name).and_then(Value::as_str)
}

/// A number field as whole milliseconds; 0 when missing or not a number.
pub(crate) fn number(json: &JsonObject, name: &str) -> i64 {
    json.get(name).and_then(Value::as_f64).map_or(0, |number| number as i64)
}

/// What a device says of itself in its file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SyncDevice {
    pub id: String,
    pub name: String,
    pub platform: String,
    pub app: String,
}

/// An application version as the other side compares them: two to four parts, a missing part below 0.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct AppVersion {
    pub major: i32,
    pub minor: i32,
    pub build: i32,
    pub revision: i32,
}

impl AppVersion {
    pub const fn new(major: i32, minor: i32, build: i32) -> Self {
        Self { major, minor, build, revision: -1 }
    }

    /// The oldest there is, for a `last` that names no version.
    pub const OLDEST: AppVersion = AppVersion { major: 0, minor: 0, build: -1, revision: -1 };

    pub fn parse(text: &str) -> Option<AppVersion> {
        let parts: Vec<&str> = text.split('.').collect();
        if !(2..=4).contains(&parts.len()) {
            return None;
        }
        let mut values = [-1i32; 4];
        for (slot, part) in values.iter_mut().zip(&parts) {
            let value: i32 = part.trim().parse().ok()?;
            if value < 0 {
                return None;
            }
            *slot = value;
        }
        Some(AppVersion { major: values[0], minor: values[1], build: values[2], revision: values[3] })
    }
}

pub fn file_name(device_id: &str) -> String {
    format!("{FILE_PREFIX}{device_id}.json")
}

/// Ordinal comparison by UTF-16 code units, as the other side sorts.
pub fn compare_ordinal(a: &str, b: &str) -> Ordering {
    a.encode_utf16().cmp(b.encode_utf16())
}

/// Last writer wins: the later time, then the greater device id, compared ordinally. A full tie keeps the first.
pub fn newer<'a>(a: &'a SyncRecord, b: &'a SyncRecord) -> &'a SyncRecord {
    if a.time != b.time {
        return if a.time > b.time { a } else { b };
    }
    if compare_ordinal(&a.device, &b.device) != Ordering::Less {
        a
    } else {
        b
    }
}

pub fn merge<'a>(sets: impl IntoIterator<Item = &'a Records>) -> Records {
    let mut merged = Records::new();
    for set in sets {
        for (key, record) in set {
            let won = match merged.get(key) {
                Some(held) => newer(held, record).clone(),
                None => record.clone(),
            };
            merged.insert(key.clone(), won);
        }
    }
    merged
}

/// What a device writes: every live record, and the deletions younger than 90 days, by key.
pub fn writable<'a>(state: impl IntoIterator<Item = &'a SyncRecord>, now_ms: i64) -> Vec<SyncRecord> {
    let mut records: Vec<SyncRecord> = state
        .into_iter()
        .filter(|record| !record.deleted() || now_ms.wrapping_sub(record.time) < TOMBSTONE_MS)
        .cloned()
        .collect();
    records.sort_by(|a, b| compare_ordinal(&a.key, &b.key));
    records
}

pub fn file_json<'a>(device: &SyncDevice, records: impl IntoIterator<Item = &'a SyncRecord>, now_ms: i64) -> String {
    let array: Vec<Value> = records.into_iter().map(|record| Value::Object(record.to_json())).collect();
    let mut about = JsonObject::new();
    about.insert("id".into(), Value::String(device.id.clone()));
    about.insert("name".into(), Value::String(device.name.clone()));
    about.insert("platform".into(), Value::String(device.platform.clone()));
    about.insert("app".into(), Value::String(device.app.clone()));
    let mut file = JsonObject::new();
    file.insert("format".into(), Value::from(FORMAT));
    file.insert("device".into(), Value::Object(about));
    file.insert("written".into(), Value::from(now_ms));
    file.insert("records".into(), Value::Array(array));
    to_json_string(&Value::Object(file))
}

/// SHA-256 (lower-case hex) of the canonical JSON of the records: sorted by `k`, each as canonical JSON (keys
/// sorted, no spaces). What a device compares with its last upload to know whether to write its file again.
pub fn records_hash<'a>(records: impl IntoIterator<Item = &'a SyncRecord>) -> String {
    let mut sorted: Vec<&SyncRecord> = records.into_iter().collect();
    sorted.sort_by(|a, b| compare_ordinal(&a.key, &b.key));
    let array = Value::Array(sorted.into_iter().map(|record| Value::Object(record.to_json())).collect());
    hex(&Sha256::digest(canonical(Some(&array)).as_bytes()))
}

/// The version of the app that wrote a file (its `device.app`, "1.5.11" or "1.5.11+abc"); none when the file
/// says none or is not one.
pub fn written_by(text: &str) -> Option<AppVersion> {
    let root: Value = serde_json::from_str(text).ok()?;
    let name = root.as_object()?.get("device")?.as_object()?.get("app")?.as_str()?;
    let digits: String = name.chars().take_while(|c| c.is_ascii_digit() || *c == '.').collect();
    AppVersion::parse(digits.trim_matches('.'))
}

/// A device's file, its records by key. A file of another format, or not JSON at all, has none.
pub fn parse_file(text: &str) -> Records {
    let mut records = Records::new();
    let Ok(Value::Object(file)) = serde_json::from_str::<Value>(text) else {
        return records;
    };
    if number(&file, "format") != FORMAT {
        return records;
    }
    let Some(Value::Array(array)) = file.get("records") else {
        return records;
    };
    for item in array {
        let Some(record) = item.as_object().and_then(SyncRecord::from_json) else {
            continue;
        };
        let won = match records.get(&record.key) {
            Some(held) => newer(held, &record).clone(),
            None => record,
        };
        records.insert(won.key.clone(), won);
    }
    records
}

/// JSON with its keys sorted and no spaces, to tell values apart. Numbers are written by value, so 5400 and
/// 5400.0, as another device may write it, are the same.
pub fn canonical(node: Option<&Value>) -> String {
    let mut out = String::new();
    write_canonical(node.unwrap_or(&Value::Null), &mut out);
    out
}

pub fn canonical_object(object: Option<&JsonObject>) -> String {
    let mut out = String::new();
    match object {
        Some(object) => write_canonical_object(object, &mut out),
        None => out.push_str("null"),
    }
    out
}

fn write_canonical(node: &Value, out: &mut String) {
    match node {
        Value::Object(object) => write_canonical_object(object, out),
        Value::Array(array) => {
            out.push('[');
            for (i, item) in array.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                write_canonical(item, out);
            }
            out.push(']');
        }
        Value::Number(number) => {
            let value = number.as_f64().unwrap_or(0.0);
            if value == value.floor() && value.abs() < 1e15 {
                let _ = write!(out, "{}", value as i64);
            } else {
                out.push_str(&format_double(value));
            }
        }
        other => write_json(other, out),
    }
}

fn write_canonical_object(object: &JsonObject, out: &mut String) {
    out.push('{');
    let mut pairs: Vec<(&String, &Value)> = object.iter().collect();
    pairs.sort_by(|a, b| compare_ordinal(a.0, b.0));
    for (i, (key, value)) in pairs.into_iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        write_string(key, out);
        out.push(':');
        write_canonical(value, out);
    }
    out.push('}');
}

// --- JSON as the other Windows version writes it ---

pub fn to_json_string(value: &Value) -> String {
    let mut out = String::new();
    write_json(value, &mut out);
    out
}

fn write_json(value: &Value, out: &mut String) {
    match value {
        Value::Null => out.push_str("null"),
        Value::Bool(flag) => out.push_str(if *flag { "true" } else { "false" }),
        Value::Number(number) => write_number(number, out),
        Value::String(text) => write_string(text, out),
        Value::Array(array) => {
            out.push('[');
            for (i, item) in array.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                write_json(item, out);
            }
            out.push(']');
        }
        Value::Object(object) => {
            out.push('{');
            for (i, (key, item)) in object.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                write_string(key, out);
                out.push(':');
                write_json(item, out);
            }
            out.push('}');
        }
    }
}

fn write_number(number: &Number, out: &mut String) {
    if let Some(whole) = number.as_i64() {
        let _ = write!(out, "{whole}");
    } else if let Some(whole) = number.as_u64() {
        let _ = write!(out, "{whole}");
    } else {
        out.push_str(&format_double(number.as_f64().unwrap_or(0.0)));
    }
}

/// A JSON string with the default escaping of the other side: printable ASCII as is, except `" & ' + < > \` and
/// the backtick; `\n \r \t \b \f` short; everything else as `\uXXXX` (upper-case hex, UTF-16 units).
fn write_string(text: &str, out: &mut String) {
    out.push('"');
    for c in text.chars() {
        match c {
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{8}' => out.push_str("\\b"),
            '\u{c}' => out.push_str("\\f"),
            '\\' => out.push_str("\\\\"),
            '"' | '&' | '\'' | '+' | '<' | '>' | '`' => {
                let _ = write!(out, "\\u{:04X}", c as u32);
            }
            ' '..='~' => out.push(c),
            _ => {
                let mut units = [0u16; 2];
                for unit in c.encode_utf16(&mut units) {
                    let _ = write!(out, "\\u{unit:04X}");
                }
            }
        }
    }
    out.push('"');
}

/// A double in its shortest round-trip form, laid out as the other side's general format: positional for
/// exponents from -4 to 14, otherwise `d.dddE+XX`.
pub fn format_double(value: f64) -> String {
    if !value.is_finite() {
        return if value.is_nan() {
            "NaN".into()
        } else if value > 0.0 {
            "Infinity".into()
        } else {
            "-Infinity".into()
        };
    }
    if value == 0.0 {
        return if value.is_sign_negative() { "-0".into() } else { "0".into() };
    }
    let scientific = format!("{value:e}");
    let (mantissa, exponent) = scientific.split_once('e').unwrap_or((&scientific, "0"));
    let exponent: i32 = exponent.parse().unwrap_or(0);
    let negative = mantissa.starts_with('-');
    let digits: String = mantissa.chars().filter(char::is_ascii_digit).collect();
    let mut out = String::new();
    if negative {
        out.push('-');
    }
    if !(-4..15).contains(&exponent) {
        out.push_str(&digits[..1]);
        if digits.len() > 1 {
            out.push('.');
            out.push_str(&digits[1..]);
        }
        let _ = write!(out, "E{}{:02}", if exponent < 0 { '-' } else { '+' }, exponent.abs());
    } else if exponent >= 0 {
        let whole = exponent as usize + 1;
        if digits.len() <= whole {
            out.push_str(&digits);
            out.extend(std::iter::repeat_n('0', whole - digits.len()));
        } else {
            out.push_str(&digits[..whole]);
            out.push('.');
            out.push_str(&digits[whole..]);
        }
    } else {
        out.push_str("0.");
        out.extend(std::iter::repeat_n('0', (-exponent - 1) as usize));
        out.push_str(&digits);
    }
    out
}

pub(crate) fn hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        let _ = write!(out, "{byte:02x}");
    }
    out
}

// --- keys ---

/// A key segment of user data: UTF-8, every byte but A-Z a-z 0-9 - _ . ~ as %XX.
pub fn segment(text: &str) -> String {
    escape_data_string(text)
}

pub fn unsegment(text: &str) -> String {
    unescape_data_string(text)
}

/// The account fingerprint: an Xtream account by its server and user, an M3U playlist by its
/// address; what it is, not a row id.
pub fn account(xtream: bool, url: &str, username: &str) -> String {
    let text = if xtream { format!("xtream\n{}\n{username}", norm(url)) } else { format!("m3u\n{}", norm(url)) };
    let mut digest = hex(&Sha256::digest(text.as_bytes()));
    digest.truncate(16);
    digest
}

/// Trimmed; the scheme and host in lower case; the default port left out; the path without a trailing "/"; path
/// and query otherwise as they are. Taken apart by hand, not by a URL parser, which would also tidy the path and
/// its escapes, as the other side's does not.
pub fn norm(url: &str) -> String {
    let text = url.trim();
    let Some(scheme_end) = text.find("://").filter(|&end| {
        end > 0 && text[..end].chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'))
    }) else {
        return text.trim_end_matches('/').to_owned();
    };

    let scheme = lower(&text[..scheme_end]);
    let mut rest = &text[scheme_end + 3..];
    if let Some(fragment) = rest.find('#') {
        rest = &rest[..fragment];
    }

    let (mut authority, tail) = match rest.find(['/', '?']) {
        Some(end) => (&rest[..end], &rest[end..]),
        None => (rest, ""),
    };

    // Credentials in the address are not part of what the account is.
    if let Some(at) = authority.rfind('@') {
        authority = &authority[at + 1..];
    }

    let (mut host, mut port) = (authority, "");
    if let Some(colon) = authority.rfind(':') {
        if authority.rfind(']').is_none_or(|bracket| colon > bracket) {
            host = &authority[..colon];
            port = &authority[colon + 1..];
        }
    }

    if host.is_empty() {
        return text.trim_end_matches('/').to_owned();
    }

    if (scheme == "http" && port == "80") || (scheme == "https" && port == "443") {
        port = "";
    }

    let (path, query) = match tail.find('?') {
        Some(at) => (&tail[..at], &tail[at..]),
        None => (tail, ""),
    };
    let path = path.trim_end_matches('/');
    let port = if port.is_empty() { String::new() } else { format!(":{port}") };
    format!("{scheme}://{}{port}{path}{query}", lower(host))
}

/// Lower case one character at a time, as the invariant culture maps them.
fn lower(text: &str) -> String {
    text.chars().map(|c| c.to_lowercase().next().unwrap_or(c)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const DEVICE_A: &str = "aaaaaaaa-0000-0000-0000-000000000000";
    const DEVICE_B: &str = "bbbbbbbb-0000-0000-0000-000000000000";

    fn object(value: Value) -> JsonObject {
        value.as_object().unwrap().clone()
    }

    #[test]
    fn keys_and_fingerprint() {
        assert_eq!(segment("TRT 1 HD"), "TRT%201%20HD");
        assert_eq!(segment("Ü*a~/"), "%C3%9C%2Aa~%2F");
        assert_eq!(unsegment(&segment("Ünlü / Kanal+1")), "Ünlü / Kanal+1");
        assert_eq!(norm(" HTTP://Host.Example:80/a/b/?x=Y "), "http://host.example/a/b?x=Y");
        assert_eq!(norm("https://h.example:443/"), "https://h.example");
        assert_eq!(norm("http://h.example:8080"), "http://h.example:8080");
        assert_eq!(norm("http://user:pw@H.example/x#frag"), "http://h.example/x");
        assert_eq!(norm("http://[::1]:80/"), "http://[::1]");
        assert_eq!(norm("not a url/"), "not a url");
        let fingerprint = account(true, "http://panel.example:8080", "user");
        assert_eq!(fingerprint.len(), 16);
        assert!(fingerprint.chars().all(|c| c.is_ascii_digit() || c.is_ascii_lowercase()));
        assert_eq!(fingerprint, account(true, "HTTP://PANEL.example:8080/", "user"));
        assert_ne!(fingerprint, account(true, "http://panel.example:8080", "other"));
        // SHA-256 of "m3u\nhttp://x.example/list.m3u", first 16 hex digits.
        let expected = hex(&Sha256::digest(b"m3u\nhttp://x.example/list.m3u"))[..16].to_owned();
        assert_eq!(account(false, "http://X.example/list.m3u/", ""), expected);
    }

    #[test]
    fn canonical_ignores_order_and_number_spelling() {
        let a: Value = serde_json::from_str(r#"{"b":5400.0,"a":[1,"x"]}"#).unwrap();
        let b: Value = serde_json::from_str(r#"{ "a": [1, "x"], "b": 5400 }"#).unwrap();
        assert_eq!(canonical(Some(&a)), canonical(Some(&b)));
        assert_eq!(canonical(Some(&a)), r#"{"a":[1,"x"],"b":5400}"#);
        assert_eq!(canonical(None), "null");
        let c: Value =
            serde_json::from_str(r#"{"p":1421.5,"t":"Ünlü's <a&b>+","big":1e20,"z":null,"f":false}"#).unwrap();
        assert_eq!(
            canonical(Some(&c)),
            r#"{"big":1E+20,"f":false,"p":1421.5,"t":"\u00DCnl\u00FC\u0027s \u003Ca\u0026b\u003E\u002B","z":null}"#
        );
    }

    #[test]
    fn doubles_as_the_other_side_writes_them() {
        assert_eq!(format_double(1421.5), "1421.5");
        assert_eq!(format_double(5400.0), "5400");
        assert_eq!(format_double(0.1), "0.1");
        assert_eq!(format_double(0.0001), "0.0001");
        assert_eq!(format_double(0.00001), "1E-05");
        assert_eq!(format_double(1e15), "1E+15");
        assert_eq!(format_double(123456789012345.0), "123456789012345");
        assert_eq!(format_double(-2.5e-7), "-2.5E-07");
        assert_eq!(format_double(1.2345678901234568e20), "1.2345678901234568E+20");
    }

    #[test]
    fn last_writer_wins() {
        let early = SyncRecord::new("k", 100, DEVICE_B, Some(JsonObject::new()));
        let late = SyncRecord::new("k", 200, DEVICE_A, None);
        assert!(std::ptr::eq(newer(&early, &late), &late));
        let tie = SyncRecord::new("k", 100, DEVICE_A, Some(JsonObject::new()));
        assert!(std::ptr::eq(newer(&tie, &early), &early));
        assert!(std::ptr::eq(newer(&early, &tie), &early));
        let same = early.clone();
        assert!(std::ptr::eq(newer(&early, &same), &early));

        let mut first = Records::new();
        first.insert("k".into(), early.clone());
        let mut second = Records::new();
        second.insert("k".into(), late.clone());
        second.insert("j".into(), tie.clone());
        let merged = merge([&first, &second]);
        assert_eq!(merged["k"], late);
        assert_eq!(merged["j"], tie);
    }

    #[test]
    fn old_deletions_are_not_written() {
        let records =
            [SyncRecord::new("x", 0, DEVICE_A, None), SyncRecord::new("y", 0, DEVICE_A, Some(JsonObject::new()))];
        let kept: Vec<String> = writable(&records, TOMBSTONE_MS + 1).into_iter().map(|r| r.key).collect();
        assert_eq!(kept, ["y"]);
        let kept: Vec<String> = writable(&records, TOMBSTONE_MS - 1).into_iter().map(|r| r.key).collect();
        assert_eq!(kept, ["x", "y"]);
    }

    /// A file as the Windows version writes it, byte for byte, with a record from the phone carrying a field
    /// this version does not know and a deletion.
    const FIXTURE: &str = concat!(
        r#"{"format":1,"device":{"id":"aaaaaaaa-0000-0000-0000-000000000000","name":"PC \u00C7al\u0131\u015Fma","#,
        r#""platform":"windows","app":"1.5.13"},"written":1730000060000,"records":["#,
        r#"{"k":"fav/0123456789abcdef/TRT%201%20HD","t":1730000000000,"dev":"aaaaaaaa-0000-0000-0000-000000000000","v":{}},"#,
        r#"{"k":"profile/default","t":1730000000001,"dev":"phone","extra":[1,2],"v":{"name":"Varsay\u0131lan","color":0}},"#,
        r#"{"k":"setting/language","t":1730000000002,"dev":"aaaaaaaa-0000-0000-0000-000000000000","d":true},"#,
        r#"{"k":"vod/default/0123456789abcdef/movie/1001","t":1730000000003,"dev":"aaaaaaaa-0000-0000-0000-000000000000","#,
        r#""v":{"pos":1421.5,"dur":5400,"updated":1729999995000,"title":"The Garfield Movie (2024) \u0026 \u0022more\u0022","#,
        r#""poster":"http://p/1.jpg","finished":false}}]}"#
    );

    #[test]
    fn reads_and_writes_the_windows_file_byte_for_byte() {
        let records = parse_file(FIXTURE);
        assert_eq!(records.len(), 4);
        assert!(records["setting/language"].deleted());
        let profile = &records["profile/default"];
        assert_eq!(profile.device, "phone");
        assert_eq!(profile.value.as_ref().unwrap()["name"], "Varsayılan");
        let movie = records["vod/default/0123456789abcdef/movie/1001"].value.as_ref().unwrap();
        assert_eq!(movie["title"], "The Garfield Movie (2024) & \"more\"");

        let device = SyncDevice {
            id: DEVICE_A.into(),
            name: "PC Çalışma".into(),
            platform: "windows".into(),
            app: "1.5.13".into(),
        };
        let written = file_json(&device, &writable(records.values(), 1_730_000_060_000), 1_730_000_060_000);
        assert_eq!(written, FIXTURE);
        assert_eq!(written_by(FIXTURE), Some(AppVersion::new(1, 5, 13)));
    }

    #[test]
    fn a_whole_double_is_written_without_a_point() {
        let mut value = JsonObject::new();
        value.insert("pos".into(), json!(600.0));
        value.insert("dur".into(), json!(2700.25));
        let record = SyncRecord::new("vod/x", 5, "d", Some(value));
        assert_eq!(
            to_json_string(&Value::Object(record.to_json())),
            r#"{"k":"vod/x","t":5,"dev":"d","v":{"pos":600,"dur":2700.25}}"#
        );
    }

    #[test]
    fn raw_fields_survive_and_deletion_flips_in_place() {
        let raw = object(json!({"k": "a", "x": 1, "t": 3, "dev": "p", "d": true, "y": "z"}));
        let record = SyncRecord::from_json(&raw).unwrap();
        assert!(record.deleted());
        assert_eq!(
            to_json_string(&Value::Object(record.to_json())),
            r#"{"k":"a","x":1,"t":3,"dev":"p","d":true,"y":"z"}"#
        );
        let mut live = record.clone();
        live.value = Some(object(json!({"n": 1})));
        assert_eq!(
            to_json_string(&Value::Object(live.to_json())),
            r#"{"k":"a","x":1,"t":3,"dev":"p","y":"z","v":{"n":1}}"#
        );
        // A record without "v" that is not deleted has an empty value.
        let bare = SyncRecord::from_json(&object(json!({"k": "b", "t": 1.9}))).unwrap();
        assert_eq!(bare.value, Some(JsonObject::new()));
        assert_eq!(bare.time, 1);
        assert!(SyncRecord::from_json(&object(json!({"k": ""}))).is_none());
    }

    #[test]
    fn other_formats_and_broken_files_have_no_records() {
        assert!(parse_file("not json").is_empty());
        assert!(parse_file(r#"{"format":2,"records":[{"k":"a","t":1,"dev":"x","v":{}}]}"#).is_empty());
        assert!(parse_file(r#"{"format":1}"#).is_empty());
        let doubled = parse_file(
            r#"{"format":1,"records":[{"k":"a","t":2,"dev":"x","v":{"n":2}},{"k":"a","t":1,"dev":"y","v":{"n":1}},5]}"#,
        );
        assert_eq!(doubled["a"].time, 2);
    }

    #[test]
    fn hash_follows_the_canonical_records() {
        let a = SyncRecord::new("b", 1, "d", Some(object(json!({"x": 1, "y": 2.0}))));
        let b = SyncRecord::new("a", 1, "d", None);
        let reordered = SyncRecord::new("b", 1, "d", Some(object(json!({"y": 2, "x": 1}))));
        assert_eq!(records_hash([&a, &b]), records_hash([&b, &reordered]));
        let text = r#"[{"d":true,"dev":"d","k":"a","t":1},{"dev":"d","k":"b","t":1,"v":{"x":1,"y":2}}]"#;
        assert_eq!(records_hash([&a, &b]), hex(&Sha256::digest(text.as_bytes())));
        assert!(a.same_as(Some(&reordered)));
        assert!(!a.same_as(Some(&b)));
        assert!(!a.same_as(None));
    }

    #[test]
    fn versions() {
        assert_eq!(written_by(r#"{"device":{"app":"1.5.11+abc"}}"#), Some(AppVersion::new(1, 5, 11)));
        assert_eq!(written_by(r#"{"device":{"app":"test"}}"#), None);
        assert_eq!(written_by(r#"{"device":{"app":"2"}}"#), None);
        assert_eq!(written_by(r#"{"device":{}}"#), None);
        assert!(AppVersion::new(1, 5, 11) < AppVersion::new(1, 5, 12));
        assert!(AppVersion::parse("1.5").unwrap() < AppVersion::new(1, 5, 0));
        assert!(AppVersion::OLDEST < AppVersion::new(1, 5, 12));
    }
}
