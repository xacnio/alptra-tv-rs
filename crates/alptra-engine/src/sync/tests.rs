//! Sync without Google: two databases of their own syncing through files kept in memory, as two devices
//! would through Drive. Only temporary folders are touched.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use rusqlite::{params, Connection};
use serde_json::{json, Value};

use super::iptv_sync_adapter::{self as adapter};
use super::sync_engine::{self, SyncOutcome};
use super::sync_format::{self, canonical_object, AppVersion, JsonObject, Records, SyncDevice, SyncRecord};
use super::{dish_sync_adapter, settings_sync_adapter};
use crate::catalog::setup;
use crate::iptv::models::{IptvSource, IptvSourceKind};
use crate::iptv::store::{IptvStore, Profile, VodProgressEntry, DEFAULT_MANUAL_GROUP, DEFAULT_PROFILE};
use crate::iptv::youtube;
use crate::iptv::youtube_options::YoutubeChannelMode;

const DEVICE_A: &str = "aaaaaaaa-0000-0000-0000-000000000000";
const DEVICE_B: &str = "bbbbbbbb-0000-0000-0000-000000000000";

struct Net {
    files: HashMap<String, Records>,
    lasts: HashMap<String, Records>,
    catalogs: HashMap<String, PathBuf>,
    clock: i64,
}

impl Net {
    fn new(clock: i64) -> Self {
        Self { files: HashMap::new(), lasts: HashMap::new(), catalogs: HashMap::new(), clock }
    }

    fn sync(&mut self, store: &IptvStore, device: &str, extra: Vec<SyncRecord>) -> SyncOutcome {
        self.clock += 60_000;
        let mut remotes: Vec<Records> =
            self.files.iter().filter(|(owner, _)| owner.as_str() != device).map(|(_, file)| file.clone()).collect();
        if !extra.is_empty() {
            remotes.push(extra.into_iter().map(|record| (record.key.clone(), record)).collect());
        }
        store.ensure_default_profile("Default").unwrap();
        let last = self.lasts.get(device).cloned().unwrap_or_default();
        let catalog = self.catalogs.get(device).cloned();
        let outcome = sync_engine::run(store, catalog.as_deref(), &last, &remotes, device, self.clock, None).unwrap();
        // Through the file format, as Drive would carry it.
        let about =
            SyncDevice { id: device.into(), name: device[..4].into(), platform: "windows".into(), app: "test".into() };
        let text =
            sync_format::file_json(&about, &sync_format::writable(outcome.merged.values(), self.clock), self.clock);
        self.files.insert(device.into(), sync_format::parse_file(&text));
        self.lasts.insert(device.into(), sync_format::parse_file(&text));
        outcome
    }

    fn value(&self, device: &str, key: &str) -> String {
        match self.files[device].get(key) {
            Some(record) if !record.deleted() => canonical_object(record.value.as_ref()),
            _ => "(none)".into(),
        }
    }
}

fn object(value: Value) -> JsonObject {
    value.as_object().unwrap().clone()
}

fn fresh(dir: &Path, name: &str) -> IptvStore {
    IptvStore::open(Some(&dir.join(name))).unwrap()
}

fn fresh_catalogue(dir: &Path, name: &str) -> PathBuf {
    let path = dir.join(name);
    setup::ensure_created(Some(&path)).unwrap();
    path
}

fn open(path: &Path) -> Connection {
    Connection::open(path).unwrap()
}

fn scalar(connection: &Connection, sql: &str) -> String {
    connection.query_row(sql, [], |row| row.get::<_, rusqlite::types::Value>(0)).map_or_else(
        |_| "(none)".into(),
        |value| match value {
            rusqlite::types::Value::Integer(n) => n.to_string(),
            rusqlite::types::Value::Text(text) => text,
            other => format!("{other:?}"),
        },
    )
}

fn movie(source: i64, clock: i64) -> VodProgressEntry {
    VodProgressEntry {
        kind: "movie".into(),
        source_id: source,
        item_id: "1001".into(),
        episode_id: String::new(),
        stream_url: "http://panel.example:8080/movie/user/pass/1001.mkv".into(),
        title: "The Garfield Movie (2024)".into(),
        subtitle: "2024".into(),
        poster_url: "http://p/1.jpg".into(),
        position_seconds: 1421.5,
        duration_seconds: 5400.0,
        updated_ms: clock - 5_000,
        profile: DEFAULT_PROFILE.into(),
        season: 0,
        episode_number: 0,
        finished: false,
    }
}

