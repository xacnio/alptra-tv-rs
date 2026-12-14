//! Track languages as the ISO 639-2 code the broadcast declares and a display name. The code is what is
//! stored (the native app reads the same key), never a list index.

/// One row of the language list: what is stored, and what is shown.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LanguageChoice {
    pub code: &'static str,
    pub name: &'static str,
}

/// No preference: the broadcast's own order is kept. Also what the key holds before any choice.
pub const NO_PREFERENCE: &str = "";

const fn choice(code: &'static str, name: &'static str) -> LanguageChoice {
    LanguageChoice { code, name }
}

/// Turkish first, then the languages the same carriers carry, roughly in that order.
pub static ALL: &[LanguageChoice] = &[
    choice(NO_PREFERENCE, "No preference"),
    choice("tur", "Turkish"),
    choice("eng", "English"),
    choice("ger", "German"),
    choice("fra", "French"),
    choice("ara", "Arabic"),
    choice("kur", "Kurdish"),
    choice("zza", "Zazaki"),
    choice("rus", "Russian"),
    choice("aze", "Azerbaijani"),
    choice("bul", "Bulgarian"),
    choice("ell", "Greek"),
    choice("spa", "Spanish"),
    choice("ita", "Italian"),
    choice("nld", "Dutch"),
    choice("fas", "Persian"),
];

/// The ways one language is written: ger or deu, fra or fre, and two letter codes.
const FAMILIES: &[&[&str]] = &[
    &["tur", "tr"],
    &["eng", "en"],
    &["ger", "deu", "de"],
    &["fra", "fre", "fr"],
    &["ara", "ar"],
    &["kur", "ku"],
    &["zza", "zz"],
    &["rus", "ru"],
    &["aze", "az"],
    &["bul", "bg"],
    &["ell", "gre", "el"],
    &["spa", "es"],
    &["ita", "it"],
    &["nld", "dut", "nl"],
    &["fas", "per", "fa"],
];

/// Whether a track's declared code means the language that was asked for.
pub fn same(declared: Option<&str>, wanted: &str) -> bool {
    let left = normalise(declared);
    let right = normalise(Some(wanted));
    if left.is_empty() || right.is_empty() {
        return false;
    }
    if left == right {
        return true;
    }
    FAMILIES.iter().any(|family| family.contains(&left.as_str()) && family.contains(&right.as_str()))
}

/// The row of [`ALL`] a stored code belongs to; the first row when it is none of them.
pub fn index_of(code: Option<&str>) -> usize {
    let wanted = normalise(code);
    if wanted.is_empty() {
        return 0;
    }
    (1..ALL.len()).find(|&at| same(Some(ALL[at].code), &wanted)).unwrap_or(0)
}

fn normalise(code: Option<&str>) -> String {
    code.map(|c| c.trim().to_lowercase()).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn families_match() {
        assert!(same(Some(" DEU "), "ger"));
        assert!(same(Some("fr"), "fre"));
        assert!(!same(Some("tur"), "eng"));
        assert!(!same(None, "tur"));
        assert!(!same(Some("tur"), ""));
    }

    #[test]
    fn index_of_codes() {
        assert_eq!(index_of(None), 0);
        assert_eq!(index_of(Some("")), 0);
        assert_eq!(index_of(Some("deu")), 3);
        assert_eq!(index_of(Some("xyz")), 0);
        assert_eq!(index_of(Some("per")), ALL.len() - 1);
    }
}
