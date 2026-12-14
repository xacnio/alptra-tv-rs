//! The card server, from camd_config.json in the user's Documents folder and nowhere else; without the file
//! the receiver is never given one.

use std::path::PathBuf;
use std::time::SystemTime;

use serde_json::Value;

pub const FILE_NAME: &str = "camd_config.json";

#[derive(Clone, PartialEq, Eq)]
pub struct CamdConfig {
    pub protocol: String,
    pub host: String,
    pub port: u16,
    pub user: String,
    pub password: String,
    pub des_key: String,
}

// The password never reaches the log, and neither does the key.
impl std::fmt::Debug for CamdConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} {}:{}", self.protocol, self.host, self.port)
    }
}

pub fn file_path() -> Option<PathBuf> {
    documents().map(|folder| folder.join(FILE_NAME))
}

/// When the file was last written, or None when there is none.
pub fn stamp() -> Option<SystemTime> {
    let path = file_path()?;
    std::fs::metadata(path).ok().filter(|m| m.is_file()).and_then(|m| m.modified().ok())
}

pub fn read() -> Option<CamdConfig> {
    let path = file_path()?;
    let text = std::fs::read_to_string(&path).ok()?;
    match parse(&text) {
        Ok(config) => Some(config),
        Err(why) => {
            log::info!("{FILE_NAME} not used: {why}");
            None
        }
    }
}

/// A property by name whatever its case, a number given as text too.
fn text(root: &serde_json::Map<String, Value>, name: &str) -> Option<String> {
    root.iter().find(|(key, _)| key.eq_ignore_ascii_case(name)).and_then(|(_, value)| match value {
        Value::String(s) => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    })
}

fn word(value: &str, longest: usize) -> bool {
    !value.is_empty() && value.chars().count() <= longest && !value.chars().any(char::is_whitespace)
}

/// Parses the config: trailing commas and comments allowed, newcamd and port 12121 by default.
pub fn parse(json: &str) -> Result<CamdConfig, String> {
    let cleaned = strip_comments(json);
    let cleaned = strip_trailing_commas(&cleaned);
    let value: Value = serde_json::from_str(&cleaned).map_err(|e| e.to_string())?;
    let Some(root) = value.as_object() else { return Err("not a JSON object".into()) };
    let protocol = text(root, "protocol").unwrap_or_else(|| "newcamd".into()).trim().to_lowercase();
    let host = text(root, "host").unwrap_or_default().trim().to_owned();
    let user = text(root, "user").unwrap_or_default();
    let password = text(root, "password").unwrap_or_default();
    let des_key = text(root, "des_key").unwrap_or_default().replace(' ', "");
    let port = match text(root, "port") {
        None => 12121,
        Some(p) if !p.is_empty() && p.chars().all(|c| c.is_ascii_digit()) => p.parse::<i64>().unwrap_or(0),
        Some(_) => 0,
    };
    if protocol != "newcamd" && protocol != "cs378x" {
        return Err(format!("unknown protocol {protocol}"));
    }
    if !word(&host, 95) {
        return Err("no usable host".into());
    }
    if !(1..=65535).contains(&port) {
        return Err("no usable port".into());
    }
    if !word(&user, 63) || !word(&password, 63) {
        return Err("the user and the password are needed, without spaces".into());
    }
    if protocol == "newcamd" && (des_key.len() != 28 || !des_key.chars().all(|c| c.is_ascii_hexdigit())) {
        return Err("the DES key must be 28 hexadecimal digits".into());
    }
    let des_key = if protocol == "newcamd" { des_key } else { String::new() };
    Ok(CamdConfig { protocol, host, port: port as u16, user, password, des_key })
}

/// Removes // and /* */ comments outside strings.
fn strip_comments(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    let mut in_string = false;
    while let Some(c) = chars.next() {
        if in_string {
            out.push(c);
            if c == '\\' {
                if let Some(next) = chars.next() {
                    out.push(next);
                }
            } else if c == '"' {
                in_string = false;
            }
            continue;
        }
        match (c, chars.peek()) {
            ('"', _) => {
                in_string = true;
                out.push(c);
            }
            ('/', Some('/')) => {
                for c in chars.by_ref() {
                    if c == '\n' {
                        out.push('\n');
                        break;
                    }
                }
            }
            ('/', Some('*')) => {
                chars.next();
                let mut last = ' ';
                for c in chars.by_ref() {
                    if last == '*' && c == '/' {
                        break;
                    }
                    last = c;
                }
            }
            _ => out.push(c),
        }
    }
    out
}

/// Drops a comma that only whitespace separates from a closing brace or bracket.
fn strip_trailing_commas(text: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::with_capacity(text.len());
    let mut in_string = false;
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if in_string {
            out.push(c);
            if c == '\\' && i + 1 < chars.len() {
                out.push(chars[i + 1]);
                i += 1;
            } else if c == '"' {
                in_string = false;
            }
        } else if c == '"' {
            in_string = true;
            out.push(c);
        } else if c == ',' {
            let next = chars[i + 1..].iter().find(|c| !c.is_whitespace());
            if !matches!(next, Some('}') | Some(']')) {
                out.push(c);
            }
        } else {
            out.push(c);
        }
        i += 1;
    }
    out
}

#[cfg(windows)]
fn documents() -> Option<PathBuf> {
    use windows::Win32::System::Com::CoTaskMemFree;
    use windows::Win32::UI::Shell::{FOLDERID_Documents, SHGetKnownFolderPath, KF_FLAG_DEFAULT};
    unsafe {
        let path = SHGetKnownFolderPath(&FOLDERID_Documents, KF_FLAG_DEFAULT, None).ok()?;
        let text = path.to_string().ok();
        CoTaskMemFree(Some(path.0 as *const _));
        text.map(PathBuf::from)
    }
}

#[cfg(not(windows))]
fn documents() -> Option<PathBuf> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_a_newcamd_file_with_comments_and_trailing_commas() {
        let config = parse(
            r#"{
                // the server
                "Protocol": "NewCamd",
                "host": " 10.0.0.2 ",
                "port": "15000",
                "user": "u", "password": "p",
                "des_key": "0102 0304 0506 0708 0910 1112 1314",
            }"#,
        )
        .unwrap();
        assert_eq!(config.protocol, "newcamd");
        assert_eq!(config.host, "10.0.0.2");
        assert_eq!(config.port, 15000);
        assert_eq!(config.des_key, "0102030405060708091011121314");
        assert_eq!(format!("{config:?}"), "newcamd 10.0.0.2:15000");
    }

    #[test]
    fn cs378x_needs_no_key_and_port_defaults() {
        let config = parse(r#"{"protocol":"cs378x","host":"h","user":"u","password":"p","des_key":"zz"}"#).unwrap();
        assert_eq!(config.port, 12121);
        assert!(config.des_key.is_empty());
    }

    #[test]
    fn refuses_what_csharp_refuses() {
        assert!(parse("[]").is_err());
        assert!(parse(r#"{"protocol":"cccam","host":"h","user":"u","password":"p"}"#).is_err());
        assert!(parse(r#"{"protocol":"cs378x","host":"","user":"u","password":"p"}"#).is_err());
        assert!(parse(r#"{"protocol":"cs378x","host":"h","port":70000,"user":"u","password":"p"}"#).is_err());
        assert!(parse(r#"{"protocol":"cs378x","host":"h","user":"a b","password":"p"}"#).is_err());
        assert!(parse(r#"{"host":"h","user":"u","password":"p","des_key":"12"}"#).is_err());
    }
}
