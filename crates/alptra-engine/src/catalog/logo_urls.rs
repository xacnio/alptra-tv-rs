//! Logo URLs from a static site whose `index.json` (shipped as `logo-urls.json`) maps name keys to pictures.
//! Rich Presence can only show a picture it fetches, so names resolve by the same rewrites as the pack.

use std::collections::HashMap;
use std::path::Path;

use super::logo_pack;

const SITE: &str = "https://xacnio.github.io/tv-logos-square/";

pub struct LogoUrls {
    paths: HashMap<String, String>,
}

impl LogoUrls {
    /// The address list, or None when there is none, it is malformed or it is empty.
    pub fn open(path: &Path) -> Option<Self> {
        let bytes = std::fs::read(path).ok()?;
        Self::parse(&bytes)
    }

    pub fn parse(bytes: &[u8]) -> Option<Self> {
        let bytes = bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(bytes);
        let document: serde_json::Value = serde_json::from_slice(bytes).ok()?;
        let mut paths = HashMap::new();
        for (name, value) in document.as_object()?.get("logos")?.as_object()? {
            match value {
                serde_json::Value::String(value) if !value.is_empty() => {
                    paths.insert(name.clone(), value.clone());
                }
                serde_json::Value::String(_) | serde_json::Value::Null => {}
                // A non-text value makes the whole list unreadable.
                _ => return None,
            }
        }
        (!paths.is_empty()).then_some(Self { paths })
    }

    /// The address of a service's logo, or None when the set has none.
    pub fn find(&self, service_name: &str) -> Option<String> {
        let key = logo_pack::resolve(service_name, |k| self.paths.contains_key(k))?;
        Some(format!("{SITE}{}.png", escape_data(&self.paths[&key])))
    }
}

/// RFC 3986 escaping of everything but the unreserved characters, upper-case hex.
fn escape_data(value: &str) -> String {
    let mut escaped = String::with_capacity(value.len());
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            escaped.push(byte as char);
        } else {
            escaped.push_str(&format!("%{byte:02X}"));
        }
    }
    escaped
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_addresses() {
        let urls = LogoUrls::parse("\u{FEFF}{\"logos\":{\"trt-1\":\"tr/trt 1\",\"x\":\"\",\"y\":null}}".as_bytes()).unwrap();
        assert_eq!(urls.find("TRT1 HD").as_deref(), Some("https://xacnio.github.io/tv-logos-square/tr%2Ftrt%201.png"));
        assert_eq!(urls.find("X"), None);
    }

    #[test]
    fn rejects_bad_lists() {
        assert!(LogoUrls::parse(b"{\"logos\":{}}").is_none());
        assert!(LogoUrls::parse(b"{\"logos\":{\"a\":1}}").is_none());
        assert!(LogoUrls::parse(b"{\"other\":{}}").is_none());
        assert!(LogoUrls::parse(b"[]").is_none());
        assert!(LogoUrls::open(Path::new("does-not-exist.json")).is_none());
    }
}
