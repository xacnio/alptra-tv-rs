//! Fixed constants and rules of the tuner-sharing protocol (format 1).

use std::net::IpAddr;
use std::time::Duration;

use base64::Engine;
use icu_properties::props::GeneralCategory;
use icu_properties::CodePointMapData;
use rustls::{CipherSuite, ProtocolVersion};
use sha2::{Digest, Sha256};

pub const VERSION: i64 = 1;

/// UDP port for discovery.
pub const DISCOVERY_PORT: u16 = 47470;

/// TLS listener port, or the next free of 47472-47479.
pub const SERVICE_PORT: u16 = 47471;
pub const LAST_SERVICE_PORT: u16 = 47479;

/// What a client broadcasts: ASCII, no newline.
pub const DISCOVERY_QUERY: &str = "ALPTRA-TUNER?1";

pub const MAX_DISCOVERY_REPLY: usize = 1200;

/// A frame (type + payload) over this closes the connection.
pub const MAX_FRAME: usize = 1 << 20;

/// A control JSON over this closes the connection.
pub const MAX_CONTROL: usize = 64 * 1024;

pub const CONTROL_FRAME: u8 = 1;
pub const STREAM_FRAME: u8 = 2;

pub const TS_PACKET: usize = 188;

/// The client gives its player 7 packets a datagram, as the engine does.
pub const PACKETS_PER_DATAGRAM: usize = 7;

/// A stream frame goes at least every 20 ms or every 64 KiB.
pub const BATCH_INTERVAL: Duration = Duration::from_millis(20);
pub const BATCH_BYTES: usize = 64 * 1024;

pub const PAIRING_WINDOW: Duration = Duration::from_secs(120);
pub const PING_INTERVAL: Duration = Duration::from_secs(15);
pub const IDLE_TIMEOUT: Duration = Duration::from_secs(45);

/// The engine's extra services: wire slots 1..9 are its EXTRA slots 0..8.
pub const EXTRA_SLOTS: i32 = 9;

pub const SOCKET_BUFFER: usize = 1 << 20;

/// A server's list is taken up to this many channels. A real one fits about
/// 5000 in its 1 MiB; a client gives each row one of 32768 odd service ids.
pub const MAX_CHANNELS: usize = 16384;

/// "host", "host:port", "[v6]:port" or a bare IPv6 address; the port 47471 when none is given.
pub fn try_endpoint(text: &str) -> Option<(String, u16)> {
    let text = text.trim();
    if text.is_empty() || text.encode_utf16().count() > 255 {
        return None;
    }
    let mut port = SERVICE_PORT;
    let host: &str;
    if let Some(inner) = text.strip_prefix('[') {
        let close = inner.find(']')?;
        host = &inner[..close];
        let rest = &inner[close + 1..];
        if let Some(number) = rest.strip_prefix(':') {
            port = parse_port(number)?;
        }
    } else if text.matches(':').count() == 1 {
        let colon = text.find(':')?;
        host = &text[..colon];
        port = parse_port(&text[colon + 1..])?;
    } else {
        // A name, an IPv4 address, or a bare IPv6 one.
        host = text;
    }
    (!host.is_empty() && (parse_ip(host).is_some() || is_dns_name(host))).then(|| (host.to_string(), port))
}

fn parse_port(text: &str) -> Option<u16> {
    let value: i64 = parse_int(text)?;
    (1..=65535).contains(&value).then_some(value as u16)
}

/// Like int.TryParse: optional surrounding white space and a sign.
pub(crate) fn parse_int(text: &str) -> Option<i64> {
    text.trim().parse::<i32>().ok().map(i64::from)
}

/// An address as IPAddress.TryParse takes it, a scope id on IPv6 included.
pub fn parse_ip(text: &str) -> Option<IpAddr> {
    if let Ok(address) = text.parse::<IpAddr>() {
        return Some(address);
    }
    let (address, scope) = text.split_once('%')?;
    if scope.is_empty() {
        return None;
    }
    address.parse::<std::net::Ipv6Addr>().ok().map(IpAddr::V6)
}

