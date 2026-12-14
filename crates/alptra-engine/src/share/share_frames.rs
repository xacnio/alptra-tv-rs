//! Frame format: `length (4 bytes, big endian, of type + payload) | type | payload`.
//! Type 1 is a JSON control message of at most 64 KiB, type 2 a slot byte and whole TS packets.

use std::fmt;
use std::io::{self, Read};

use anyhow::{bail, Result};
use serde::de::{self, Deserializer, IgnoredAny, MapAccess, SeqAccess, Visitor};
use serde_json::{Map, Value};

use super::share_protocol::{CONTROL_FRAME, MAX_CONTROL, MAX_FRAME, STREAM_FRAME, TS_PACKET};

/// A control message: one JSON object.
pub type JsonObject = Map<String, Value>;

/// A frame broke the framing rules; the connection is closed.
#[derive(Debug, Clone)]
pub struct ShareProtocolError(pub String);

impl fmt::Display for ShareProtocolError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for ShareProtocolError {}

pub(crate) fn protocol_error(message: &str) -> anyhow::Error {
    ShareProtocolError(message.to_string()).into()
}

/// Whether an error is a broken frame or message rather than a lost connection.
pub fn is_protocol_error(error: &anyhow::Error) -> bool {
    error.downcast_ref::<ShareProtocolError>().is_some()
}

/// Builds a control message from `"name" => value` pairs, in order.
macro_rules! json {
    ($($key:expr => $value:expr),* $(,)?) => {{
        #[allow(unused_mut)]
        let mut message = $crate::share::share_frames::JsonObject::new();
        $(message.insert(($key).to_string(), serde_json::Value::from($value));)*
        message
    }};
}
pub(crate) use json;

/// A control frame, ready to write. Only the server's `channels` answer with
/// a list may be larger than 64 KiB (up to the 1 MiB of any frame).
pub fn control(message: &JsonObject) -> Result<Vec<u8>> {
    let json = serde_json::to_vec(message)?;
    let list = is_channel_list(message);
    let limit = if list { MAX_FRAME - 1 } else { MAX_CONTROL };
    if json.len() > limit {
        return Err(protocol_error(if list { "channel list over 1 MiB" } else { "control message over 64 KiB" }));
    }
    let mut frame = Vec::with_capacity(5 + json.len());
    frame.extend_from_slice(&(json.len() as u32 + 1).to_be_bytes());
    frame.push(CONTROL_FRAME);
    frame.extend_from_slice(&json);
    Ok(frame)
}

/// A stream frame of whole TS packets on a slot (0 main, 1..9 extra).
pub fn stream(slot: u8, packets: &[u8]) -> Result<Vec<u8>> {
    if !packets.len().is_multiple_of(TS_PACKET) {
        bail!("a stream frame carries whole TS packets");
    }
    let length = 2 + packets.len();
    if length > MAX_FRAME {
        return Err(protocol_error("stream frame over 1 MiB"));
    }
    let mut frame = Vec::with_capacity(4 + length);
    frame.extend_from_slice(&(length as u32).to_be_bytes());
    frame.push(STREAM_FRAME);
    frame.push(slot);
    frame.extend_from_slice(packets);
    Ok(frame)
}

/// Nesting deeper than this is refused, as the format's JSON readers do.
const MAX_DEPTH: usize = 64;

/// The JSON of a control payload, or an error that closes the connection.
pub fn parse_control(payload: &[u8]) -> Result<JsonObject> {
    if payload.len() > MAX_FRAME - 1 {
        return Err(protocol_error("control message over 1 MiB"));
    }
    // Whatever a hostile peer sends (too deep, duplicate names, not JSON) is a protocol error, never a crash.
    let message = match serde_json::from_slice::<TopLevel>(payload) {
        Ok(TopLevel(Some(message))) => message,
        Ok(TopLevel(None)) => return Err(protocol_error("control message is not an object")),
        Err(_) => return Err(protocol_error("control message is not usable JSON")),
    };
    if message.values().any(|v| depth(v) + 1 > MAX_DEPTH) {
        return Err(protocol_error("control message is not usable JSON"));
    }
    // Over 64 KiB only the server's channel list may be.
    if payload.len() > MAX_CONTROL && !is_channel_list(&message) {
        return Err(protocol_error("control message over 64 KiB"));
    }
    Ok(message)
}

fn depth(value: &Value) -> usize {
    match value {
        Value::Array(items) => 1 + items.iter().map(depth).max().unwrap_or(0),
        Value::Object(map) => 1 + map.values().map(depth).max().unwrap_or(0),
        _ => 0,
    }
}

/// The top level of a message: an object without repeated names, or nothing.
struct TopLevel(Option<JsonObject>);

impl<'de> de::Deserialize<'de> for TopLevel {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserializer.deserialize_any(TopVisitor)
    }
}

struct TopVisitor;

impl<'de> Visitor<'de> for TopVisitor {
    type Value = TopLevel;

    fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str("a JSON value")
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<TopLevel, A::Error> {
        let mut message = JsonObject::new();
        while let Some(key) = map.next_key::<String>()? {
            if message.contains_key(&key) {
                return Err(de::Error::custom("duplicate name"));
            }
            let value: Value = map.next_value()?;
            message.insert(key, value);
        }
        Ok(TopLevel(Some(message)))
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<TopLevel, A::Error> {
        while seq.next_element::<IgnoredAny>()?.is_some() {}
        Ok(TopLevel(None))
    }

    fn visit_bool<E>(self, _: bool) -> Result<TopLevel, E> {
        Ok(TopLevel(None))
    }

    fn visit_i64<E>(self, _: i64) -> Result<TopLevel, E> {
        Ok(TopLevel(None))
    }

    fn visit_u64<E>(self, _: u64) -> Result<TopLevel, E> {
        Ok(TopLevel(None))
    }

    fn visit_f64<E>(self, _: f64) -> Result<TopLevel, E> {
        Ok(TopLevel(None))
    }

    fn visit_str<E>(self, _: &str) -> Result<TopLevel, E> {
        Ok(TopLevel(None))
    }

    fn visit_unit<E>(self) -> Result<TopLevel, E> {
        Ok(TopLevel(None))
    }
}

/// The server's `channels` answer carrying a list: the one message allowed past 64 KiB.
pub fn is_channel_list(message: &JsonObject) -> bool {
    kind(message) == "channels" && matches!(message.get("list"), Some(Value::Array(_)))
}

/// The kind of a control message, or empty.
pub fn kind(message: &JsonObject) -> String {
    text(message, "t")
}

pub fn text(message: &JsonObject, name: &str) -> String {
    match message.get(name) {
        Some(Value::String(text)) => text.clone(),
        _ => String::new(),
    }
}

pub fn flag(message: &JsonObject, name: &str) -> bool {
    matches!(message.get(name), Some(Value::Bool(true)))
}

/// A whole number; a real one is cut to its whole part.
pub fn number(message: &JsonObject, name: &str, fallback: i64) -> i64 {
    match message.get(name) {
        Some(Value::Number(n)) => match n.as_i64() {
            Some(whole) => whole,
            None => match n.as_f64() {
                Some(real) if real.is_finite() => real as i64,
                _ => fallback,
            },
        },
        _ => fallback,
    }
}

pub fn real(message: &JsonObject, name: &str, fallback: f64) -> f64 {
    match message.get(name) {
        Some(Value::Number(n)) => n.as_f64().filter(|r| r.is_finite()).unwrap_or(fallback),
        _ => fallback,
    }
}

/// Reads frames into one owned buffer; a payload is valid until the next read. The server reads with the 64 KiB
/// control limit; a client allows control frames up to 1 MiB for the channel list, and [`parse_control`] refuses
/// any other message over 64 KiB.
pub struct FrameReader<R: Read> {
    stream: R,
    max_control: usize,
    header: [u8; 5],
    buffer: Vec<u8>,
}

impl<R: Read> FrameReader<R> {
    pub fn new(stream: R) -> Self {
        Self::with_limit(stream, MAX_CONTROL)
    }

    pub fn with_limit(stream: R, max_control: usize) -> Self {
        Self { stream, max_control, header: [0; 5], buffer: vec![0; 64 * 1024] }
    }

    pub fn get_ref(&self) -> &R {
        &self.stream
    }

