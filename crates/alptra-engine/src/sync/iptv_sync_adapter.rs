//! The internet channels' database as sync records: its current state by key, and records
//! another device won written back. Accounts are known by fingerprint, never row id; local M3U files are not synced.
//! Manual channels go by their stable address (3.8); settings and the satellite list have their own adapters.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::Path;

use anyhow::Result;
use chrono::DateTime;
use serde_json::{Number, Value};

use super::sync_format::{self, canonical_object, JsonObject, Records, SyncRecord};
use super::{dish_sync_adapter, settings_sync_adapter};
use crate::iptv::models::{IptvSource, IptvSourceKind};
use crate::iptv::store::{
    self, IptvStore, ManualChannelEntry, Profile, VodProgressEntry, YoutubeChannelState, DEFAULT_MANUAL_GROUP,
    DEFAULT_PROFILE, YOUTUBE_GUIDE_PREFIX,
};
use crate::iptv::youtube_options::YoutubeChannelMode;
use crate::iptv::{kick, manual_lines, movie_channel_client, twitch, youtube};

/// What applying a sync changed here, for the window to read again: the playlists and YouTube playlist channels to
/// read, the settings written (by this computer's own key) and whether the satellite list was replaced.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SyncApplied {
    pub sources_to_read: Vec<i64>,
    pub lists_changed: bool,
    pub vod_changed: bool,
    pub profiles_changed: bool,
    pub playlists_to_read: Vec<String>,
    pub settings_changed: Vec<String>,
    pub dish_changed: bool,
    /// VOD categories hidden or shown again; the catalogue is filtered as it is read, so they show the next time
    /// it opens.
    pub vod_categories_changed: bool,
}

impl SyncApplied {
    pub fn any(&self) -> bool {
        !self.sources_to_read.is_empty()
            || self.lists_changed
            || self.vod_changed
            || self.profiles_changed
            || !self.playlists_to_read.is_empty()
            || !self.settings_changed.is_empty()
            || self.dish_changed
            || self.vod_categories_changed
    }
}

pub fn profile_key(id: &str) -> String {
    format!("profile/{}", sync_format::segment(id))
}

pub fn source_key(account: &str) -> String {
    format!("source/{account}")
}

pub fn favourite_key(account: &str, channel: &str) -> String {
    format!("fav/{account}/{}", sync_format::segment(channel))
}

pub fn group_key(account: &str, title: &str) -> String {
    format!("group/{account}/{}", sync_format::segment(title))
}

pub fn channel_key(account: &str, channel: &str) -> String {
    format!("chan/{account}/{}", sync_format::segment(channel))
}

pub fn vod_key(profile: &str, account: &str, kind: &str, id: &str) -> String {
    format!("vod/{}/{account}/{kind}/{}", sync_format::segment(profile), sync_format::segment(id))
}

pub fn manual_key(stream_url: &str) -> String {
    format!("manual/{}", sync_format::segment(stream_url))
}

pub fn youtube_channel_key(playlist_id: &str) -> String {
    format!("ytchan/{}", sync_format::segment(playlist_id))
}

pub fn vod_category_key(account: &str, kind: &str, category: &str) -> String {
    format!("vodcat/{account}/{kind}/{}", sync_format::segment(category))
}

/// A source's fingerprint, or none for what is not synced.
pub fn account_of(source: &IptvSource) -> Option<String> {
    match source.kind {
        IptvSourceKind::Xtream => Some(sync_format::account(true, &source.url, &source.username)),
        IptvSourceKind::M3u if is_web_address(&source.url) => Some(sync_format::account(false, &source.url, "")),
        _ => None,
    }
}

fn is_web_address(url: &str) -> bool {
    url::Url::parse(url.trim()).is_ok_and(|uri| matches!(uri.scheme(), "http" | "https"))
}

/// The synced sources, first of each fingerprint, in list order.
fn synced_sources(store: &IptvStore) -> Result<Vec<(IptvSource, String)>> {
    let positions = store.source_positions()?;
    let mut sources = store.sources()?;
    sources.sort_by_key(|source| (positions.get(&source.id).copied().unwrap_or(0), source.id));
    let mut seen = HashSet::new();
    let mut synced = Vec::new();
    for source in sources {
        if let Some(account) = account_of(&source) {
            if seen.insert(account.clone()) {
                synced.push((source, account));
            }
        }
    }
    Ok(synced)
}