/// A host name as Uri.CheckHostName calls one DNS: dot-separated labels of letters, digits, '-' and '_'.
fn is_dns_name(host: &str) -> bool {
    let host = host.strip_suffix('.').unwrap_or(host);
    if host.is_empty() || host.len() > 255 {
        return false;
    }
    host.split('.').all(|label| {
        !label.is_empty()
            && label.len() <= 63
            && label.bytes().next().is_some_and(|b| b.is_ascii_alphanumeric())
            && label.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    })
}

// --- TLS versions and suites ---

/// The only TLS 1.2 suites: ECDHE (forward secrecy), ECDSA (the certificate), AEAD.
pub const TLS12_SUITES: [CipherSuite; 3] = [
    CipherSuite::TLS_ECDHE_ECDSA_WITH_AES_128_GCM_SHA256,
    CipherSuite::TLS_ECDHE_ECDSA_WITH_AES_256_GCM_SHA384,
    CipherSuite::TLS_ECDHE_ECDSA_WITH_CHACHA20_POLY1305_SHA256,
];

/// What was negotiated is allowed: any TLS 1.3 suite, or one of the three TLS 1.2 suites.
/// Both sides check this right after the handshake and close before any frame otherwise.
pub fn tls_acceptable(version: Option<ProtocolVersion>, suite: Option<CipherSuite>) -> bool {
    match version {
        Some(ProtocolVersion::TLSv1_3) => true,
        Some(ProtocolVersion::TLSv1_2) => suite.is_some_and(|s| TLS12_SUITES.contains(&s)),
        _ => false,
    }
}

// --- the pairing code ---

/// `uint32 big-endian of SHA-256(fp_hex_ascii || client_nonce || server_nonce)[0..4] mod 1 000 000`.
pub fn pairing_code(fingerprint_hex: &str, client_nonce: &[u8], server_nonce: &[u8]) -> u32 {
    let mut hash = Sha256::new();
    hash.update(fingerprint_hex.as_bytes());
    hash.update(client_nonce);
    hash.update(server_nonce);
    let hash = hash.finalize();
    u32::from_be_bytes([hash[0], hash[1], hash[2], hash[3]]) % 1_000_000
}

/// Six digits with a space: `123 456`.
pub fn format_code(code: u32) -> String {
    let digits = format!("{code:06}");
    format!("{} {}", &digits[..3], &digits[3..])
}

// --- identities and secrets ---

const BASE32_ALPHABET: &[u8; 32] = b"abcdefghijklmnopqrstuvwxyz234567";

pub(crate) fn random_bytes<const N: usize>() -> [u8; N] {
    let mut bytes = [0u8; N];
    super::tls::fill_random(&mut bytes);
    bytes
}

/// A random 26-character base32 id (128 bits), as a server id or a client id.
pub fn new_id() -> String {
    let bytes: [u8; 16] = random_bytes();
    let mut text = String::with_capacity(26);
    let (mut buffer, mut bits) = (0u32, 0u32);
    for b in bytes {
        buffer = (buffer << 8) | b as u32;
        bits += 8;
        while bits >= 5 {
            text.push(BASE32_ALPHABET[((buffer >> (bits - 5)) & 31) as usize] as char);
            bits -= 5;
        }
        buffer &= (1 << bits) - 1;
    }
    if bits > 0 {
        text.push(BASE32_ALPHABET[((buffer << (5 - bits)) & 31) as usize] as char);
    }
    text
}

pub fn is_id(id: &str) -> bool {
    (8..=64).contains(&id.len()) && id.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-' || c == b'_')
}

/// A server id is exactly 26 base32 characters.
pub fn is_server_id(id: &str) -> bool {
    id.len() == 26 && id.bytes().all(|c| BASE32_ALPHABET.contains(&c.to_ascii_lowercase()))
}

pub fn new_nonce() -> [u8; 16] {
    random_bytes()
}

