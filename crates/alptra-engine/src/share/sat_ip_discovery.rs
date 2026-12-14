//! Finding SAT>IP servers: an SSDP search, then each answer's device description.

use std::collections::HashSet;
use std::io::Read;
use std::net::{IpAddr, Ipv4Addr, SocketAddr, ToSocketAddrs, UdpSocket};
use std::time::{Duration, Instant};

use quick_xml::events::Event as XmlEvent;
use quick_xml::Reader;

use super::Cancel;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SatIpDevice {
    pub name: String,
    pub host: String,
    pub port: i32,
    pub capabilities: String,
}

const SEARCH: &str = "M-SEARCH * HTTP/1.1\r\nHOST: 239.255.255.250:1900\r\nMAN: \"ssdp:discover\"\r\nMX: 1\r\nST: urn:ses-com:device:SatIPServer:1\r\n\r\n";

/// Answers are taken this long.
const LISTEN: Duration = Duration::from_secs(3);

/// A description larger than this is passed over.
const MAX_DESCRIPTION: usize = 128 * 1024;

/// The servers that answer within 3 seconds (8 at most), each once.
pub fn discover(cancel: Option<&Cancel>) -> Vec<SatIpDevice> {
    let locations = search(cancel);
    let agent = ureq::AgentBuilder::new().redirects(0).timeout(Duration::from_secs(2)).build();
    let mut result: Vec<SatIpDevice> = Vec::new();
    for (location, address) in locations {
        if cancel.is_some_and(Cancel::is_cancelled) {
            break;
        }
        result.extend(describe(&agent, &location, address));
    }
    distinct(result)
}

fn search(cancel: Option<&Cancel>) -> Vec<(url::Url, IpAddr)> {
    let mut locations: Vec<(url::Url, IpAddr)> = Vec::new();
    let Ok(socket) = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)) else { return locations };
    if socket.send_to(SEARCH.as_bytes(), (Ipv4Addr::new(239, 255, 255, 250), 1900)).is_err() {
        return locations;
    }
    let until = Instant::now() + LISTEN;
    let mut buffer = [0u8; 2048];
    while locations.len() < 8 && !cancel.is_some_and(Cancel::is_cancelled) {
        let left = until.saturating_duration_since(Instant::now());
        if left.is_zero() {
            break;
        }
        let _ = socket.set_read_timeout(Some(left.min(Duration::from_millis(200))));
        let Ok((length, from)) = socket.recv_from(&mut buffer) else { continue };
        let Some(location) = location(&buffer[..length]) else { continue };
        if resolves_to(&location, from) && !locations.iter().any(|(l, _)| *l == location) {
            locations.push((location, from.ip()));
        }
    }
    locations
}

/// The `LOCATION:` of an SSDP answer, when it is a plain http URL.
pub fn location(response: &[u8]) -> Option<url::Url> {
    let text: String = response.iter().map(|&b| if b < 128 { b as char } else { '?' }).collect();
    let line = text.split("\r\n").find(|l| l.get(..9).is_some_and(|h| h.eq_ignore_ascii_case("location:")))?;
    let value = line.split_once(':')?.1.trim();
    let url = url::Url::parse(value).ok()?;
    (url.scheme() == "http" && url.username().is_empty() && url.password().is_none() && url.host_str().is_some())
        .then_some(url)
}

/// The location's host names the server that answered: no one points discovery elsewhere.
fn resolves_to(location: &url::Url, from: SocketAddr) -> bool {
    let Some(host) = location.host() else { return false };
    let host = match host {
        url::Host::Ipv4(v4) => return IpAddr::V4(v4) == from.ip(),
        url::Host::Ipv6(v6) => return IpAddr::V6(v6) == from.ip(),
        url::Host::Domain(name) => name.to_string(),
    };
    (host.as_str(), 0).to_socket_addrs().is_ok_and(|mut addresses| addresses.any(|a| a.ip() == from.ip()))
}

fn describe(agent: &ureq::Agent, location: &url::Url, address: IpAddr) -> Option<SatIpDevice> {
    let response = match agent.get(location.as_str()).call() {
        Ok(response) => response,
        Err(_) => return None,
    };
    if !(200..300).contains(&response.status()) {
        return None;
    }
    let port = response
        .header("X-SATIP-RTSP-Port")
        .and_then(|p| p.trim().parse::<i32>().ok())
        .filter(|p| (1..=65535).contains(p))
        .unwrap_or(554);
    let mut body = Vec::new();
    response.into_reader().take(MAX_DESCRIPTION as u64 + 1).read_to_end(&mut body).ok()?;
    if body.len() > MAX_DESCRIPTION {
        return None;
    }
    let [device_type, name, capabilities] = description(&body, ["deviceType", "friendlyName", "X_SATIPCAP"])?;
    if !device_type.to_ascii_lowercase().contains("satipserver") {
        return None;
    }
    Some(SatIpDevice { name, host: address.to_string(), port, capabilities })
}

