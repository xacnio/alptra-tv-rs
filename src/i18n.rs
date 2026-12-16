//! Interface texts, keyed by their English; a text missing from a table stays English.
//! Languages are the catalog setting's values: 0 Turkish (default), 1 English, 2 German.

use std::collections::HashMap;
use std::fmt::Display;
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::OnceLock;

pub const TURKISH: i32 = 0;
pub const ENGLISH: i32 = 1;
pub const GERMAN: i32 = 2;

static LANGUAGE: AtomicU8 = AtomicU8::new(TURKISH as u8);

type Table = HashMap<String, String>;

fn parse(json: &str) -> Table {
    serde_json::from_str(json).unwrap_or_default()
}

fn turkish() -> &'static Table {
    static TABLE: OnceLock<Table> = OnceLock::new();
    TABLE.get_or_init(|| parse(include_str!("i18n/tr.json")))
}

fn german() -> &'static Table {
    static TABLE: OnceLock<Table> = OnceLock::new();
    TABLE.get_or_init(|| parse(include_str!("i18n/de.json")))
}

/// Starts of card server messages; the rest of such a message is a value kept as it is.
fn cam_messages() -> &'static [String] {
    static LIST: OnceLock<Vec<String>> = OnceLock::new();
    LIST.get_or_init(|| serde_json::from_str(include_str!("i18n/cam.json")).unwrap_or_default())
}

/// A stored or asked-for value; anything out of range is Turkish.
pub fn normalize(language: i32) -> i32 {
    if (TURKISH..=GERMAN).contains(&language) {
        language
    } else {
        TURKISH
    }
}

pub fn set_language(language: i32) {
    LANGUAGE.store(normalize(language) as u8, Ordering::Relaxed);
}

pub fn language() -> i32 {
    LANGUAGE.load(Ordering::Relaxed) as i32
}

fn table() -> Option<&'static Table> {
    match language() {
        TURKISH => Some(turkish()),
        GERMAN => Some(german()),
        _ => None,
    }
}

/// The culture formats follow: "tr-TR", "en-GB" or "de-DE".
pub fn culture() -> &'static str {
    match language() {
        ENGLISH => "en-GB",
        GERMAN => "de-DE",
        _ => "tr-TR",
    }
}

/// Translates a fixed text.
pub fn t(english: &'static str) -> &'static str {
    table().and_then(|table| table.get(english)).map_or(english, String::as_str)
}

/// Translates a text known only at run time.
pub fn t_owned(english: &str) -> String {
    table().and_then(|table| table.get(english)).cloned().unwrap_or_else(|| english.to_owned())
}

/// Translates `template` and fills its `{0}`, `{1:x4}` slots.
pub fn f(template: &str, args: &[&dyn Display]) -> String {
    format_slots(&t_owned(template), args)
}

/// A card server message: the known start is translated and the value after it kept.
pub fn cam(text: &str) -> String {
    for start in cam_messages() {
        if let Some(rest) = text.strip_prefix(start.as_str()) {
            return t_owned(start) + rest;
        }
    }
    text.to_owned()
}

/// Uppercase with the Turkish dotted capital I when Turkish is on.
pub fn upper(text: &str) -> String {
    if language() == TURKISH {
        text.replace('i', "İ").to_uppercase()
    } else {
        text.to_uppercase()
    }
}

/// Fills .NET-style slots: `{n}`, `{n:spec}` and `{n,width}`, with `{{` and `}}` as braces.
/// Hex specs (`x`, `X`, with a width) format integers; other specs show the value as it is.
pub fn format_slots(template: &str, args: &[&dyn Display]) -> String {
    let mut out = String::with_capacity(template.len());
    let mut chars = template.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '{' if chars.peek() == Some(&'{') => {
                chars.next();
                out.push('{');
            }
            '}' if chars.peek() == Some(&'}') => {
                chars.next();
                out.push('}');
            }
            '{' => {
                let mut slot = String::new();
                for c in chars.by_ref() {
                    if c == '}' {
                        break;
                    }
                    slot.push(c);
                }
                let (index, spec) = match slot.find([':', ',']) {
                    Some(at) => (&slot[..at], Some(&slot[at + 1..])),
                    None => (slot.as_str(), None),
                };
                match index.trim().parse::<usize>().ok().and_then(|i| args.get(i)) {
                    Some(arg) => out.push_str(&fill(*arg, spec)),
                    None => {
                        out.push('{');
                        out.push_str(&slot);
                        out.push('}');
                    }
                }
            }
            c => out.push(c),
        }
    }
    out
}