/// Pairing: the client commits to its nonce before it sees the server's: SHA-256 of it, hex.
pub fn commit(client_nonce: &[u8]) -> String {
    hex(&Sha256::digest(client_nonce))
}

/// The revealed nonce is the one committed to; compared in constant time.
pub fn commit_matches(client_nonce: &[u8], commit: &[u8]) -> bool {
    commit.len() == 32 && fixed_time_equals(&Sha256::digest(client_nonce), commit)
}

pub fn new_token() -> String {
    base64_url(&random_bytes::<32>())
}

/// What a server keeps of a token: SHA-256 of its text.
pub fn token_hash(token: &str) -> Vec<u8> {
    Sha256::digest(token.as_bytes()).to_vec()
}

pub fn token_matches(token: &str, stored_hash: &[u8]) -> bool {
    stored_hash.len() == 32 && fixed_time_equals(&Sha256::digest(token.as_bytes()), stored_hash)
}

pub fn fixed_time_equals(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

pub fn try_hex(text: &str, bytes: usize) -> Option<Vec<u8>> {
    if text.len() != bytes * 2 || !text.is_ascii() {
        return None;
    }
    (0..bytes).map(|i| u8::from_str_radix(&text[i * 2..i * 2 + 2], 16).ok()).collect()
}

pub fn base64_url(bytes: &[u8]) -> String {
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
}

/// The fingerprint: SHA-256 of the DER certificate, lowercase hex.
pub fn fingerprint(der: &[u8]) -> String {
    hex(&Sha256::digest(der))
}

/// A name shown on the other device: no control, format or bidi characters
/// (a name must not reorder or hide the text around it in a prompt), at most 64 characters.
pub fn clean_name(name: &str) -> String {
    if name.trim().is_empty() {
        return "?".into();
    }
    let categories = CodePointMapData::<GeneralCategory>::new();
    // Judged per UTF-16 unit as the format defines it: characters past the BMP (surrogate pairs) stay.
    let clean: String = name
        .chars()
        .filter(|&c| {
            (c as u32) > 0xFFFF
                || !matches!(
                    categories.get(c),
                    GeneralCategory::Control
                        | GeneralCategory::Format
                        | GeneralCategory::LineSeparator
                        | GeneralCategory::ParagraphSeparator
                        | GeneralCategory::PrivateUse
                        | GeneralCategory::Unassigned
                )
        })
        .collect();
    let clean = clean.trim();
    let mut out = String::new();
    let mut units = 0;
    for c in clean.chars() {
        units += c.len_utf16();
        if units > 64 {
            break;
        }
        out.push(c);
    }
    if out.is_empty() {
        "?".into()
    } else {
        out
    }
}

// --- rule 1: same LAN only ---

/// IPv4-mapped IPv6 as IPv4; anything else unchanged.
pub fn unmap(address: IpAddr) -> IpAddr {
    match address {
        IpAddr::V6(v6) => v6.to_ipv4_mapped().map(IpAddr::V4).unwrap_or(address),
        v4 => v4,
    }
}

/// Private IPv4 (10/8, 172.16/12, 192.168/16, 169.254/16), IPv6 link-local
/// (fe80::/10) or ULA (fc00::/7). Loopback only when `allow_loopback`.
pub fn is_private(address: IpAddr, allow_loopback: bool) -> bool {
    let address = unmap(address);
    if address.is_loopback() {
        return allow_loopback;
    }
    match address {
        IpAddr::V4(v4) => {
            let b = v4.octets();
            b[0] == 10 || (b[0] == 172 && (16..=31).contains(&b[1])) || (b[0] == 192 && b[1] == 168) || (b[0] == 169 && b[1] == 254)
        }
        IpAddr::V6(v6) => {
            let b = v6.octets();
            (b[0] == 0xfe && (b[1] & 0xc0) == 0x80) || (b[0] & 0xfe) == 0xfc
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pairing_code_test_vector() {
        let fp = "a".repeat(64);
        let client: Vec<u8> = (0..16).collect();
        let server: Vec<u8> = (0x10..0x20).collect();
        let mut input = fp.as_bytes().to_vec();
        input.extend(&client);
        input.extend(&server);
        assert!(hex(&Sha256::digest(&input)).starts_with("36b40ee34492aa28"));
        let code = pairing_code(&fp, &client, &server);
        assert_eq!(code, 769955);
        assert_eq!(format_code(code), "769 955");
        assert_eq!(format_code(42), "000 042");
        assert_ne!(pairing_code(&"b".repeat(64), &client, &server), code);
    }

    #[test]
    fn names_ids_and_tokens() {
        assert_eq!(clean_name("Ev\u{202E}\u{200B} PC\u{0007}\u{2066}"), "Ev PC");
        assert_eq!(clean_name("  "), "?");
        assert_eq!(clean_name(&"x".repeat(80)).len(), 64);
        let client: Vec<u8> = (0..16).collect();
        let server: Vec<u8> = (0x10..0x20).collect();
        let commitment = try_hex(&commit(&client), 32).unwrap();
        assert!(commit_matches(&client, &commitment) && !commit_matches(&server, &commitment));
        let id = new_id();
        assert!(id.len() == 26 && is_server_id(&id), "{id}");
        assert!(is_id(&id) && !is_id("short") && !is_id("has space here"));
        let token = new_token();
        assert!(token.len() == 43 && !token.contains(['=', '+', '/']));
        let stored = token_hash(&token);
        assert!(token_matches(&token, &stored) && !token_matches(&new_token(), &stored));
        assert_eq!(try_hex("0aFF", 2), Some(vec![0x0a, 0xff]));
        assert_eq!(try_hex("0aF", 2), None);
    }

    #[test]
    fn private_addresses() {
        let inside = [
            "10.0.0.1", "10.255.255.255", "172.16.0.1", "172.31.255.254", "192.168.1.20", "169.254.3.4", "fe80::1",
            "fd12:3456::1", "fc00::1", "::ffff:192.168.0.9",
        ];
        let outside = [
            "8.8.8.8", "172.15.0.1", "172.32.0.1", "192.169.0.1", "11.0.0.1", "100.64.0.1", "2001:db8::1", "2a00:1450::1",
            "::ffff:8.8.8.8", "0.0.0.0",
        ];
        assert!(inside.iter().all(|a| is_private(a.parse().unwrap(), false)));
        assert!(outside.iter().all(|a| !is_private(a.parse().unwrap(), false)));
        assert!(!is_private("127.0.0.1".parse().unwrap(), false) && is_private("::1".parse().unwrap(), true));
    }

    #[test]
    fn endpoints() {
        assert_eq!(try_endpoint("tv.home.example"), Some(("tv.home.example".into(), 47471)));
        assert_eq!(try_endpoint("192.168.1.9:47475"), Some(("192.168.1.9".into(), 47475)));
        assert_eq!(try_endpoint("[fd7a:115c:a1e0::1]:47471").map(|e| e.0), Some("fd7a:115c:a1e0::1".into()));
        assert_eq!(try_endpoint("fd7a::1"), Some(("fd7a::1".into(), 47471)));
        assert!(try_endpoint("bad host:1").is_none() && try_endpoint("pc:99999").is_none() && try_endpoint("").is_none());
    }

    #[test]
    fn tls_rules() {
        assert!(tls_acceptable(Some(ProtocolVersion::TLSv1_3), Some(CipherSuite::TLS13_AES_128_GCM_SHA256)));
        assert!(tls_acceptable(Some(ProtocolVersion::TLSv1_2), Some(CipherSuite::TLS_ECDHE_ECDSA_WITH_AES_256_GCM_SHA384)));
        assert!(!tls_acceptable(Some(ProtocolVersion::TLSv1_2), Some(CipherSuite::TLS_ECDHE_RSA_WITH_AES_128_GCM_SHA256)));
        assert!(!tls_acceptable(Some(ProtocolVersion::TLSv1_1), None));
    }
}
