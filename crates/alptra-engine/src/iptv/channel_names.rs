//! Folds a channel name to a key two lists can be matched on: "TR: TRT 1 HD" in a playlist is "TRT 1" in a guide,
//! and "Show TV" is "SHOW TV FHD".

use std::sync::LazyLock;

use icu_normalizer::DecomposingNormalizerBorrowed;
use icu_properties::props::{GeneralCategory, GeneralCategoryGroup};
use icu_properties::CodePointMapData;
use regex::Regex;

/// Words a provider adds for the picture, never part of the channel's own name.
const QUALITY: [&str; 14] =
    ["hd", "fhd", "uhd", "sd", "4k", "8k", "hevc", "h265", "h264", "1080p", "720p", "576p", "backup", "raw"];

/// Small capitals ("ʜᴅ", "ꜰʜᴅ"): Unicode gives them no decomposition.
#[rustfmt::skip]
fn small_capital(c: char) -> Option<char> {
    Some(match c {
        'ᴀ' => 'a', 'ʙ' => 'b', 'ᴄ' => 'c', 'ᴅ' => 'd', 'ᴇ' => 'e', 'ꜰ' => 'f', 'ɢ' => 'g',
        'ʜ' => 'h', 'ɪ' => 'i', 'ᴊ' => 'j', 'ᴋ' => 'k', 'ʟ' => 'l', 'ᴍ' => 'm', 'ɴ' => 'n',
        'ᴏ' => 'o', 'ᴘ' => 'p', 'ǫ' => 'q', 'ʀ' => 'r', 'ꜱ' => 's', 'ᴛ' => 't', 'ᴜ' => 'u',
        'ᴠ' => 'v', 'ᴡ' => 'w', 'ʏ' => 'y', 'ᴢ' => 'z',
        // Written for a small capital F by some providers ("ғʜᴅ"), though Cyrillic.
        'ғ' => 'f', 'ƒ' => 'f',
        _ => return None,
    })
}

/// Words spelt more than one way for the same channel, folded to the long one on both sides.
fn spelling(word: &str) -> &str {
    match word {
        "jr" | "jnr" => "junior",
        "int" | "intl" => "international",
        "nat" => "national",
        "geo" => "geographic",
        _ => word,
    }
}

/// Latin letters with no decomposition to a plain one.
#[rustfmt::skip]
fn own_letters(c: char) -> Option<&'static str> {
    Some(match c {
        'ß' => "ss", 'ł' => "l", 'đ' => "d", 'ø' => "o", 'æ' => "ae", 'œ' => "oe", 'þ' => "th", 'ħ' => "h",
        _ => return None,
    })
}

/// "TR: ", "TR • ", "PL | ": the country a provider files a channel under.
static COUNTRY_PREFIX: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^\s*([A-Za-z]{2,3})\s*[:|•]\s*").unwrap());

/// A group named for a country, "TR ✨ Ulusal", or by the country's name: "Germany ⭐ Kino".
static GROUP_COUNTRY: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^\s*([A-Za-z]+)").unwrap());

/// iptv-org channel ids end in a two-letter country code and may then name a feed: "100NEWS.ua@SD".
static IPTV_ORG_ID: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[^.@\s]+\.([A-Za-z]{2})(?:@[^@\s]+)?$").unwrap());

static NOT_WORD: LazyLock<Regex> = LazyLock::new(|| Regex::new("[^a-z0-9]+").unwrap());

static ASIDE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\([^)]*\)|\[[^\]]*\]").unwrap());

/// Countries as groups name them in full, by the codes names are prefixed with.
#[rustfmt::skip]
fn country_name(word: &str) -> Option<&'static str> {
    Some(match word.to_ascii_lowercase().as_str() {
        "afghanistan" => "AF", "albania" => "AL", "arab" | "arabic" => "ARAB", "austria" => "AT",
        "azerbaijan" => "AZ", "belgium" => "BE", "brazil" => "BR", "bulgaria" => "BG", "canada" => "CA",
        "croatia" => "HR", "czech" => "CZ", "denmark" => "DK", "finland" => "FI", "france" => "FR",
        "germany" => "DE", "greece" => "GR", "hungary" => "HU", "india" => "IN", "indonesia" => "ID",
        "iran" => "IR", "italy" => "IT", "kurdish" => "KU", "latin" => "LATAM", "latvia" => "LV",
        "macedonia" => "MK", "netherland" | "netherlands" => "NL", "norway" => "NO", "pakistan" => "PK",
        "poland" => "PL", "portugal" => "PT", "romania" => "RO", "russia" | "russian" => "RU",
        "serbia" => "RS", "slovakia" => "SK", "slovenia" => "SI", "spain" => "ES", "sweden" => "SE",
        "switzerland" => "CH", "ukraine" => "UA", "usa" => "US", "ex" => "EXYU",
        "turkey" | "turkish" | "turkiye" => "TR",
        _ => return None,
    })
}