#[test]
fn two_devices_settle_on_one_state() {
    let dir = tempfile::tempdir().unwrap();
    let a = fresh(dir.path(), "a.db");
    let b = fresh(dir.path(), "b.db");
    let mut net = Net::new(1_730_000_000_000);
    let clock = net.clock;
    let account = sync_format::account(true, "http://panel.example:8080", "user");

    let source_a = a
        .add_source(&IptvSource::new(
            0,
            IptvSourceKind::Xtream,
            "Benim IPTV",
            "http://panel.example:8080",
            "user",
            "pass",
            "",
        ))
        .unwrap();
    a.add_source(&IptvSource::new(0, IptvSourceKind::M3u, "Local file", r"C:\lists\local.m3u", "", "", "")).unwrap();
    a.set_favourite(source_a, "TRT 1 HD", true).unwrap();
    a.set_groups_hidden(source_a, &["Adult / XXX"], true).unwrap();
    a.set_aliases([(source_a, "TR: SHOW TV FHD", "Show TV")]).unwrap();
    a.save_vod_progress(&movie(source_a, clock)).unwrap();
    let series = VodProgressEntry {
        kind: "series".into(),
        item_id: "812".into(),
        episode_id: "9005".into(),
        stream_url: "http://x/9005.mp4".into(),
        title: "Dizi".into(),
        subtitle: "S01E05 · Bölüm".into(),
        poster_url: "http://p/s.jpg".into(),
        position_seconds: 600.0,
        duration_seconds: 2700.0,
        updated_ms: clock - 4_000,
        season: 1,
        episode_number: 5,
        ..movie(source_a, clock)
    };
    a.save_vod_progress(&series).unwrap();

    let future = SyncRecord::new("future/kind", 1, "zzzz", Some(object(json!({"x": 1}))));
    let first = net.sync(&a, DEVICE_A, vec![future]);
    assert!(first.local_changes >= 7, "{}", first.local_changes);
    assert!(!first.merged.keys().any(|key| key.starts_with("source/") && *key != adapter::source_key(&account)));
    assert!(first.merged.contains_key("future/kind"));

    let second = net.sync(&a, DEVICE_A, vec![]);
    assert_eq!(second.local_changes, 0);
    assert!(!second.applied.any());

    let at_b = net.sync(&b, DEVICE_B, vec![]);
    let source_b = b.sources().unwrap().into_iter().find(|source| source.kind == IptvSourceKind::Xtream).unwrap();
    assert_eq!(
        (source_b.name.as_str(), source_b.username.as_str(), source_b.password.as_str()),
        ("Benim IPTV", "user", "pass")
    );
    assert_eq!(at_b.applied.sources_to_read, [source_b.id]);
    let id_b = source_b.id;
    assert!(b.favourite_channels().unwrap().contains(&(id_b, "TRT 1 HD".into())));
    assert!(b.hidden_groups().unwrap().contains(&(id_b, "Adult / XXX".into())));
    assert!(b.channel_prefs().unwrap().contains(&(id_b, "TR: SHOW TV FHD".into(), false, "Show TV".into())));
    let progress = b.vod_progress_list(Some(DEFAULT_PROFILE)).unwrap();
    let series_b = progress.iter().find(|entry| entry.kind == "series").unwrap().clone();
    assert_eq!((series_b.item_id.as_str(), series_b.episode_id.as_str()), ("812", "9005"));
    assert_eq!((series_b.season, series_b.episode_number, series_b.position_seconds), (1, 5, 600.0));
    assert_eq!(series_b.title, "Dizi");
    assert!(progress.iter().any(|entry| entry.kind == "movie"
        && entry.item_id == "1001"
        && entry.position_seconds == 1421.5
        && entry.stream_url.is_empty()));
    assert_eq!(net.sync(&b, DEVICE_B, vec![]).local_changes, 0);

    // Half way through the next episode on the phone; the computer follows.
    let clock = net.clock;
    b.save_vod_progress(&VodProgressEntry {
        episode_id: "9006".into(),
        episode_number: 6,
        subtitle: "S01E06 · Sonraki".into(),
        position_seconds: 300.0,
        updated_ms: clock + 30_000,
        stream_url: String::new(),
        ..series_b.clone()
    })
    .unwrap();
    net.sync(&b, DEVICE_B, vec![]);
    let newer = &net.files[DEVICE_B][&adapter::vod_key("default", &account, "episode", "9006")];
    let older = &net.files[DEVICE_B][&adapter::vod_key("default", &account, "episode", "9005")];
    assert!(!newer.deleted() && !older.deleted());
    net.sync(&a, DEVICE_A, vec![]);
    let series_a =
        a.vod_progress_list(Some(DEFAULT_PROFILE)).unwrap().into_iter().find(|entry| entry.kind == "series").unwrap();
    assert_eq!((series_a.episode_id.as_str(), series_a.position_seconds), ("9006", 300.0));
    assert!(series_a.stream_url.is_empty());
    assert_eq!(net.sync(&a, DEVICE_A, vec![]).local_changes, 0);

    // An older place never overwrites a newer one.
    a.save_vod_progress(&VodProgressEntry { position_seconds: 100.0, updated_ms: net.clock - 1_000_000, ..series_a })
        .unwrap();
    net.sync(&a, DEVICE_A, vec![]);
    let series_a =
        a.vod_progress_list(Some(DEFAULT_PROFILE)).unwrap().into_iter().find(|entry| entry.kind == "series").unwrap();
    assert_eq!(series_a.position_seconds, 300.0);

    // A favourite taken away, and a profile added, on the computer.
    a.set_favourite(source_a, "TRT 1 HD", false).unwrap();
    a.save_profile(&Profile { id: "11111111-2222-3333-4444-555555555555".into(), name: "Ben".into(), color: 3 })
        .unwrap();
    net.sync(&a, DEVICE_A, vec![]);
    net.sync(&b, DEVICE_B, vec![]);
    assert!(!b.favourite_channels().unwrap().contains(&(id_b, "TRT 1 HD".into())));
    assert!(b.profiles().unwrap().iter().any(|profile| profile.name == "Ben" && profile.color == 3));

    // A series forgotten: every one of its episode records goes.
    b.remove_vod_progress(DEFAULT_PROFILE, "series", id_b, "812").unwrap();
    net.sync(&b, DEVICE_B, vec![]);
    assert!(net.files[DEVICE_B]
        .iter()
        .filter(|(key, _)| key.contains("/episode/"))
        .all(|(_, record)| record.deleted()));
    net.sync(&a, DEVICE_A, vec![]);
    assert!(a.vod_progress_list(None).unwrap().iter().all(|entry| entry.kind != "series"));

    // The account removed on the phone: gone here, with its favourites.
    b.set_favourite(id_b, "Kanal D", true).unwrap();
    net.sync(&b, DEVICE_B, vec![]);
    net.sync(&a, DEVICE_A, vec![]);
    b.delete_source(id_b).unwrap();
    net.sync(&b, DEVICE_B, vec![]);
    net.sync(&a, DEVICE_A, vec![]);
    assert!(a.sources().unwrap().iter().all(|source| source.kind != IptvSourceKind::Xtream));
    assert_eq!(net.sync(&a, DEVICE_A, vec![]).local_changes, 0);
    assert_eq!(net.sync(&b, DEVICE_B, vec![]).local_changes, 0);
}

