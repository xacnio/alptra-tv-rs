//! The country the app is used in; the clock, preferred internet channels and offered satellite follow it.
//! Until chosen manually it follows the interface language.

use alptra_engine::catalog::satellites::TURKSAT_ORBITAL_TENTHS;
use alptra_engine::iptv::store::IptvStore;

#[derive(Debug, PartialEq, Eq)]
pub(super) struct HomeCountry {
    pub code: &'static str,
    /// The country's name in its own language.
    pub name: &'static str,
    /// The orbital position most dishes there point at.
    pub satellite_tenths: i32,
    /// How playlists prefix a name with the country: "UK: BBC One", never "GB".
    pub iptv_code: &'static str,
    /// The Windows time zone.
    pub zone: &'static str,
}

const fn country(code: &'static str, name: &'static str, satellite_tenths: i32) -> HomeCountry {
    let (iptv_code, zone) = match code.as_bytes() {
        b"TR" => ("TR", "Turkey Standard Time"),
        b"AZ" => ("AZ", "Azerbaijan Standard Time"),
        b"BE" | b"FR" | b"ES" | b"DK" => (code, "Romance Standard Time"),
        b"GB" => ("UK", "GMT Standard Time"),
        b"IE" => ("IE", "GMT Standard Time"),
        b"PL" => ("PL", "Central European Standard Time"),
        b"GR" | b"RO" => (code, "GTB Standard Time"),
        b"BG" => ("BG", "FLE Standard Time"),
        _ => (code, "W. Europe Standard Time"),
    };
    HomeCountry { code, name, satellite_tenths, iptv_code, zone }
}

const COUNTRY_KEY: &str = "country";
const CHOSEN_KEY: &str = "country_chosen";

pub(super) const ALL: [HomeCountry; 19] = [
    country("TR", "Türkiye", TURKSAT_ORBITAL_TENTHS),
    country("AZ", "Azərbaycan", 460),
    country("DE", "Deutschland", 192),
    country("AT", "Österreich", 192),
    country("CH", "Schweiz", 130),
    country("NL", "Nederland", 235),
    country("BE", "België", 235),
    country("FR", "France", 192),
    country("GB", "United Kingdom", 282),
    country("IE", "Ireland", 282),
    country("IT", "Italia", 130),
    country("ES", "España", 192),
    country("PL", "Polska", 130),
    country("GR", "Ελλάδα", 390),
    country("BG", "България", 19),
    country("RO", "România", -8),
    country("DK", "Danmark", -8),
    country("SE", "Sverige", -8),
    country("NO", "Norge", -8),
];

pub(super) fn find(code: &str) -> Option<usize> {
    ALL.iter().position(|c| c.code == code)
}

/// The country suggested by the interface language: Türkiye for Turkish, the UK for English, Germany for German.
pub(super) fn for_language(language: i32) -> usize {
    find(match language {
        1 => "GB",
        2 => "DE",
        _ => "TR",
    })
    .unwrap_or(0)
}

/// The stored country and whether it was chosen manually; read-only.
pub(super) fn stored() -> (Option<usize>, bool) {
    match IptvStore::open(None) {
        Ok(store) => {
            let code = store.get_text(COUNTRY_KEY, "").unwrap_or_default();
            (find(&code), store.get_int(CHOSEN_KEY, 0).unwrap_or(0) != 0)
        }
        Err(e) => {
            log::warn!("country unreadable: {e}");
            (None, false)
        }
    }
}

/// The shown country: the manually chosen one, else the language's.
pub(super) fn shown(stored: Option<usize>, by_hand: bool, language: i32) -> usize {
    match stored {
        Some(at) if by_hand => at,
        _ => for_language(language),
    }
}

/// The country whose satellite is offered first: the stored one, else the language's.
pub(super) fn current(stored: Option<usize>, language: i32) -> usize {
    stored.unwrap_or_else(|| for_language(language))
}