fn category(c: char) -> GeneralCategory {
    CodePointMapData::<GeneralCategory>::new().get(c)
}

/// A letter in the Unicode sense (Lu, Ll, Lt, Lm, Lo).
pub(crate) fn is_letter(c: char) -> bool {
    GeneralCategoryGroup::Letter.contains(category(c))
}

/// A decimal digit of any script (Nd).
pub(crate) fn is_digit(c: char) -> bool {
    category(c) == GeneralCategory::DecimalNumber
}

pub fn key(name: &str) -> String {
    words(name).0.concat()
}

/// The quality words at the end of a name ("fhd", "hevc"), last first.
pub fn quality_words(name: &str) -> Vec<String> {
    words(name).1
}

/// The words of a text as keys are made of them, with nothing taken off: a group's, say.
pub fn tokens(text: &str) -> Vec<String> {
    NOT_WORD.split(&fold(text)).filter(|word| !word.is_empty()).map(str::to_owned).collect()
}

/// The country in front of a name, or None. Capitals only: "TR: ", not a name that happens to have a colon.
pub fn country(name: &str) -> Option<String> {
    let found = COUNTRY_PREFIX.captures(name)?;
    let code = found.get(1)?.as_str();
    code.chars().all(|c| c.is_ascii_uppercase()).then(|| code.to_owned())
}

/// A name without the country in front of it; the name as it is when it has none.
pub fn without_country(name: &str) -> String {
    if country(name).is_none() {
        return name.to_owned();
    }
    COUNTRY_PREFIX.replace(name, "").trim().to_owned()
}

/// The country suffix of an iptv-org channel id, in upper case.
pub fn country_from_tvg_id(tvg_id: &str) -> Option<String> {
    IPTV_ORG_ID.captures(tvg_id.trim()).map(|found| found[1].to_ascii_uppercase())
}

/// How much a variant is wanted as a satellite channel's internet source; higher is better. Home country
/// first, then full HD, HD, unspecified, SD, and last HEVC, 4K and raw feeds.
pub fn preference(name: &str, group: &str, home_country: &str) -> i32 {
    let (_, quality) = words(name);
    let group_words = tokens(group);
    let says = |words: &[&str]| {
        words.iter().any(|word| quality.iter().any(|q| q == word) || group_words.iter().any(|g| g == word))
    };
    let has = |word: &str| quality.iter().any(|q| q == word);

    let picture = if says(&["4k", "8k", "uhd", "raw"]) {
        5
    } else if says(&["hevc", "h265"]) {
        10
    } else if has("backup") {
        15
    } else if has("sd") || has("576p") {
        20
    } else if has("fhd") || has("1080p") {
        50
    } else if has("hd") || has("720p") {
        40
    } else {
        30
    };

    let home = country_of(name, group).is_some_and(|country| country.eq_ignore_ascii_case(home_country));
    if home {
        100 + picture
    } else {
        picture
    }
}

/// The country a channel is filed under, by its name or else its group; None when neither says.
pub fn country_of(name: &str, group: &str) -> Option<String> {
    if let Some(country) = country(name) {
        return Some(country);
    }
    let word = GROUP_COUNTRY.captures(group)?.get(1)?.as_str();
    if let Some(code) = country_name(word) {
        return Some(code.to_owned());
    }
    ((word.len() == 2 || word.len() == 3) && word.chars().all(|c| c.is_ascii_uppercase())).then(|| word.to_owned())
}