    /// The next frame; None when the other side closed cleanly between frames.
    pub fn read(&mut self) -> Result<Option<(u8, &[u8])>> {
        if !fill(&mut self.stream, &mut self.header[..4], true)? {
            return Ok(None);
        }
        let length = u32::from_be_bytes([self.header[0], self.header[1], self.header[2], self.header[3]]) as usize;
        if !(1..=MAX_FRAME).contains(&length) {
            return Err(protocol_error(&format!("frame length {length} out of range")));
        }
        fill(&mut self.stream, &mut self.header[4..5], false)?;
        let kind = self.header[4];
        let payload = length - 1;
        if kind == CONTROL_FRAME && payload > self.max_control {
            return Err(protocol_error("control message over 64 KiB"));
        }
        if self.buffer.len() < payload {
            let grown = payload.max(self.buffer.len() * 2);
            self.buffer.resize(grown, 0);
        }
        fill(&mut self.stream, &mut self.buffer[..payload], false)?;
        Ok(Some((kind, &self.buffer[..payload])))
    }
}

fn fill<R: Read>(stream: &mut R, into: &mut [u8], allow_end: bool) -> Result<bool> {
    let mut have = 0;
    while have < into.len() {
        let read = match stream.read(&mut into[have..]) {
            Ok(n) => n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e.into()),
        };
        if read == 0 {
            if allow_end && have == 0 {
                return Ok(false);
            }
            return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "connection closed inside a frame").into());
        }
        have += read;
    }
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::share::share_stores::ShareChannel;
    use std::io::Cursor;

    fn frame(length: u32, kind: u8) -> Vec<u8> {
        let mut bytes = length.to_be_bytes().to_vec();
        bytes.push(kind);
        bytes
    }

    #[test]
    fn frames_round_trip() {
        let control = control(&json! { "t" => "watch", "key" => "sat:1:100" }).unwrap();
        assert_eq!(u32::from_be_bytes(control[..4].try_into().unwrap()) as usize, control.len() - 4);
        assert_eq!(control[4], 1);
        // Byte for byte what the other implementation writes.
        assert_eq!(&control[5..], br#"{"t":"watch","key":"sat:1:100"}"#);

        let mut packets = vec![0u8; 3 * 188];
        for i in 0..3 {
            packets[i * 188] = 0x47;
        }
        let stream_frame = stream(2, &packets).unwrap();
        assert!(stream_frame[4] == 2 && stream_frame[5] == 2 && stream_frame.len() == 6 + packets.len());
        assert_eq!(u32::from_be_bytes(stream_frame[..4].try_into().unwrap()) as usize, 2 + packets.len());

        let mut both = control.clone();
        both.extend(&stream_frame);
        let mut reader = FrameReader::new(Cursor::new(both));
        let (kind1, payload) = reader.read().unwrap().unwrap();
        assert!(kind1 == 1 && kind(&parse_control(payload).unwrap()) == "watch");
        let (kind2, payload) = reader.read().unwrap().unwrap();
        assert!(kind2 == 2 && payload.len() == 1 + packets.len() && payload[0] == 2);
        assert!(reader.read().unwrap().is_none());

        assert!(super::stream(0, &[0u8; 100]).is_err());
        let pad = "x".repeat(70_000);
        assert!(super::control(&json! { "t" => "x", "pad" => pad.as_str() }).is_err());
    }

    #[test]
    fn broken_frames_close() {
        let huge = frame((1 << 20) + 1, 2);
        assert!(is_protocol_error(&FrameReader::new(Cursor::new(huge)).read().unwrap_err()));
        let big_json = frame(70_000, 1);
        assert!(is_protocol_error(&FrameReader::new(Cursor::new(big_json)).read().unwrap_err()));
        assert!(FrameReader::new(Cursor::new(vec![0u8; 4])).read().is_err());
        let control = control(&json! { "t" => "watch" }).unwrap();
        let cut = control[..control.len() - 3].to_vec();
        let error = FrameReader::new(Cursor::new(cut)).read().unwrap_err();
        assert!(!is_protocol_error(&error));
    }

    #[test]
    fn channel_list_is_the_one_big_message() {
        let list: Vec<Value> = (0..3000)
            .map(|i| {
                Value::Object(
                    ShareChannel::new(&format!("sat:1:{i}"), i, &format!("Channel {i}"), false, false, "1:11054:H:30000", "")
                        .to_json(),
                )
            })
            .collect();
        let list_frame = control(&json! { "t" => "channels", "version" => "v", "list" => list }).unwrap();
        assert!(list_frame.len() > MAX_CONTROL);
        let mut client = FrameReader::with_limit(Cursor::new(list_frame.clone()), MAX_FRAME - 1);
        let (_, payload) = client.read().unwrap().unwrap();
        assert_eq!(parse_control(payload).unwrap()["list"].as_array().unwrap().len(), 3000);
        assert!(FrameReader::new(Cursor::new(list_frame)).read().is_err());

        let pad = "x".repeat(70_000);
        let big_other = serde_json::to_vec(&json! { "t" => "status", "pad" => pad.as_str() }).unwrap();
        assert!(parse_control(&big_other).is_err());
        let no_list = serde_json::to_vec(&json! { "t" => "channels", "pad" => pad.as_str() }).unwrap();
        assert!(parse_control(&no_list).is_err());
    }

    #[test]
    fn hostile_json() {
        assert!(parse_control(b"[1,2]").is_err());
        assert!(parse_control(b"\"x\"").is_err());
        assert!(parse_control(br#"{"t":"a","t":"b"}"#).is_err());
        assert!(parse_control(b"{not json").is_err());
        let deep = format!("{{\"a\":{}1{}}}", "[".repeat(64), "]".repeat(64));
        assert!(parse_control(deep.as_bytes()).is_err());
        let fine = format!("{{\"a\":{}1{}}}", "[".repeat(63), "]".repeat(63));
        assert!(parse_control(fine.as_bytes()).is_ok());
        let message = parse_control(br#"{"n":12.7,"s":"x","b":true,"r":"5"}"#).unwrap();
        assert_eq!(number(&message, "n", 0), 12);
        assert_eq!(number(&message, "r", -1), -1);
        assert_eq!(text(&message, "n"), "");
        assert!(flag(&message, "b") && !flag(&message, "s"));
        assert_eq!(real(&message, "n", 0.0), 12.7);
    }
}