/// The text of the first element of each local name, trimmed; None for a document that is
/// not well formed or has a DOCTYPE.
pub fn description<const N: usize>(xml: &[u8], names: [&str; N]) -> Option<[String; N]> {
    let mut reader = Reader::from_reader(xml);
    reader.config_mut().check_end_names = true;
    let mut values: [Option<String>; N] = std::array::from_fn(|_| None);
    // The elements being read: which name, and how deep it began.
    let mut open: Vec<(usize, usize)> = Vec::new();
    let mut texts: [String; N] = std::array::from_fn(|_| String::new());
    let mut depth = 0usize;
    let mut seen_root = false;
    let mut buffer = Vec::new();
    loop {
        match reader.read_event_into(&mut buffer).ok()? {
            XmlEvent::DocType(_) => return None,
            XmlEvent::Start(start) => {
                if depth == 0 && seen_root {
                    return None;
                }
                seen_root = true;
                depth += 1;
                let local = start.local_name();
                if let Some(index) = names.iter().position(|n| n.as_bytes() == local.as_ref()) {
                    if values[index].is_none() && !open.iter().any(|(i, _)| *i == index) {
                        open.push((index, depth));
                    }
                }
            }
            XmlEvent::Empty(start) => {
                if depth == 0 && seen_root {
                    return None;
                }
                seen_root = true;
                let local = start.local_name();
                if let Some(index) = names.iter().position(|n| n.as_bytes() == local.as_ref()) {
                    if values[index].is_none() && !open.iter().any(|(i, _)| *i == index) {
                        values[index] = Some(String::new());
                    }
                }
            }
            XmlEvent::End(_) => {
                if let Some(at) = open.iter().position(|(_, d)| *d == depth) {
                    let (index, _) = open.remove(at);
                    values[index] = Some(texts[index].trim().to_string());
                }
                depth = depth.checked_sub(1)?;
            }
            XmlEvent::Text(text) => {
                if depth == 0 {
                    if text.iter().any(|b| !b.is_ascii_whitespace()) {
                        return None;
                    }
                    continue;
                }
                let text = text.unescape().ok()?;
                for (index, _) in &open {
                    texts[*index].push_str(&text);
                }
            }
            XmlEvent::CData(data) => {
                let data = String::from_utf8_lossy(&data).into_owned();
                for (index, _) in &open {
                    texts[*index].push_str(&data);
                }
            }
            XmlEvent::Eof => break,
            _ => {}
        }
        buffer.clear();
    }
    if depth != 0 || !seen_root {
        return None;
    }
    Some(values.map(Option::unwrap_or_default))
}

/// The distinct ones, the first kept.
pub fn distinct(devices: Vec<SatIpDevice>) -> Vec<SatIpDevice> {
    let mut seen = HashSet::new();
    devices.into_iter().filter(|d| seen.insert((d.host.clone(), d.port))).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn locations() {
        let answer = b"HTTP/1.1 200 OK\r\nCACHE-CONTROL: max-age=1800\r\nLocation: http://192.168.1.20:8080/desc.xml\r\nST: urn:ses-com:device:SatIPServer:1\r\n\r\n";
        assert_eq!(location(answer).unwrap().as_str(), "http://192.168.1.20:8080/desc.xml");
        assert!(location(b"HTTP/1.1 200 OK\r\nLOCATION: https://192.168.1.20/d.xml\r\n\r\n").is_none());
        assert!(location(b"HTTP/1.1 200 OK\r\nLOCATION: http://user@192.168.1.20/d.xml\r\n\r\n").is_none());
        assert!(location(b"HTTP/1.1 200 OK\r\n\r\n").is_none());
        let url = url::Url::parse("http://192.168.1.20/d.xml").unwrap();
        assert!(resolves_to(&url, "192.168.1.20:1900".parse().unwrap()));
        assert!(!resolves_to(&url, "192.168.1.21:1900".parse().unwrap()));
    }

    #[test]
    fn descriptions() {
        let xml = br#"<?xml version="1.0"?>
<root xmlns="urn:schemas-upnp-org:device-1-0"><device>
  <deviceType>urn:ses-com:device:SatIPServer:1</deviceType>
  <friendlyName> Living room &amp; box </friendlyName>
  <satip:X_SATIPCAP xmlns:satip="urn:ses-com:satip">DVBS2-4</satip:X_SATIPCAP>
</device></root>"#;
        let [kind, name, caps] = description(xml, ["deviceType", "friendlyName", "X_SATIPCAP"]).unwrap();
        assert_eq!(kind, "urn:ses-com:device:SatIPServer:1");
        assert_eq!(name, "Living room & box");
        assert_eq!(caps, "DVBS2-4");
        let [_, none] = description(b"<root><deviceType>x</deviceType></root>", ["deviceType", "friendlyName"]).unwrap();
        assert_eq!(none, "");
        assert!(description(b"<!DOCTYPE root [<!ENTITY a \"b\">]><root/>", ["root"]).is_none());
        assert!(description(b"<root><a></b></root>", ["a"]).is_none());
        assert!(description(b"<root>", ["a"]).is_none());
        let twice = vec![
            SatIpDevice { name: "a".into(), host: "h".into(), port: 554, capabilities: String::new() },
            SatIpDevice { name: "b".into(), host: "h".into(), port: 554, capabilities: String::new() },
        ];
        assert_eq!(distinct(twice).len(), 1);
    }
}