/// The words of a name's key, and the quality words taken off its end (last first).
fn words(name: &str) -> (Vec<String>, Vec<String>) {
    // Providers put a country in front, "TR: TRT 1 HD", and notes in brackets after: "A Haber (1080p)".
    let without = COUNTRY_PREFIX.replace(name, "");
    let text = ASIDE.replace_all(&without, " ");

    // A name in another script would come to its Latin leftovers alone, which match anything.
    let folded = fold(&text);
    let mut quality = Vec::new();
    if folded.chars().any(|c| is_letter(c) && !c.is_ascii_lowercase()) {
        return (Vec::new(), quality);
    }

    let mut words: Vec<String> =
        NOT_WORD.split(&folded).filter(|word| !word.is_empty()).map(|word| spelling(word).to_owned()).collect();
    while words.len() > 1 && QUALITY.contains(&words[words.len() - 1].as_str()) {
        quality.push(words.pop().unwrap());
    }
    (words, quality)
}

fn fold(text: &str) -> String {
    // The Turkish dotless and dotted i have no decomposition; the compatibility form takes accents,
    // superscripts ("ᶠʰᵈ ᴴ²⁶⁵") and full-width letters to plain ones.
    let text = text.replace(['ı', 'İ'], "i");
    let decomposed = DecomposingNormalizerBorrowed::new_nfkd().normalize(&text);
    let mut folded = String::with_capacity(decomposed.len());
    for c in decomposed.chars() {
        if let Some(plain) = small_capital(c) {
            folded.push(plain);
        } else if let Some(letters) = own_letters(lower(c)) {
            folded.push_str(letters);
        } else if category(c) != GeneralCategory::NonspacingMark {
            folded.push(c);
        }
    }
    folded.chars().map(lower).collect()
}

/// A one-to-one lower case, as .NET's invariant culture maps a single character.
pub(crate) fn lower(c: char) -> char {
    let mut mapped = c.to_lowercase();
    match (mapped.next(), mapped.next()) {
        (Some(single), None) => single,
        _ => c,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn country_prefixes() {
        assert_eq!(without_country("TR •  Kanal D"), "Kanal D");
        assert_eq!(without_country("TR:ATV"), "ATV");
        assert_eq!(without_country("TR : ATV HD"), "ATV HD");
        assert_eq!(without_country("A2 HD"), "A2 HD");
        assert_eq!(country("tr: ATV"), None);
        assert_eq!(country_of("ATV", "Germany ⭐ Kino").as_deref(), Some("DE"));
        assert_eq!(country_of("ATV", "TR ✨ Ulusal").as_deref(), Some("TR"));
        assert_eq!(country_of("ATV", "Ulusal"), None);
    }

    #[test]
    fn iptv_org_ids() {
        assert_eq!(country_from_tvg_id("100NEWS.ua@SD").as_deref(), Some("UA"));
        assert_eq!(country_from_tvg_id("not.an.iptv.id"), None);
    }

    #[test]
    fn keys() {
        assert_eq!(key("Загородный int HD"), "");
        assert_eq!(key("PL • TVP Łódź"), "tvplodz");
        assert_eq!(key("TR • Disney JR"), key("DISNEY JUNIOR"));
        assert_eq!(key("NAT GEO WILD HD"), key("National Geographic Wild"));
        assert_eq!(key("TR | Çocuk Kanalı HD"), key("cocuk kanali"));
        assert_eq!(key("360 TV (720p) [Not 24/7]"), key("360 TV"));
        assert_eq!(key("TR • ATV ꜰʜᴅ"), "atv");
        assert_eq!(quality_words("TR • ATV ꜰʜᴅ HEVC"), vec!["hevc", "fhd"]);
        assert_eq!(key("ＴＲＴ １ ᴴᴰ"), "trt1");
        assert_eq!(tokens("TR ✨ Ulusal 4K"), vec!["tr", "ulusal", "4k"]);
    }

    #[test]
    fn preferences() {
        assert_eq!(preference("TR • ATV ꜰʜᴅ", "TR ✨ Ulusal", "TR"), 150);
        assert_eq!(preference("TR • ATV HD", "TR ✨ Raw", "TR"), 105);
        assert_eq!(preference("DE • ATV HD", "Germany", "TR"), 40);
        assert_eq!(preference("ATV", "", "TR"), 30);
    }
}