/// Stores the country and sets the clock's time zone and preferred internet country. When derived from the
/// language it only replaces values that are unset or set by the previous language's country; when chosen
/// manually it sets both. Returns false when nothing changed.
pub(super) fn keep(at: usize, by_hand: bool) -> bool {
    use alptra_engine::catalog::writer::CatalogWriter;
    use alptra_engine::iptv::store::IptvKeys;

    let (before, chosen) = stored();
    if before == Some(at) && (chosen || !by_hand) {
        return false;
    }
    let country = &ALL[at];
    let followed = if chosen { None } else { before.map(|b| &ALL[b]) };
    let kept = (|| -> anyhow::Result<()> {
        let store = IptvStore::open(None)?;
        store.set_text(COUNTRY_KEY, country.code)?;
        store.set_int(CHOSEN_KEY, i32::from(by_hand || chosen))?;
        let preferred = store.get_text(IptvKeys::PREFERRED_COUNTRY, "")?;
        if by_hand || preferred.is_empty() || followed.is_some_and(|f| f.iptv_code == preferred) {
            store.set_text(IptvKeys::PREFERRED_COUNTRY, country.iptv_code)?;
        }
        let mut settings = CatalogWriter::open(None)?;
        let zone = settings.get_text("timezone_offset_minutes", "");
        let replace = by_hand
            || zone.is_empty()
            || followed.and_then(|f| offset_minutes(f.zone)).is_some_and(|previous| zone == previous.to_string());
        if let Some(minutes) = offset_minutes(country.zone).filter(|_| replace) {
            settings.set_int("timezone_offset_minutes", minutes)?;
        }
        Ok(())
    })();
    match kept {
        Ok(()) => {
            log::info!("country: {} ({}), time zone {}", country.code, if by_hand { "chosen" } else { "from the language" }, country.zone);
            true
        }
        Err(e) => {
            log::warn!("country not kept: {e:#}");
            false
        }
    }
}

/// A Windows time zone's current UTC offset in minutes, including DST.
#[cfg(not(windows))]
fn offset_minutes(zone: &str) -> Option<i32> {
    use chrono::Offset;
    // The countries' Windows zones mapped to tz database names.
    let iana: chrono_tz::Tz = match zone {
        "Turkey Standard Time" => chrono_tz::Europe::Istanbul,
        "Azerbaijan Standard Time" => chrono_tz::Asia::Baku,
        "Romance Standard Time" => chrono_tz::Europe::Paris,
        "GMT Standard Time" => chrono_tz::Europe::London,
        "Central European Standard Time" => chrono_tz::Europe::Warsaw,
        "FLE Standard Time" => chrono_tz::Europe::Kyiv,
        "GTB Standard Time" => chrono_tz::Europe::Bucharest,
        "W. Europe Standard Time" => chrono_tz::Europe::Berlin,
        _ => return None,
    };
    Some(chrono::Utc::now().with_timezone(&iana).offset().fix().local_minus_utc() / 60)
}

/// A Windows time zone's current UTC offset in minutes, including DST.
#[cfg(windows)]
fn offset_minutes(zone: &str) -> Option<i32> {
    use windows::Win32::Foundation::SYSTEMTIME;
    use windows::Win32::System::Time::{
        GetTimeZoneInformationForYear, SystemTimeToTzSpecificLocalTime, DYNAMIC_TIME_ZONE_INFORMATION, TIME_ZONE_INFORMATION,
    };
    use windows::Win32::System::SystemInformation::GetSystemTime;

    let mut dynamic = DYNAMIC_TIME_ZONE_INFORMATION::default();
    let name: Vec<u16> = zone.encode_utf16().collect();
    if name.len() >= dynamic.TimeZoneKeyName.len() {
        return None;
    }
    dynamic.TimeZoneKeyName[..name.len()].copy_from_slice(&name);
    let utc: SYSTEMTIME = unsafe { GetSystemTime() };
    let mut info = TIME_ZONE_INFORMATION::default();
    let mut local = SYSTEMTIME::default();
    unsafe {
        GetTimeZoneInformationForYear(utc.wYear, Some(&dynamic), &mut info).ok()?;
        SystemTimeToTzSpecificLocalTime(Some(&info), &utc, &mut local).ok()?;
    }
    let minutes = |t: &SYSTEMTIME| -> i64 {
        let days = chrono::NaiveDate::from_ymd_opt(i32::from(t.wYear), u32::from(t.wMonth), u32::from(t.wDay))
            .map_or(0, |d| d.num_days_from_ce() as i64);
        days * 1440 + i64::from(t.wHour) * 60 + i64::from(t.wMinute)
    };
    use chrono::Datelike;
    Some((minutes(&local) - minutes(&utc)) as i32)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_language_suggests_a_country() {
        assert_eq!(ALL[for_language(0)].code, "TR");
        assert_eq!(ALL[for_language(1)].code, "GB");
        assert_eq!(ALL[for_language(2)].code, "DE");
        assert_eq!(ALL[shown(find("FR"), false, 2)].code, "DE");
        assert_eq!(ALL[shown(find("FR"), true, 2)].code, "FR");
        assert_eq!(ALL[current(find("FR"), 0)].satellite_tenths, 192);
    }

    #[test]
    fn zones_are_known_to_windows() {
        assert_eq!(ALL[find("GB").unwrap()].iptv_code, "UK");
        assert_eq!(offset_minutes("Turkey Standard Time"), Some(180));
        for country in &ALL {
            assert!(offset_minutes(country.zone).is_some(), "{}", country.zone);
        }
    }
}
