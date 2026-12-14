//! Shared settings as `setting/<key>` records: the value as a string, no record while unset.
//! Two are translated: the YouTube resolution (stored as a height, synced as its index in the height list) and the
//! home country (stored as "country").

use std::collections::{BTreeMap, HashMap};
use std::path::Path;

use anyhow::Result;
use rusqlite::types::ValueRef;
use rusqlite::{named_params, Connection};
use serde_json::Value;

use super::sync_format::{self, JsonObject, SyncRecord};
use crate::catalog::db;
use crate::iptv::store::IptvStore;
use crate::iptv::youtube;
use crate::text;

/// One setting both applications share: the key in the record, where this computer keeps it (the catalogue's
/// setting table, which the settings pages write, or the internet channels' database) and under which key.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SharedSetting {
    pub key: &'static str,
    pub in_catalogue: bool,
    pub local_key: &'static str,
}

/// The YouTube heights in the order of the record's choices, as both settings pages list them.
const YOUTUBE_HEIGHTS: [i32; 6] = [2160, 1440, 1080, 720, 480, 360];

const YOUTUBE_RESOLUTION: &str = "youtube_resolution";
const HOME_COUNTRY: &str = "home_country";

/// The home country chosen by hand, kept beside it: one another device chose is not replaced by the language's.
const COUNTRY_CHOSEN_KEY: &str = "country_chosen";

const fn catalogue(key: &'static str) -> SharedSetting {
    SharedSetting { key, in_catalogue: true, local_key: key }
}

pub const ALL: [SharedSetting; 26] = [
    catalogue("language"),
    catalogue("timezone_offset_minutes"),
    catalogue("default_audio_language_code"),
    catalogue("audio_language_2"),
    catalogue("default_subtitle_language_code"),
    catalogue("subtitle_language_2"),
    catalogue("subtitle_scale"),
    catalogue("subtitle_margin"),
    catalogue("subtitle_color"),
    catalogue("subtitle_outline"),
    catalogue("subtitle_background"),
    catalogue("subtitle_bold"),
    catalogue("video_aspect"),
    catalogue("channel_transition"),
    catalogue("channel_transition_speed"),
    catalogue("blank_on_switch"),
    catalogue("open_last_channel"),
    catalogue("recording_name_format"),
    catalogue("recording_subfolders"),
    catalogue("recording_pre_minutes"),
    catalogue("recording_post_minutes"),
    catalogue("fallback_no_receiver"),
    catalogue("fallback_on_failure"),
    SharedSetting {
        key: youtube::QUALITY_MODE_SETTING_KEY,
        in_catalogue: false,
        local_key: youtube::QUALITY_MODE_SETTING_KEY,
    },
    SharedSetting { key: YOUTUBE_RESOLUTION, in_catalogue: false, local_key: youtube::QUALITY_SETTING_KEY },
    SharedSetting { key: HOME_COUNTRY, in_catalogue: false, local_key: "country" },
];

pub fn key(setting: &str) -> String {
    format!("setting/{}", sync_format::segment(setting))
}

pub fn find(key: &str) -> Option<&'static SharedSetting> {
    ALL.iter().find(|setting| setting.key == key)
}

/// Whether a setting written here, by this computer's key, is one sync carries.
pub fn is_shared(local_key: &str, in_catalogue: bool) -> bool {
    ALL.iter().any(|setting| setting.local_key == local_key && setting.in_catalogue == in_catalogue)
}

/// Every shared setting that is set; the catalogue's only when `catalog_path` is given.
pub fn snapshot(store: &IptvStore, catalog_path: Option<&Path>) -> Result<BTreeMap<String, JsonObject>> {
    let mut now = BTreeMap::new();
    let catalogue = match catalog_path {
        Some(path) => read_catalogue(path)?,
        None => HashMap::new(),
    };
    for setting in &ALL {
        if setting.in_catalogue && catalog_path.is_none() {
            continue;
        }
        let mut value = if setting.in_catalogue {
            catalogue.get(setting.local_key).cloned().unwrap_or_default()
        } else {
            store.get_text(setting.local_key, "")?
        };
        if setting.key == YOUTUBE_RESOLUTION {
            value = match value.trim().parse::<i32>() {
                Ok(height) if height > 0 => closest(height).to_string(),
                _ => String::new(),
            };
        }
        if !value.is_empty() {
            let mut record = JsonObject::new();
            record.insert("value".into(), Value::String(value));
            now.insert(key(setting.key), record);
        }
    }
    Ok(now)
}