fn object(pairs: impl IntoIterator<Item = (&'static str, Value)>) -> JsonObject {
    pairs.into_iter().map(|(name, value)| (name.to_owned(), value)).collect()
}

fn place(position: Option<i32>) -> Value {
    position.map_or(Value::Null, Value::from)
}

fn real(value: f64) -> Value {
    Number::from_f64(value).map_or(Value::Null, Value::Number)
}

/// `now`: every key's value from the internet channels' database and the catalogue (settings, satellite
/// list). Records of `last` this computer cannot hold are carried over so they are not taken as deletions: unknown
/// kinds, accounts never here, a series' older episodes (one row per series, 3.6), catalogue data with no catalogue.
pub fn snapshot(
    store: &IptvStore,
    catalog_path: Option<&Path>,
    last: &Records,
) -> Result<BTreeMap<String, JsonObject>> {
    let mut now: BTreeMap<String, JsonObject> = BTreeMap::new();

    for profile in store.profiles()? {
        now.insert(
            profile_key(&profile.id),
            object([("name", Value::String(profile.name)), ("color", Value::from(profile.color))]),
        );
    }

    let mut accounts: HashMap<i64, String> = HashMap::new();
    for (position, (source, account)) in synced_sources(store)?.into_iter().enumerate() {
        let value = object([
            ("kind", Value::from(if source.kind == IptvSourceKind::Xtream { "xtream" } else { "m3u" })),
            ("name", Value::String(source.name.clone())),
            ("url", Value::String(source.url.clone())),
            ("username", Value::String(source.username.clone())),
            ("password", Value::String(source.password.clone())),
            ("epgUrl", Value::String(source.epg_url.clone())),
            ("position", Value::from(position as i64)),
            ("singleConnection", Value::Bool(source.single_connection)),
        ]);
        now.insert(source_key(&account), value);
        accounts.insert(source.id, account);
    }

    for (source_id, name) in store.favourite_channels()? {
        if let Some(account) = accounts.get(&source_id) {
            now.insert(favourite_key(account, &name), JsonObject::new());
        }
    }

    // A null place is the playlist's own order.
    for (source_id, title, hidden, position) in store.group_marks()? {
        if let Some(account) = accounts.get(&source_id) {
            now.insert(
                group_key(account, &title),
                object([("hidden", Value::Bool(hidden)), ("position", place(position))]),
            );
        }
    }

    for (source_id, name, hidden, alias, position) in store.channel_marks()? {
        if let Some(account) = accounts.get(&source_id) {
            let value = object([
                ("hidden", Value::Bool(hidden)),
                ("alias", Value::String(alias)),
                ("position", place(position)),
            ]);
            now.insert(channel_key(account, &name), value);
        }
    }

    for channel in store.manual_channel_entries()? {
        // A movie channel plays this computer's own choice of films from its accounts: nothing another device
        // could play.
        if movie_channel_client::stream_channel(&channel.stream_url).is_some() {
            continue;
        }
        let group = if channel.group == DEFAULT_MANUAL_GROUP { String::new() } else { channel.group.clone() };
        now.entry(manual_key(&channel.stream_url)).or_insert_with(|| {
            object([
                ("name", Value::String(channel.name.clone())),
                ("group", Value::String(group)),
                ("logo", Value::String(channel.logo_url.clone())),
            ])
        });
    }

    for (source_id, kind, category) in store.hidden_vod_categories()? {
        if let Some(account) = accounts.get(&source_id) {
            if kind == "movie" || kind == "series" {
                now.insert(vod_category_key(account, &kind, &category), object([("hidden", Value::Bool(true))]));
            }
        }
    }

    for playlist_id in store.youtube_playlist_ids()? {
        if let Some(state) = store.youtube_channel(&playlist_id)? {
            now.insert(youtube_channel_key(&playlist_id), youtube_channel_value(&state));
        }
    }

    let catalogue = catalog_path.filter(|path| path.exists());
    for (key, value) in settings_sync_adapter::snapshot(store, catalogue)? {
        now.insert(key, value);
    }
    if let Some(path) = catalogue {
        if let Some(dish) = dish_sync_adapter::snapshot(path)? {
            now.insert(dish_sync_adapter::KEY.into(), dish);
        }
    }

    let mut series_rows: HashSet<(String, String, String)> = HashSet::new();
    for entry in store.vod_progress_list(None)? {
        let Some(account) = accounts.get(&entry.source_id) else {
            continue;
        };
        if entry.kind == "movie" {
            now.insert(vod_key(&entry.profile, account, "movie", &entry.item_id), vod_value(&entry));
        } else if entry.kind == "series" && !entry.episode_id.is_empty() {
            now.insert(vod_key(&entry.profile, account, "episode", &entry.episode_id), vod_value(&entry));
            series_rows.insert((entry.profile.clone(), account.clone(), entry.item_id.clone()));
        }
    }

    let local_accounts: HashSet<&str> = accounts.values().map(String::as_str).collect();
    let catalogue_there = catalogue.is_some();
    for (key, record) in last {
        if record.deleted() || now.contains_key(key) {
            continue;
        }
        if carried(key, record, &local_accounts, &series_rows, last, catalogue_there) {
            now.insert(key.clone(), record.value.clone().unwrap_or_default());
        }
    }

    Ok(now)
}

fn carried(
    key: &str,
    record: &SyncRecord,
    local_accounts: &HashSet<&str>,
    series_rows: &HashSet<(String, String, String)>,
    last: &Records,
    catalogue: bool,
) -> bool {
    let parts: Vec<&str> = key.split('/').collect();

    // An account this device does not have, and did not have at the last sync either: nothing here was removed,
    // so nothing is deleted.
    let foreign = |account: &str| {
        !local_accounts.contains(account) && !last.get(&source_key(account)).is_some_and(|source| !source.deleted())
    };

    match parts[0] {
        "profile" | "source" => false,
        "fav" | "group" | "chan" => parts.len() != 3 || foreign(parts[1]),
        "vodcat" => parts.len() != 4 || foreign(parts[1]),
        "manual" => parts.len() < 2,
        // A playlist channel this computer does not have (any more): never this device's to delete.
        "ytchan" => true,
        // One this version does not share, or one kept in a catalogue there is not.
        "setting" => {
            parts.len() != 2
                || match settings_sync_adapter::find(parts[1]) {
                    None => true,
                    Some(setting) => setting.in_catalogue && !catalogue,
                }
        }
        dish_sync_adapter::KEY => !catalogue,
        "vod" => {
            if parts.len() != 5 || !matches!(parts[3], "movie" | "episode") {
                return true;
            }
            if foreign(parts[2]) {
                return true;
            }
            parts[3] == "episode"
                && record.value.as_ref().and_then(|value| text(value, "seriesId")).is_some_and(|series_id| {
                    series_rows.contains(&(sync_format::unsegment(parts[1]), parts[2].to_owned(), series_id))
                })
        }
        // A kind of record a later version writes: never this device's to delete.
        _ => true,
    }
}

/// A playlist channel's place: how it plays, where its round-the-clock schedule starts (Unix
/// seconds), the videos left out and the phone's order, and for one on from where it was left, that place in whole
/// seconds. SponsorBlock stays each device's own.
fn youtube_channel_value(state: &YoutubeChannelState) -> JsonObject {
    let mut hidden: Vec<&String> = state.hidden.iter().collect();
    hidden.sort_by(|a, b| sync_format::compare_ordinal(a, b));
    let mut value = object([
        ("mode", Value::from(state.mode)),
        ("epoch", Value::from(state.epoch_utc.timestamp())),
        ("hidden", Value::Array(hidden.into_iter().map(|id| Value::String(id.clone())).collect())),
        ("order", Value::from(state.order)),
    ]);
    if state.mode == YoutubeChannelMode::RESUME {
        value.insert("resumeVideo".into(), Value::String(state.resume_video.clone()));
        value.insert("resumeSeconds".into(), Value::from(state.resume_offset.floor() as i64));
    }
    value
}

/// Playlist channels' places another device won. One whose playlist this computer has not read yet,
/// but whose channel it has, gets its row now and is read; a deletion is not taken.
fn apply_youtube_channels(
    store: &IptvStore,
    records: &[&SyncRecord],
    won: &dyn Fn(&SyncRecord) -> bool,
    playlists: &mut Vec<String>,
) -> Result<()> {
    let mut channels: Option<HashSet<String>> = None;
    for record in records {
        let rest = record.key.split_once('/').map_or("", |(_, rest)| rest);
        let playlist_id = sync_format::unsegment(rest);
        if playlist_id.is_empty() || !won(record) {
            continue;
        }

        if store.youtube_channel(&playlist_id)?.is_none() {
            if channels.is_none() {
                channels = Some(
                    store
                        .manual_channel_entries()?
                        .iter()
                        .filter_map(|channel| platform(&channel.stream_url).playlist)
                        .collect(),
                );
            }
            if !channels.as_ref().is_some_and(|channels| channels.contains(&playlist_id)) {
                continue;
            }
            store.ensure_youtube_playlist(&playlist_id)?;
        }

        let value = record.value.as_ref().expect("a won record has a value");
        let mode = if number(value, "mode") == i64::from(YoutubeChannelMode::RESUME) {
            YoutubeChannelMode::RESUME
        } else {
            YoutubeChannelMode::LIVE
        };
        store.set_youtube_mode(&playlist_id, mode)?;
        store
            .set_youtube_epoch(&playlist_id, DateTime::from_timestamp(number(value, "epoch"), 0).unwrap_or_default())?;
        if mode == YoutubeChannelMode::RESUME {
            let video = text(value, "resumeVideo").unwrap_or_default();
            store.set_youtube_resume(&playlist_id, &video, number(value, "resumeSeconds").max(0) as f64)?;
        }
        let hidden: Vec<String> = match value.get("hidden") {
            Some(Value::Array(items)) => {
                items.iter().filter_map(Value::as_str).filter(|id| !id.is_empty()).map(str::to_owned).collect()
            }
            _ => Vec::new(),
        };
        store.set_youtube_hidden(&playlist_id, &hidden)?;
        store.set_youtube_order(&playlist_id, number(value, "order").clamp(0, 2) as i32)?;
        // Its guide is written again from the new place.
        if !playlists.contains(&playlist_id) {
            playlists.push(playlist_id);
        }
    }
    Ok(())
}

fn vod_value(entry: &VodProgressEntry) -> JsonObject {
    let mut value = object([
        ("pos", real(entry.position_seconds)),
        ("dur", real(entry.duration_seconds)),
        ("updated", Value::from(entry.updated_ms)),
        ("title", Value::String(entry.title.clone())),
        ("poster", Value::String(entry.poster_url.clone())),
        ("finished", Value::Bool(entry.finished)),
    ]);
    if entry.kind == "series" {
        value.insert("seriesId".into(), Value::String(entry.item_id.clone()));
        value.insert("season".into(), Value::from(entry.season));
        value.insert("episode".into(), Value::from(entry.episode_number));
        value.insert("subtitle".into(), Value::String(entry.subtitle.clone()));
    }
    value
}

/// Writes into the databases every record of `merged` that differs from `now`: another device's change won. Not
/// taken for the user's own change (the store is quiet meanwhile; the catalogue is written past its writer).
pub fn apply(
    store: &IptvStore,
    catalog_path: Option<&Path>,
    merged: &Records,
    now: &BTreeMap<String, JsonObject>,
) -> Result<SyncApplied> {
    let quiet = store::quiet_synced_changes();
    store::set_quiet_synced_changes(true);
    let result = apply_quietly(store, catalog_path.filter(|path| path.exists()), merged, now);
    store::set_quiet_synced_changes(quiet);
    result
}

fn apply_quietly(
    store: &IptvStore,
    catalog_path: Option<&Path>,
    merged: &Records,
    now: &BTreeMap<String, JsonObject>,
) -> Result<SyncApplied> {
    let won = |record: &SyncRecord| {
        !record.deleted()
            && now
                .get(&record.key)
                .is_none_or(|held| canonical_object(Some(held)) != canonical_object(record.value.as_ref()))
    };
    let removed = |record: &SyncRecord| record.deleted() && now.contains_key(&record.key);

    let mut by_kind: HashMap<&str, Vec<&SyncRecord>> = HashMap::new();
    for record in merged.values() {
        let kind = record.key.split('/').next().unwrap_or_default();
        by_kind.entry(kind).or_default().push(record);
    }
    let of = |kind: &str| -> Vec<&SyncRecord> { by_kind.get(kind).cloned().unwrap_or_default() };

    let mut applied = SyncApplied::default();

    for record in of("profile") {
        let parts: Vec<&str> = record.key.split('/').collect();
        if parts.len() != 2 {
            continue;
        }
        let id = sync_format::unsegment(parts[1]);
        if won(record) {
            let value = record.value.as_ref().expect("a won record has a value");
            let profile =
                Profile { id, name: text(value, "name").unwrap_or_default(), color: number(value, "color") as i32 };
            store.save_profile(&profile)?;
            applied.profiles_changed = true;
        } else if removed(record) && id != DEFAULT_PROFILE {
            store.delete_profile(&id)?;
            applied.profiles_changed = true;
        }
    }

    // Sources before what hangs on them, so a favourite of an account just added finds it.
    let sources: HashMap<String, IptvSource> =
        synced_sources(store)?.into_iter().map(|(source, account)| (account, source)).collect();
    for record in of("source") {
        let parts: Vec<&str> = record.key.split('/').collect();
        if parts.len() != 2 {
            continue;
        }
        let account = parts[1];
        if won(record) {
            let value = record.value.as_ref().expect("a won record has a value");
            let kind = match text(value, "kind").as_deref() {
                Some("xtream") => IptvSourceKind::Xtream,
                Some("m3u") => IptvSourceKind::M3u,
                _ => continue,
            };
            let xtream = kind == IptvSourceKind::Xtream;
            let name = text(value, "name").unwrap_or_default();
            let url = text(value, "url").unwrap_or_default();
            let username = if xtream { text(value, "username").unwrap_or_default() } else { String::new() };
            let password = if xtream { text(value, "password").unwrap_or_default() } else { String::new() };
            let epg = text(value, "epgUrl").unwrap_or_default();
            if url.is_empty() {
                continue;
            }

            let id = match sources.get(account) {
                Some(existing) => {
                    // A record from before singleConnection leaves this computer's choice alone.
                    let single = flag(value, "singleConnection", existing.single_connection);
                    let changed = existing.url != url
                        || existing.username != username
                        || existing.password != password
                        || existing.epg_url != epg;
                    store.update_source(&IptvSource {
                        name,
                        url,
                        username,
                        password,
                        epg_url: epg,
                        single_connection: single,
                        ..existing.clone()
                    })?;
                    if changed {
                        applied.sources_to_read.push(existing.id);
                    }
                    existing.id
                }
                None => {
                    let shown = if name.is_empty() { url.clone() } else { name };
                    let mut source = IptvSource::new(0, kind, &shown, &url, &username, &password, &epg);
                    source.single_connection = flag(value, "singleConnection", true);
                    let id = store.add_source(&source)?;
                    applied.sources_to_read.push(id);
                    id
                }
            };

            if value
                .get("position")
                .is_some_and(|position| !matches!(position, Value::Null | Value::Object(_) | Value::Array(_)))
            {
                store.set_source_position(id, number(value, "position") as i32)?;
            }
            applied.lists_changed = true;
        } else if removed(record) {
            if let Some(gone) = sources.get(account) {
                store.delete_source(gone.id)?;
                applied.lists_changed = true;
            }
        }
    }

    let ids: HashMap<String, i64> =
        synced_sources(store)?.into_iter().map(|(source, account)| (account, source.id)).collect();

    for kind in ["fav", "group", "chan"] {
        for record in of(kind) {
            let parts: Vec<&str> = record.key.split('/').collect();
            if parts.len() != 3 {
                continue;
            }
            let Some(&source_id) = ids.get(parts[1]) else {
                continue;
            };
            let is_won = won(record);
            if !is_won && !removed(record) {
                continue;
            }

            let name = sync_format::unsegment(parts[2]);
            let value = record.value.as_ref();
            let hidden = is_won && value.is_some_and(|value| flag(value, "hidden", false));
            let position = if is_won { value.and_then(position_of) } else { None };
            match kind {
                "fav" => store.set_favourite(source_id, &name, is_won)?,
                "group" => store.set_group_marks(source_id, &name, hidden, position)?,
                _ => {
                    let alias = if is_won {
                        value.and_then(|value| text(value, "alias")).unwrap_or_default()
                    } else {
                        String::new()
                    };
                    store.set_channel_marks(source_id, &name, hidden, &alias, position)?;
                }
            }
            applied.lists_changed = true;
        }
    }

    for record in of("vodcat") {
        let parts: Vec<&str> = record.key.split('/').collect();
        if parts.len() != 4 || !matches!(parts[2], "movie" | "series") {
            continue;
        }
        let Some(&source_id) = ids.get(parts[1]) else {
            continue;
        };
        let is_won = won(record);
        if is_won || removed(record) {
            store.set_vod_category_hidden(source_id, parts[2], &sync_format::unsegment(parts[3]), is_won)?;
            applied.vod_categories_changed = true;
        }
    }

    let mut playlists = Vec::new();
    if apply_manual(store, &of("manual"), &won, &removed, &mut playlists)? {
        applied.lists_changed = true;
    }
    apply_youtube_channels(store, &of("ytchan"), &won, &mut playlists)?;

    applied.vod_changed = apply_vod(store, &of("vod"), &ids, now, &won, &removed)?;

    let settings: Vec<&SyncRecord> =
        of("setting").into_iter().filter(|record| won(record) || removed(record)).collect();
    applied.settings_changed = settings_sync_adapter::apply(store, catalog_path, settings)?;

    // A deletion of the list is not taken: another device without a dish has nothing to say about this one's
    // channels.
    if let Some(path) = catalog_path {
        if let Some(block) = of(dish_sync_adapter::KEY).into_iter().find(|record| record.key == dish_sync_adapter::KEY)
        {
            if won(block) {
                dish_sync_adapter::apply(path, block.value.as_ref().expect("a won record has a value"))?;
                applied.dish_changed = true;
            }
        }
    }

    applied.playlists_to_read = playlists;
    Ok(applied)
}

/// Manual channels by address: one added elsewhere is added as if typed in here (platform channels
/// with page and guide key); one changed takes its name, group and logo; one removed goes, every copy of it.
fn apply_manual(
    store: &IptvStore,
    records: &[&SyncRecord],
    won: &dyn Fn(&SyncRecord) -> bool,
    removed: &dyn Fn(&SyncRecord) -> bool,
    playlists: &mut Vec<String>,
) -> Result<bool> {
    let mut changed = false;
    for record in records {
        let rest = record.key.split_once('/').map_or("", |(_, rest)| rest);
        let url = sync_format::unsegment(rest);
        if url.is_empty() || movie_channel_client::stream_channel(&url).is_some() {
            continue;
        }

        let entries = store.manual_channel_entries()?;
        let held: Vec<&ManualChannelEntry> = entries.iter().filter(|channel| channel.stream_url == url).collect();
        if removed(record) {
            for channel in &held {
                store.delete_manual_channel(channel.id)?;
            }
            changed |= !held.is_empty();
            continue;
        }

        if !won(record) {
            continue;
        }

        let value = record.value.as_ref().expect("a won record has a value");
        let mut group = text(value, "group").unwrap_or_default().trim().to_owned();
        let logo = text(value, "logo").unwrap_or_default().trim().to_owned();
        let found = platform(&url);
        if group.is_empty() {
            group = found.group.to_owned();
        }

        let names: HashSet<String> =
            entries.iter().filter(|channel| channel.stream_url != url).map(|channel| fold(&channel.name)).collect();
        let mut wanted = text(value, "name").unwrap_or_default().trim().to_owned();
        if wanted.is_empty() {
            wanted = held.first().map_or_else(|| manual_lines::name_from_address(&url), |channel| channel.name.clone());
        }

        // Names are unique among manual channels here; one taken already is told apart, and that name goes back
        // to the other devices.
        let mut name = wanted.clone();
        let mut n = 2;
        while names.contains(&fold(&name)) {
            name = format!("{wanted} ({n})");
            n += 1;
        }

        if let Some(first) = held.first() {
            store.update_manual_channel(first.id, &name, &group, &logo)?;
        } else {
            let group = if group.is_empty() { DEFAULT_MANUAL_GROUP } else { group.as_str() };
            // Not a channel this computer can keep: the record stays as it is.
            if store.add_manual_channel(&name, &url, group, &logo, &found.referrer, &found.epg_key).is_err() {
                continue;
            }
            if let Some(playlist) = found.playlist {
                playlists.push(playlist);
            }
        }
        changed = true;
    }
    Ok(changed)
}

/// Case folded one character at a time, to compare names as the store does.
fn fold(text: &str) -> String {
    text.chars()
        .map(|c| {
            let mut upper = c.to_uppercase();
            match (upper.next(), upper.next()) {
                (Some(single), None) => single,
                _ => c,
            }
        })
        .collect()
}

struct Platform {
    group: &'static str,
    referrer: String,
    epg_key: String,
    playlist: Option<String>,
}

/// What a platform channel is stored with here besides its address, as the add channels box stores it: its group,
/// page and guide key.
fn platform(url: &str) -> Platform {
    if let Some(slug) = kick::try_stream_slug(url) {
        return Platform {
            group: "Kick",
            referrer: kick::channel_address(&slug),
            epg_key: format!("kick:{slug}"),
            playlist: None,
        };
    }
    if let Some(login) = twitch::try_stream_login(url) {
        return Platform {
            group: "Twitch",
            referrer: twitch::channel_address(&login),
            epg_key: format!("twitch:{login}"),
            playlist: None,
        };
    }
    if let Some(playlist) = youtube::stream_playlist(url) {
        return Platform {
            group: "YouTube",
            referrer: youtube::playlist_address(&playlist),
            epg_key: format!("{YOUTUBE_GUIDE_PREFIX}{playlist}"),
            playlist: Some(playlist),
        };
    }
    if let Some(handle) = youtube::live_channel(url) {
        return Platform {
            group: "YouTube",
            referrer: format!("https://www.youtube.com/{handle}"),
            epg_key: format!("youtube-live:{handle}"),
            playlist: None,
        };
    }
    Platform { group: "", referrer: String::new(), epg_key: String::new(), playlist: None }
}

/// A record's place: a whole number, or none for the playlist's own order.
fn position_of(value: &JsonObject) -> Option<i32> {
    value.get("position").filter(|position| position.is_number()).map(|_| number(value, "position") as i32)
}

type SeriesKey = (String, i64, String);

/// A film's record is its row. A series' row is about the newest of its episode records: it follows
/// that one, and goes once every one of them is deleted.
fn apply_vod(
    store: &IptvStore,
    records: &[&SyncRecord],
    ids: &HashMap<String, i64>,
    now: &BTreeMap<String, JsonObject>,
    won: &dyn Fn(&SyncRecord) -> bool,
    removed: &dyn Fn(&SyncRecord) -> bool,
) -> Result<bool> {
    let mut changed = false;
    let rows: HashMap<(String, String, i64, String), VodProgressEntry> = store
        .vod_progress_list(None)?
        .into_iter()
        .map(|entry| ((entry.profile.clone(), entry.kind.clone(), entry.source_id, entry.item_id.clone()), entry))
        .collect();
    let mut newest: HashMap<SeriesKey, &SyncRecord> = HashMap::new();
    let mut order: Vec<SeriesKey> = Vec::new();

    for record in records {
        let parts: Vec<&str> = record.key.split('/').collect();
        if parts.len() != 5 {
            continue;
        }
        let Some(&source_id) = ids.get(parts[2]) else {
            continue;
        };

        let profile = sync_format::unsegment(parts[1]);
        let id = sync_format::unsegment(parts[4]);
        if parts[3] == "movie" {
            if won(record) {
                let row = rows.get(&(profile.clone(), "movie".to_owned(), source_id, id.clone()));
                store.save_vod_progress(&entry(record, &profile, "movie", source_id, &id, "", row))?;
                changed = true;
            } else if removed(record) {
                store.remove_vod_progress(&profile, "movie", source_id, &id)?;
                changed = true;
            }
        } else if parts[3] == "episode" && !record.deleted() {
            let Some(series_id) = record.value.as_ref().and_then(|value| text(value, "seriesId")) else {
                continue;
            };
            if series_id.is_empty() {
                continue;
            }
            let series = (profile, source_id, series_id);
            match newest.get(&series) {
                Some(held) if !later(record, held) => {}
                Some(_) => {
                    newest.insert(series, record);
                }
                None => {
                    order.push(series.clone());
                    newest.insert(series, record);
                }
            }
        }
    }

    for series in &order {
        let record = newest[series];
        let (profile, source_id, series_id) = series;
        let episode_id = sync_format::unsegment(record.key.split('/').nth(4).unwrap_or_default());
        let row = rows.get(&(profile.clone(), "series".to_owned(), *source_id, series_id.clone()));
        let same = row.is_some_and(|row| row.episode_id == episode_id)
            && now
                .get(&record.key)
                .is_some_and(|held| canonical_object(Some(held)) == canonical_object(record.value.as_ref()));
        if same {
            continue;
        }
        store.save_vod_progress(&entry(record, profile, "series", *source_id, series_id, &episode_id, row))?;
        changed = true;
    }

    let accounts: HashMap<i64, &str> = ids.iter().map(|(account, id)| (*id, account.as_str())).collect();
    for row in rows.values().filter(|row| row.kind == "series" && !row.episode_id.is_empty()) {
        let Some(account) = accounts.get(&row.source_id) else {
            continue;
        };
        if newest.contains_key(&(row.profile.clone(), row.source_id, row.item_id.clone())) {
            continue;
        }
        let key = vod_key(&row.profile, account, "episode", &row.episode_id);
        if records.iter().find(|record| record.key == key).is_some_and(|record| record.deleted()) {
            store.remove_vod_progress(&row.profile, "series", row.source_id, &row.item_id)?;
            changed = true;
        }
    }

    Ok(changed)
}

fn later(a: &SyncRecord, b: &SyncRecord) -> bool {
    let (au, bu) = (updated(a), updated(b));
    if au != bu {
        au > bu
    } else {
        std::ptr::eq(sync_format::newer(a, b), a)
    }
}

fn updated(record: &SyncRecord) -> i64 {
    let given = record.value.as_ref().map_or(0, |value| number(value, "updated"));
    if given > 0 {
        given
    } else {
        record.time
    }
}

/// A row from a record. What the record does not carry (the stream's address, a film's subtitle) is kept from the
/// row it replaces, when that is about the same title.
fn entry(
    record: &SyncRecord,
    profile: &str,
    kind: &str,
    source_id: i64,
    item_id: &str,
    episode_id: &str,
    row: Option<&VodProgressEntry>,
) -> VodProgressEntry {
    let empty = JsonObject::new();
    let value = record.value.as_ref().unwrap_or(&empty);
    let same_item = row.filter(|row| row.episode_id == episode_id);
    VodProgressEntry {
        kind: kind.to_owned(),
        source_id,
        item_id: item_id.to_owned(),
        episode_id: episode_id.to_owned(),
        stream_url: same_item.map(|row| row.stream_url.clone()).unwrap_or_default(),
        title: text(value, "title").unwrap_or_default(),
        subtitle: if kind == "series" {
            text(value, "subtitle").unwrap_or_default()
        } else {
            same_item.map(|row| row.subtitle.clone()).unwrap_or_default()
        },
        poster_url: text(value, "poster").unwrap_or_default(),
        position_seconds: real_of(value, "pos"),
        duration_seconds: real_of(value, "dur"),
        updated_ms: updated(record),
        profile: profile.to_owned(),
        season: number(value, "season") as i32,
        episode_number: number(value, "episode") as i32,
        finished: flag(value, "finished", false),
    }
}

// --- reading values loosely: another device's types are its own ---

fn text(value: &JsonObject, name: &str) -> Option<String> {
    match value.get(name) {
        Some(Value::String(text)) => Some(text.clone()),
        Some(number @ Value::Number(_)) => Some(sync_format::to_json_string(number)),
        _ => None,
    }
}

fn real_of(value: &JsonObject, name: &str) -> f64 {
    value.get(name).and_then(Value::as_f64).unwrap_or(0.0)
}

fn number(value: &JsonObject, name: &str) -> i64 {
    real_of(value, name) as i64
}

fn flag(value: &JsonObject, name: &str, fallback: bool) -> bool {
    value.get(name).and_then(Value::as_bool).unwrap_or(fallback)
}