fn fill(arg: &dyn Display, spec: Option<&str>) -> String {
    let text = arg.to_string();
    let Some(spec) = spec else { return text };
    let mut spec_chars = spec.chars();
    let kind = spec_chars.next();
    if matches!(kind, Some('x' | 'X')) {
        if let Ok(value) = text.parse::<i64>() {
            let width: usize = spec_chars.as_str().parse().unwrap_or(0);
            let hex = format!("{value:0width$x}");
            return if kind == Some('X') { hex.to_uppercase() } else { hex };
        }
    }
    text
}

/// The language is global; tests that change it take turns.
#[cfg(test)]
pub static TURN: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[cfg(test)]
mod tests {
    use super::*;


    fn slots(text: &str) -> Vec<String> {
        let mut found = Vec::new();
        let mut rest = text;
        while let Some(open) = rest.find('{') {
            let tail = &rest[open + 1..];
            let Some(close) = tail.find('}') else { break };
            let inner = &tail[..close];
            let index = inner.split([':', ',']).next().unwrap_or("");
            if !index.is_empty() && index.chars().all(|c| c.is_ascii_digit()) {
                found.push(index.to_owned());
            }
            rest = &tail[close + 1..];
        }
        found.sort();
        found
    }

    #[test]
    fn tables_match_the_source() {
        // Strings.cs: 2144 entries (12 repeated keys); UpdateStrings.cs: 27 (7 shared); plus 103 added since.
        assert_eq!(turkish().len(), 2279);
        assert_eq!(german().len(), 2279);
        assert!(turkish().keys().all(|key| german().contains_key(key)));
        assert_eq!(cam_messages().len(), 15);
    }

    #[test]
    fn every_entry_keeps_its_slots() {
        for (key, tr) in turkish() {
            assert!(!key.is_empty() && !tr.is_empty(), "{key:?}");
            assert_eq!(slots(key), slots(tr), "tr {key:?}");
            assert_eq!(slots(key), slots(&german()[key]), "de {key:?}");
        }
    }

    #[test]
    fn lookups_follow_the_language() {
        let _turn = TURN.lock().unwrap_or_else(|e| e.into_inner());
        set_language(TURKISH);
        assert_eq!(t("Close"), "Kapat");
        assert_eq!(t("No such text"), "No such text");
        set_language(GERMAN);
        assert_eq!(t("Close"), "Schließen");
        assert_eq!(culture(), "de-DE");
        set_language(ENGLISH);
        assert_eq!(t("Close"), "Close");
        set_language(7);
        assert_eq!(language(), TURKISH);
        // Repeated keys: the last entry of Strings.cs wins; Strings.cs wins over UpdateStrings.cs.
        assert_eq!(t_owned("Updates"), turkish()["Updates"]);
    }

    #[test]
    fn formatting() {
        let _turn = TURN.lock().unwrap_or_else(|e| e.into_inner());
        set_language(TURKISH);
        assert_eq!(f("Scrambled, {0}", &[&"Irdeto"]), "Şifreli, Irdeto");
        assert_eq!(f("Scrambled, CA 0x{0:x4}", &[&0x0b00]), "Şifreli, CA 0x0b00");
        assert_eq!(format_slots("{{{0}}} {1} {2}", &[&1, &"b"]), "{1} b {2}");
        set_language(ENGLISH);
        assert_eq!(f("Scrambled, CA 0x{0:X4}", &[&255]), "Scrambled, CA 0x00FF");
    }

    #[test]
    fn card_messages_keep_their_value() {
        let _turn = TURN.lock().unwrap_or_else(|e| e.into_inner());
        set_language(ENGLISH);
        let start = cam_messages()[0].clone();
        assert_eq!(cam(&format!("{start} 42")), format!("{start} 42"));
        set_language(TURKISH);
        assert_eq!(cam(&format!("{start} 42")), format!("{} 42", t_owned(&start)));
        assert_eq!(cam("unknown"), "unknown");
    }

    #[test]
    fn turkish_capital_i() {
        let _turn = TURN.lock().unwrap_or_else(|e| e.into_inner());
        set_language(TURKISH);
        assert_eq!(upper("liste"), "LİSTE");
        set_language(ENGLISH);
        assert_eq!(upper("liste"), "LISTE");
    }
}