/// Two satellites as a scan and a TKGS reading leave them: Eutelsat 7E with one channel, Türksat with its name and
/// a channel's in Latin-5 bytes (as the native application wrote them), and a TKGS list put in out of order.
fn fill_dish(path: &Path) {
    let latin5 = |text: &str| encoding_rs::WINDOWS_1254.encode(text).0.into_owned();
    let connection = open(path);
    connection
        .execute(
            "INSERT INTO satellite (id, name, orbital_tenths, diseqc_port, lnb_low, lnb_high, lnb_switch, tkgs_mode, selected_tkgs)
             VALUES (0, CAST(?1 AS TEXT), 420, 0, 9750, 10600, 11700, 1, 0)",
            params![latin5("Türksat 4A")],
        )
        .unwrap();
    connection
        .execute(
            "INSERT INTO channel (position, satellite_id, transponder_pos, service_id, pmt_pid, video_pid, audio_pid,
                                  service_type, video_stream_type, audio_stream_type, has_video, has_audio, scrambled,
                                  favorite, name, provider)
             VALUES (2, 0, 0, 2, 257, 513, 651, 1, 2, 3, 1, 1, 0, 0, CAST(?1 AS TEXT), 'TRT')",
            params![latin5("TRT Haber Ğ")],
        )
        .unwrap();
    connection
        .execute_batch(
            "INSERT INTO satellite (id, name, orbital_tenths, diseqc_port, lnb_low, lnb_high, lnb_switch) VALUES (3, 'Eutelsat 7E', 70, 1, 9750, 10600, 11700);
             INSERT INTO transponder VALUES (0, 0, 11054, 30000, 'V');
             INSERT INTO transponder VALUES (3, 0, 10721, 27500, 'H');
             INSERT INTO channel (position, satellite_id, transponder_pos, service_id, pmt_pid, video_pid, audio_pid, service_type,
                                  video_stream_type, audio_stream_type, has_video, has_audio, scrambled, favorite, name, provider)
             VALUES (1, 3, 0, 10, 256, 512, 650, 1, 2, 3, 1, 1, 0, 1, 'Kanal Ü', 'X');
             INSERT INTO tkgs_list VALUES (0, 0, 1, 'Ulusal'), (0, 1, 2, 'Bölgesel');
             INSERT INTO tkgs_service VALUES (0, 1, 0, 9, 9, 0, 0, 11054, 30000, 'V', 1, 0, 0, 'Yerel');
             INSERT INTO tkgs_service VALUES (0, 0, 1, 2, 2, 513, 651, 11054, 30000, 'V', 1, 0, 0, 'TRT Haber');
             INSERT INTO tkgs_service VALUES (0, 0, 0, 1, 1, 512, 650, 11054, 30000, 'V', 1, 0, 0, 'TRT 1');",
        )
        .unwrap();
}