/// Writes what another device won; a deletion clears the setting, so it takes its default here. Returns the keys
/// written, by this computer's own names, for the window to apply.
pub fn apply<'a>(
    store: &IptvStore,
    catalog_path: Option<&Path>,
    records: impl IntoIterator<Item = &'a SyncRecord>,
) -> Result<Vec<String>> {
    let mut written = Vec::new();
    let mut catalogue: Option<Connection> = None;
    for record in records {
        let parts: Vec<&str> = record.key.split('/').collect();
        if parts.len() != 2 {
            continue;
        }
        let Some(setting) = find(&sync_format::unsegment(parts[1])) else {
            continue;
        };

        let mut value = match record.value.as_ref().and_then(|value| value.get("value")) {
            Some(Value::String(text)) => Some(text.clone()),
            Some(item @ (Value::Number(_) | Value::Bool(_))) => Some(sync_format::to_json_string(item)),
            _ => None,
        };
        if value.as_deref() == Some("") {
            value = None;
        }

        if setting.key == YOUTUBE_RESOLUTION {
            if let Some(text) = &value {
                value = match text.trim().parse::<i32>() {
                    Ok(at) if (0..YOUTUBE_HEIGHTS.len() as i32).contains(&at) => {
                        Some(YOUTUBE_HEIGHTS[at as usize].to_string())
                    }
                    _ => None,
                };
            }
        }

        if setting.in_catalogue {
            let Some(path) = catalog_path else {
                continue;
            };
            if catalogue.is_none() {
                catalogue = Some(open_catalogue(path, true)?);
            }
            write_catalogue(catalogue.as_ref().expect("opened above"), setting.local_key, value.as_deref())?;
        } else {
            match &value {
                None => {
                    store.delete_setting(setting.local_key)?;
                    if setting.key == HOME_COUNTRY {
                        store.delete_setting(COUNTRY_CHOSEN_KEY)?;
                    }
                }
                Some(value) => {
                    store.set_text(setting.local_key, value)?;
                    if setting.key == HOME_COUNTRY {
                        store.set_int(COUNTRY_CHOSEN_KEY, 1)?;
                    }
                }
            }
        }
        written.push(setting.local_key.to_owned());
    }
    Ok(written)
}

fn closest(height: i32) -> usize {
    let mut best = 0;
    for (i, candidate) in YOUTUBE_HEIGHTS.iter().enumerate().skip(1) {
        if (candidate - height).abs() < (YOUTUBE_HEIGHTS[best] - height).abs() {
            best = i;
        }
    }
    best
}

/// The catalogue's settings, decoded as the program reads them: the native application's are not always UTF-8.
fn read_catalogue(path: &Path) -> Result<HashMap<String, String>> {
    let connection = open_catalogue(path, false)?;
    let mut statement = connection.prepare("SELECT key, CAST(value AS BLOB) FROM setting")?;
    let mut rows = statement.query([])?;
    let mut values = HashMap::new();
    while let Some(row) = rows.next()? {
        let key = match row.get_ref(0)? {
            ValueRef::Text(bytes) | ValueRef::Blob(bytes) => String::from_utf8_lossy(bytes).into_owned(),
            ValueRef::Integer(number) => number.to_string(),
            ValueRef::Real(number) => number.to_string(),
            ValueRef::Null => continue,
        };
        let value = match row.get_ref(1)? {
            ValueRef::Blob(bytes) | ValueRef::Text(bytes) => text::decode_dtv(bytes),
            _ => continue,
        };
        values.insert(key, value);
    }
    Ok(values)
}

/// Written past the catalogue's writer on purpose: what another device changed is not this computer's own change,
/// so it must not ask for a sync of its own.
fn write_catalogue(connection: &Connection, key: &str, value: Option<&str>) -> Result<()> {
    match value {
        None => connection.execute("DELETE FROM setting WHERE key = $key", named_params! {"$key": key})?,
        Some(value) => connection.execute(
            "INSERT INTO setting (key, value) VALUES ($key, $value) ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            named_params! {"$key": key, "$value": value},
        )?,
    };
    Ok(())
}

pub(crate) fn open_catalogue(path: &Path, writable: bool) -> Result<Connection> {
    db::open(Some(path), writable)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn heights_map_to_their_place() {
        assert_eq!(closest(720), 3);
        assert_eq!(closest(2160), 0);
        assert_eq!(closest(1000), 2);
        assert_eq!(closest(100), 5);
        assert!(is_shared("subtitle_scale", true));
        assert!(!is_shared("subtitle_scale", false));
        assert!(is_shared(youtube::QUALITY_SETTING_KEY, false));
        assert!(is_shared("country", false));
        assert!(!is_shared("volume", true));
        assert_eq!(key("home_country"), "setting/home_country");
    }
}