fn set_catalogue(path: &Path, key: &str, value: &str) {
    open(path)
        .execute(
            "INSERT INTO setting (key, value) VALUES (?1, ?2) ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![key, value],
        )
        .unwrap();
}

fn catalogue_setting(path: &Path, key: &str) -> String {
    scalar(&open(path), &format!("SELECT value FROM setting WHERE key = '{key}'"))
}

/// The block's rows of the given satellites, as canonical JSON, to compare two computers' lists.
fn of_orbitals(dish: &JsonObject, orbitals: &[i64]) -> String {
    let mut part = JsonObject::new();
    for (table, rows) in dish {
        let kept: Vec<Value> = rows
            .as_array()
            .unwrap()
            .iter()
            .filter(|row| orbitals.contains(&row["orbital"].as_i64().unwrap()))
            .cloned()
            .collect();
        part.insert(table.clone(), Value::Array(kept));
    }
    canonical_object(Some(&part))
}

#[test]
fn settings_places_manual_channels_and_the_dish() {
    let dir = tempfile::tempdir().unwrap();
    let c = fresh(dir.path(), "c.db");
    let d = fresh(dir.path(), "d.db");
    let catalog_c = fresh_catalogue(dir.path(), "c-dtv.db");
    let catalog_d = fresh_catalogue(dir.path(), "d-dtv.db");
    let mut net = Net::new(1_740_000_000_000);
    net.catalogs.insert(DEVICE_A.into(), catalog_c.clone());
    net.catalogs.insert(DEVICE_B.into(), catalog_d.clone());

    // 3.7 settings: the catalogue's, and the three kept in the internet channels' database.
    set_catalogue(&catalog_c, "subtitle_scale", "120");
    set_catalogue(&catalog_c, "language", "2");
    set_catalogue(&catalog_c, "volume", "35");
    set_catalogue(&catalog_c, "recording_name_format", "{title}-ğüş");
    c.set_int(youtube::QUALITY_SETTING_KEY, 720).unwrap();
    c.set_int(youtube::QUALITY_MODE_SETTING_KEY, 2).unwrap();
    c.set_text("country", "DE").unwrap();

    // 3.3 and 3.5: a source's connection rule, groups and channels placed.
    let mut panel = IptvSource::new(0, IptvSourceKind::Xtream, "Panel", "http://panel2.example", "u", "p", "");
    panel.single_connection = false;
    let source_c = c.add_source(&panel).unwrap();
    let account = sync_format::account(true, "http://panel2.example", "u");
    c.set_group_marks(source_c, "Spor", false, Some(3)).unwrap();
    c.set_group_marks(source_c, "Yetişkin", true, None).unwrap();
    c.set_channel_marks(source_c, "TRT 1", false, "", Some(12)).unwrap();
    c.set_channel_marks(source_c, "Show", true, "Show TV", None).unwrap();

    // 3.8 manual channels, platform ones by their stored address.
    c.add_manual_channel("Benim Kanal", "http://stream.example/live.m3u8", "", "", "", "").unwrap();
    c.add_manual_channel("xqc", "kick://xqc", "Kick", "http://logo.example/x.png", "https://kick.com/xqc", "kick:xqc")
        .unwrap();
    c.add_manual_channel(
        "Lo-fi",
        "youtube://playlist/PLsynctest",
        "YouTube",
        "",
        &youtube::playlist_address("PLsynctest"),
        "youtube:PLsynctest",
    )
    .unwrap();
    c.ensure_youtube_playlist("PLsynctest").unwrap();
    c.set_youtube_mode("PLsynctest", YoutubeChannelMode::RESUME).unwrap();
    c.set_youtube_epoch("PLsynctest", chrono::DateTime::from_timestamp(1_700_000_000, 0).unwrap()).unwrap();
    c.set_youtube_resume("PLsynctest", "vid2", 42.7).unwrap();
    c.set_youtube_hidden("PLsynctest", &["zz", "aa"]).unwrap();
    c.set_youtube_order("PLsynctest", 1).unwrap();

    // 3.9 a film category put away.
    c.set_vod_category_hidden(source_c, "movie", "Korku", true).unwrap();

    // 3.10 the satellite list.
    fill_dish(&catalog_c);
    let dish_c = dish_sync_adapter::snapshot(&catalog_c).unwrap().unwrap();
    assert_eq!(
        canonical_object(Some(&dish_c)),
        canonical_object(dish_sync_adapter::snapshot(&catalog_c).unwrap().as_ref())
    );
    let satellites = dish_c["satellites"].as_array().unwrap();
    assert!(satellites.iter().any(|satellite| satellite["name"] == "Türksat 4A"));
    assert!(satellites.iter().all(|satellite| satellite.as_object().unwrap().len() == 5));
    let first_channel = dish_c["channel"][0].as_object().unwrap();
    assert!(first_channel.contains_key("serviceId") && first_channel.contains_key("teletextPid"));
    assert!(!first_channel.contains_key("satelliteId"));
    assert_eq!(first_channel["orbital"], 70);
    assert_eq!(sync_format::to_json_string(&first_channel["pmtPid"]), "256");
    assert_eq!(sync_format::to_json_string(&first_channel["categories"]), "\"\"");
    let order: Vec<String> = dish_c["tkgs_service"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| format!("{}.{}", row["listPosition"], row["position"]))
        .collect();
    assert_eq!(order, ["0.0", "0.1", "1.0"]);
    assert!(dish_c["channel"].as_array().unwrap().iter().any(|row| row["name"] == "TRT Haber Ğ"));

    // The other computer already knows Türksat (wired its own way) and Astra, whose channel stands at a place the
    // block uses.
    open(&catalog_d)
        .execute_batch(
            "INSERT INTO satellite (id, name, orbital_tenths, diseqc_port, lnb_low, lnb_high, lnb_switch) VALUES (0, 'Turksat', 420, 1, 5150, 5150, 0);
             INSERT INTO satellite (id, name, orbital_tenths, diseqc_port, lnb_low, lnb_high, lnb_switch) VALUES (1, 'Astra', 192, 2, 9750, 10600, 11700);
             INSERT INTO transponder VALUES (1, 0, 11362, 22000, 'H');
             INSERT INTO channel (position, satellite_id, transponder_pos, service_id, pmt_pid, video_pid, audio_pid, service_type,
                                  video_stream_type, audio_stream_type, has_video, has_audio, scrambled, name, provider)
             VALUES (1, 1, 0, 28006, 100, 101, 102, 1, 2, 3, 1, 1, 0, 'Das Erste', 'ARD');",
        )
        .unwrap();

    // The other computer synced its own list before; the first one's is the later change.
    net.sync(&d, DEVICE_B, vec![]);
    let first_c = net.sync(&c, DEVICE_A, vec![]);
    assert_eq!(net.value(DEVICE_A, "setting/subtitle_scale"), r#"{"value":"120"}"#);
    assert!(!net.files[DEVICE_A].contains_key("setting/volume"));
    assert_eq!(net.value(DEVICE_A, "setting/youtube_resolution"), r#"{"value":"3"}"#);
    assert_eq!(net.value(DEVICE_A, "setting/home_country"), r#"{"value":"DE"}"#);
    assert!(!net.files[DEVICE_A].contains_key("setting/subtitle_color"));
    let source_value = net.files[DEVICE_A][&adapter::source_key(&account)].value.as_ref().unwrap();
    assert_eq!(source_value["singleConnection"], false);
    assert_eq!(net.value(DEVICE_A, &adapter::group_key(&account, "Spor")), r#"{"hidden":false,"position":3}"#);
    assert_eq!(net.value(DEVICE_A, &adapter::group_key(&account, "Yetişkin")), r#"{"hidden":true,"position":null}"#);
    assert_eq!(
        net.value(DEVICE_A, &adapter::channel_key(&account, "TRT 1")),
        r#"{"alias":"","hidden":false,"position":12}"#
    );
    assert_eq!(
        net.value(DEVICE_A, &adapter::manual_key("http://stream.example/live.m3u8")),
        r#"{"group":"","logo":"","name":"Benim Kanal"}"#
    );
    assert_eq!(
        net.value(DEVICE_A, "manual/kick%3A%2F%2Fxqc"),
        r#"{"group":"Kick","logo":"http://logo.example/x.png","name":"xqc"}"#
    );
    assert_eq!(net.value(DEVICE_A, &adapter::vod_category_key(&account, "movie", "Korku")), r#"{"hidden":true}"#);
    assert_eq!(
        net.value(DEVICE_A, &adapter::youtube_channel_key("PLsynctest")),
        r#"{"epoch":1700000000,"hidden":["aa","zz"],"mode":1,"order":1,"resumeSeconds":42,"resumeVideo":"vid2"}"#
    );
    assert!(net.files[DEVICE_A].contains_key(dish_sync_adapter::KEY) && first_c.local_changes > 0);
    assert_eq!(net.sync(&c, DEVICE_A, vec![]).local_changes, 0);

    let at_d = net.sync(&d, DEVICE_B, vec![]);
    assert_eq!(catalogue_setting(&catalog_d, "subtitle_scale"), "120");
    assert_eq!(catalogue_setting(&catalog_d, "language"), "2");
    assert_eq!(catalogue_setting(&catalog_d, "recording_name_format"), "{title}-ğüş");
    assert_eq!(catalogue_setting(&catalog_d, "volume"), "(none)");
    assert_eq!(d.get_int(youtube::QUALITY_SETTING_KEY, 0).unwrap(), 720);
    assert_eq!(d.get_int(youtube::QUALITY_MODE_SETTING_KEY, 0).unwrap(), 2);
    assert_eq!(d.get_text("country", "").unwrap(), "DE");
    assert_eq!(d.get_int("country_chosen", 0).unwrap(), 1);
    assert!(at_d.applied.settings_changed.iter().any(|key| key == "subtitle_scale"));
    assert!(at_d.applied.settings_changed.iter().any(|key| key == youtube::QUALITY_SETTING_KEY));
    let source_d = d.sources().unwrap().into_iter().find(|source| source.kind == IptvSourceKind::Xtream).unwrap();
    assert!(!source_d.single_connection);
    let id_d = source_d.id;
    let groups = d.group_marks().unwrap();
    assert!(groups.contains(&(id_d, "Spor".into(), false, Some(3))));
    assert!(groups.contains(&(id_d, "Yetişkin".into(), true, None)));
    let marks = d.channel_marks().unwrap();
    assert!(marks.contains(&(id_d, "TRT 1".into(), false, String::new(), Some(12))));
    assert!(marks.contains(&(id_d, "Show".into(), true, "Show TV".into(), None)));
    let manual_d = d.manual_channel_entries().unwrap();
    assert!(manual_d.iter().any(|channel| channel.name == "Benim Kanal"
        && channel.stream_url == "http://stream.example/live.m3u8"
        && channel.group == DEFAULT_MANUAL_GROUP));
    assert!(manual_d.iter().any(|channel| channel.name == "xqc"
        && channel.stream_url == "kick://xqc"
        && channel.group == "Kick"
        && channel.logo_url == "http://logo.example/x.png"));
    assert!(manual_d.iter().any(|channel| channel.stream_url == "youtube://playlist/PLsynctest"));
    assert!(at_d.applied.playlists_to_read.iter().any(|playlist| playlist == "PLsynctest"));
    let channels = d.channels().unwrap();
    assert!(channels.iter().any(|channel| channel.name == "xqc" && channel.epg_key == "kick:xqc"));
    assert!(channels.iter().any(|channel| channel.name == "Lo-fi" && channel.epg_key == "youtube:PLsynctest"));
    let youtube_d = d.youtube_channel("PLsynctest").unwrap().unwrap();
    assert_eq!(youtube_d.mode, YoutubeChannelMode::RESUME);
    assert_eq!((youtube_d.resume_video.as_str(), youtube_d.resume_offset, youtube_d.order), ("vid2", 42.0, 1));
    assert_eq!(youtube_d.epoch_utc.timestamp(), 1_700_000_000);
    assert_eq!(youtube_d.hidden, ["aa".to_owned(), "zz".to_owned()].into_iter().collect());
    assert!(d.hidden_vod_categories().unwrap().contains(&(id_d, "movie".into(), "Korku".into())));
    assert!(at_d.applied.vod_categories_changed);

    assert!(at_d.applied.dish_changed);
    {
        let connection = open(&catalog_d);
        assert_eq!(
            scalar(&connection, "SELECT diseqc_port || '/' || lnb_low FROM satellite WHERE orbital_tenths = 420"),
            "1/5150"
        );
        assert_eq!(
            scalar(
                &connection,
                "SELECT diseqc_port || '/' || lnb_low || '/' || lnb_high || '/' || lnb_switch FROM satellite WHERE orbital_tenths = 70"
            ),
            "0/9750/10600/11700"
        );
        assert_eq!(scalar(&connection, "SELECT COUNT(*) FROM channel WHERE name = 'Das Erste'"), "1");
        assert_eq!(scalar(&connection, "SELECT COUNT(*) FROM transponder WHERE satellite_id = 1"), "1");
        let utf8: String = "TRT Haber Ğ".bytes().map(|b| format!("{b:02X}")).collect();
        assert_eq!(
            scalar(&connection, "SELECT hex(name) FROM channel WHERE satellite_id = 0 AND service_id = 2"),
            utf8
        );
    }
    let dish_d = dish_sync_adapter::snapshot(&catalog_d).unwrap().unwrap();
    assert_eq!(of_orbitals(&dish_d, &[70, 420]), of_orbitals(&dish_c, &[70, 420]));

    // Astra goes back to the first computer too; then both settle on one list.
    net.sync(&d, DEVICE_B, vec![]);
    net.sync(&c, DEVICE_A, vec![]);
    assert_eq!(net.sync(&d, DEVICE_B, vec![]).local_changes, 0);
    assert_eq!(net.sync(&c, DEVICE_A, vec![]).local_changes, 0);
    assert_eq!(
        canonical_object(dish_sync_adapter::snapshot(&catalog_c).unwrap().as_ref()),
        canonical_object(dish_sync_adapter::snapshot(&catalog_d).unwrap().as_ref())
    );

    // Cleared on one computer: back to the default on the other.
    open(&catalog_c).execute("DELETE FROM setting WHERE key = 'subtitle_scale'", []).unwrap();
    c.set_channel_marks(source_c, "TRT 1", false, "", None).unwrap();
    let kick =
        c.manual_channel_entries().unwrap().into_iter().find(|channel| channel.stream_url == "kick://xqc").unwrap();
    c.delete_manual_channel(kick.id).unwrap();
    net.sync(&c, DEVICE_A, vec![]);
    assert!(net.files[DEVICE_A]["setting/subtitle_scale"].deleted());
    assert!(net.files[DEVICE_A][&adapter::channel_key(&account, "TRT 1")].deleted());
    net.sync(&d, DEVICE_B, vec![]);
    assert_eq!(catalogue_setting(&catalog_d, "subtitle_scale"), "(none)");
    assert!(!d.channel_marks().unwrap().iter().any(|mark| mark.1 == "TRT 1"));
    assert!(d.manual_channel_entries().unwrap().iter().all(|channel| channel.stream_url != "kick://xqc"));

    // As the phone writes them: a setting, a renamed manual channel, a channel's place.
    let clock = net.clock;
    let from_phone = net.sync(
        &d,
        DEVICE_B,
        vec![
            SyncRecord::new("setting/video_aspect", clock + 1, "phone", Some(object(json!({"value": "2"})))),
            SyncRecord::new(
                adapter::manual_key("http://stream.example/live.m3u8"),
                clock + 1,
                "phone",
                Some(object(json!({"name": "Yeni Ad", "group": "Haber", "logo": "http://l/y.png"}))),
            ),
            SyncRecord::new(
                adapter::channel_key(&account, "Kanal D"),
                clock + 1,
                "phone",
                Some(object(json!({"hidden": false, "alias": "", "position": 4}))),
            ),
        ],
    );
    assert_eq!(catalogue_setting(&catalog_d, "video_aspect"), "2");
    assert!(from_phone.applied.settings_changed.iter().any(|key| key == "video_aspect"));
    assert!(d.manual_channel_entries().unwrap().iter().any(|channel| channel.name == "Yeni Ad"
        && channel.group == "Haber"
        && channel.logo_url == "http://l/y.png"
        && channel.stream_url == "http://stream.example/live.m3u8"));
    assert!(d.channel_marks().unwrap().contains(&(id_d, "Kanal D".into(), false, String::new(), Some(4))));
    assert_eq!(net.sync(&d, DEVICE_B, vec![]).local_changes, 0);
}

#[test]
fn clocks_and_carried_kinds() {
    let mut early = Records::new();
    early.insert("a".into(), SyncRecord::new("a", 500, "x", None));
    assert_eq!(sync_engine::change_clock(100, [&early]), 501);
    assert_eq!(sync_engine::change_clock(1000, [&early]), 1000);
    assert_eq!(sync_engine::change_clock(1000, std::iter::empty()), 1000);

    let old = AppVersion::new(1, 5, 11);
    assert!(sync_engine::carried_unapplied("ytchan/PLx", Some(&old)));
    assert!(!sync_engine::carried_unapplied("ytchan/PLx", Some(&AppVersion::new(1, 5, 12))));
    assert!(!sync_engine::carried_unapplied("ytchan/PLx", None));
    assert!(!sync_engine::carried_unapplied("fav/x/y", Some(&old)));

    // A clock far behind still wins with a change made after everything it has seen.
    let dir = tempfile::tempdir().unwrap();
    let store = fresh(dir.path(), "e.db");
    store.ensure_default_profile("Default").unwrap();
    let mut remote = Records::new();
    let mut value = JsonObject::new();
    value.insert("name".into(), Value::String("Remote".into()));
    value.insert("color".into(), Value::from(0));
    value.insert("extra".into(), Value::from(7));
    remote.insert("profile/default".into(), SyncRecord::new("profile/default", 9_000, "phone", Some(value)));
    let outcome = sync_engine::run(&store, None, &remote, &[], DEVICE_A, 10, None).unwrap();
    let record = &outcome.merged["profile/default"];
    assert_eq!(record.time, 9_001);
    assert_eq!(record.device, DEVICE_A);
    // A field another device wrote, unknown here, survives the local change.
    assert_eq!(canonical_object(record.value.as_ref()), r#"{"color":0,"extra":7,"name":"Default"}"#);
    assert_eq!(outcome.local_changes, 1);
}

#[test]
fn a_ytchan_record_an_older_version_carried_is_taken_not_overwritten() {
    let dir = tempfile::tempdir().unwrap();
    let store = fresh(dir.path(), "f.db");
    store.ensure_default_profile("Default").unwrap();
    store.add_manual_channel("Lo-fi", "youtube://playlist/PLcarried1", "", "", "", "").unwrap();
    store.ensure_youtube_playlist("PLcarried1").unwrap();
    let theirs = object(
        json!({"mode": 1, "epoch": 1_700_000_000, "hidden": [], "order": 0, "resumeVideo": "v", "resumeSeconds": 9}),
    );
    let mut last = Records::new();
    let key = adapter::youtube_channel_key("PLcarried1");
    last.insert(key.clone(), SyncRecord::new(key.clone(), 100, "phone", Some(theirs)));
    let outcome =
        sync_engine::run(&store, None, &last, &[], DEVICE_A, 1_000, Some(&AppVersion::new(1, 5, 11))).unwrap();
    assert_eq!(outcome.merged[&key].device, "phone");
    let state = store.youtube_channel("PLcarried1").unwrap().unwrap();
    assert_eq!((state.mode, state.resume_video.as_str(), state.resume_offset), (YoutubeChannelMode::RESUME, "v", 9.0));
    assert!(outcome.applied.playlists_to_read.iter().any(|playlist| playlist == "PLcarried1"));
}

#[test]
fn settings_adapter_reads_and_writes_both_places() {
    let dir = tempfile::tempdir().unwrap();
    let store = fresh(dir.path(), "g.db");
    let catalog = fresh_catalogue(dir.path(), "g-dtv.db");
    set_catalogue(&catalog, "subtitle_bold", "1");
    store.set_text(youtube::QUALITY_SETTING_KEY, "1080").unwrap();
    let now = settings_sync_adapter::snapshot(&store, Some(&catalog)).unwrap();
    assert_eq!(canonical_object(now.get("setting/subtitle_bold")), r#"{"value":"1"}"#);
    assert_eq!(canonical_object(now.get("setting/youtube_resolution")), r#"{"value":"2"}"#);
    let without = settings_sync_adapter::snapshot(&store, None).unwrap();
    assert!(!without.contains_key("setting/subtitle_bold"));

    let records = [
        SyncRecord::new("setting/youtube_resolution", 1, "x", Some(object(json!({"value": 0})))),
        SyncRecord::new("setting/subtitle_bold", 1, "x", None),
        SyncRecord::new("setting/home_country", 1, "x", Some(object(json!({"value": ""})))),
        SyncRecord::new("setting/volume", 1, "x", Some(object(json!({"value": "9"})))),
    ];
    store.set_text("country", "TR").unwrap();
    store.set_int("country_chosen", 1).unwrap();
    let written = settings_sync_adapter::apply(&store, Some(&catalog), &records).unwrap();
    assert_eq!(written, [youtube::QUALITY_SETTING_KEY, "subtitle_bold", "country"]);
    assert_eq!(store.get_text(youtube::QUALITY_SETTING_KEY, "").unwrap(), "2160");
    assert_eq!(catalogue_setting(&catalog, "subtitle_bold"), "(none)");
    assert_eq!(store.get_text("country", "none").unwrap(), "none");
    assert_eq!(store.get_text("country_chosen", "none").unwrap(), "none");
}
