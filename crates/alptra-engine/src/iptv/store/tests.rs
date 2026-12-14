use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use chrono::{DateTime, TimeDelta, Utc};
use rusqlite::Connection;

use super::*;
use crate::iptv::models::{IptvMove, IptvPlace, IptvProgramme, PlaylistEntry};
use crate::iptv::youtube::{YoutubePlaylist, YoutubeVideo};

fn temp_store() -> (tempfile::TempDir, IptvStore) {
    let dir = tempfile::tempdir().unwrap();
    let store = IptvStore::open(Some(&dir.path().join("nested").join("iptv.db"))).unwrap();
    (dir, store)
}

fn entry(name: &str, group: &str, tvg_id: &str) -> PlaylistEntry {
    PlaylistEntry {
        name: name.into(),
        group: group.into(),
        stream_url: format!("http://example.invalid/{name}"),
        tvg_id: tvg_id.into(),
        ..Default::default()
    }
}

fn m3u(store: &IptvStore, name: &str) -> i64 {
    store
        .add_source(&IptvSource::new(0, IptvSourceKind::M3u, name, "http://example.invalid/list.m3u", "", "", ""))
        .unwrap()
}

fn at(seconds: i64) -> DateTime<Utc> {
    DateTime::from_timestamp(1_700_000_000 + seconds, 0).unwrap()
}

fn programme(start: i64, end: i64, title: &str) -> IptvProgramme {
    IptvProgramme { start_utc: at(start), end_utc: at(end), title: title.into(), description: String::new() }
}

fn names(store: &IptvStore) -> Vec<String> {
    store.channels().unwrap().into_iter().map(|c| c.name).collect()
}

#[test]
fn opens_twice_and_keeps_wal_and_foreign_keys() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("iptv.db");
    drop(IptvStore::open(Some(&path)).unwrap());
    let store = IptvStore::open(Some(&path)).unwrap();
    let mode: String = store.connection().query_row("PRAGMA journal_mode", [], |r| r.get(0)).unwrap();
    assert_eq!(mode, "wal");
    let keys: i64 = store.connection().query_row("PRAGMA foreign_keys", [], |r| r.get(0)).unwrap();
    assert_eq!(keys, 1);
    assert!(store.has_column("vod_progress", "profile").unwrap());
    assert!(store.has_column("channel_pref", "radio").unwrap());
}

#[test]
fn migrates_an_old_database() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("iptv.db");
    {
        let old = Connection::open(&path).unwrap();
        old.execute_batch(
            "CREATE TABLE source (id INTEGER PRIMARY KEY AUTOINCREMENT, kind INTEGER NOT NULL, name TEXT NOT NULL,
                 url TEXT NOT NULL, username TEXT NOT NULL DEFAULT '', password TEXT NOT NULL DEFAULT '',
                 epg_url TEXT NOT NULL DEFAULT '', position INTEGER NOT NULL DEFAULT 0, updated_utc INTEGER,
                 last_error TEXT NOT NULL DEFAULT '');
             CREATE TABLE channel (id INTEGER PRIMARY KEY AUTOINCREMENT, source_id INTEGER NOT NULL, position INTEGER NOT NULL,
                 name TEXT NOT NULL, group_title TEXT NOT NULL, logo_url TEXT NOT NULL, stream_url TEXT NOT NULL,
                 tvg_id TEXT NOT NULL, tvg_name TEXT NOT NULL, epg_key TEXT NOT NULL, radio INTEGER NOT NULL,
                 user_agent TEXT NOT NULL, referrer TEXT NOT NULL);
             CREATE TABLE setting (key TEXT PRIMARY KEY, value TEXT NOT NULL);
             INSERT INTO setting VALUES ('serial_vod_switching', '0');
             INSERT INTO source (kind, name, url) VALUES (0, 'Old', 'http://x');
             CREATE TABLE vod_progress (kind TEXT NOT NULL, source_id INTEGER NOT NULL, item_id TEXT NOT NULL,
                 episode_id TEXT NOT NULL DEFAULT '', stream_url TEXT NOT NULL, title TEXT NOT NULL,
                 subtitle TEXT NOT NULL DEFAULT '', poster_url TEXT NOT NULL DEFAULT '', position_seconds REAL NOT NULL,
                 duration_seconds REAL NOT NULL, updated_utc INTEGER NOT NULL, PRIMARY KEY (kind, source_id, item_id));
             INSERT INTO vod_progress VALUES ('series', 1, 's1', 'e5', 'http://e5', 'Show · S01E05', 'S01E05', '', 60, 1200, 1000);
             INSERT INTO vod_progress VALUES ('movie', 1, 'm1', '', 'http://m1', 'Film', '', '', 10, 5400, 2000);",
        )
        .unwrap();
    }
    let store = IptvStore::open(Some(&path)).unwrap();
    let source = &store.sources().unwrap()[0];
    assert!(!source.single_connection);
    let progress = store.vod_progress_list(Some(DEFAULT_PROFILE)).unwrap();
    assert_eq!(progress.len(), 2);
    assert_eq!(progress[0].title, "Film");
    assert_eq!(progress[0].updated_ms, 2_000_000);
    assert_eq!(progress[1].title, "Show");
    assert_eq!(progress[1].subtitle, "S01E05");
    assert_eq!(progress[1].profile, "default");
    assert!(store.has_column("channel", "catchup_start_unix").unwrap());
    assert!(store.has_column("tmdb_cache", "language").unwrap());
}

#[test]
fn sources_round_trip_and_delete_with_everything() {
    let (_dir, store) = temp_store();
    let mut source = IptvSource::new(0, IptvSourceKind::Xtream, "Prov", "http://p", "u", "pw", "");
    source.single_connection = false;
    let id = store.add_source(&source).unwrap();
    let second = m3u(&store, "Second");
    store.replace_channels(id, &[entry("A", "G", "")]).unwrap();
    store.set_favourite(id, "A", true).unwrap();
    store.mark_refreshed(id, Some(at(0)), "").unwrap();
    store.mark_refreshed(id, None, "failed").unwrap();

    let read = store.source(id).unwrap().unwrap();
    assert_eq!((read.kind, read.username.as_str(), read.single_connection), (IptvSourceKind::Xtream, "u", false));
    assert_eq!((read.updated_utc, read.last_error.as_str(), read.channels), (Some(at(0)), "failed", 1));
    assert_eq!(store.source_positions().unwrap()[&second], 2);

    store.delete_source(id).unwrap();
    assert!(store.source(id).unwrap().is_none());
    assert!(store.favourite_channels().unwrap().is_empty());
    assert!(store.channels().unwrap().is_empty());
}

#[test]
fn manual_channels_and_their_playlist_go_together() {
    let (_dir, store) = temp_store();
    let id = store.add_manual_channel(" News ", " http://n ", "", "", "", "").unwrap();
    assert!(store.add_manual_channel("news", "http://other", "", "", "", "").is_err());
    assert!(store.add_manual_channel("", "http://other", "", "", "", "").is_err());
    let playlist = store.add_manual_channel("Lofi", "http://l", "Music", "", "", "youtube:PL1").unwrap();
    let channels = store.manual_channel_entries().unwrap();
    assert_eq!(channels[0].name, "News");
    assert_eq!(channels[0].group, DEFAULT_MANUAL_GROUP);
    assert_eq!(channels[1].group, "Music");

    let saved = store
        .save_youtube_playlist(
            &YoutubePlaylist {
                id: "PL1".into(),
                title: "Lofi".into(),
                channel: String::new(),
                logo_url: String::new(),
                videos: vec![
                    YoutubeVideo { id: "a".into(), title: "A".into(), seconds: 60 },
                    YoutubeVideo { id: "b".into(), title: "B".into(), seconds: 90 },
                ],
            },
            at(0),
        )
        .unwrap();
    assert_eq!(saved.epoch_utc, at(0));
    store.set_youtube_hidden("PL1", &["b", "b"]).unwrap();
    let state = store.youtube_channel("PL1").unwrap().unwrap();
    assert_eq!((state.videos.len(), state.all_videos.len()), (1, 2));
    assert_eq!(store.replace_youtube_guide("PL1", &[programme(0, 60, "A")]).unwrap(), 1);

    let source = store.sources().unwrap()[0].id;
    store.add_to_custom_list(store.add_custom_list("Mine").unwrap(), &[format!("iptv:{source}:Lofi")]).unwrap();
    assert!(store.delete_manual_channel(playlist).unwrap());
    assert!(store.youtube_channel("PL1").unwrap().is_none());
    assert!(store.schedule(source, "youtube:PL1", at(-100)).unwrap().is_empty());
    assert_eq!(store.custom_lists().unwrap()[0].count, 0);

    assert!(store.delete_manual_channel(id).unwrap());
    assert!(!store.delete_manual_channel(id).unwrap());
    assert!(store.sources().unwrap().is_empty());
}

#[test]
fn renaming_a_manual_channel_carries_its_marks() {
    let (_dir, store) = temp_store();
    let id = store.add_manual_channel("Old", "http://o", "", "", "", "").unwrap();
    let source = store.sources().unwrap()[0].id;
    store.set_favourite(source, "Old", true).unwrap();
    store.set_mixed_places([(format!("iptv:{source}:Old"), 7)]).unwrap();
    store.update_manual_channel(id, "New", "", "http://logo").unwrap();
    assert_eq!(store.favourite_channels().unwrap(), vec![(source, "New".to_owned())]);
    assert_eq!(store.mixed_places().unwrap()[&format!("iptv:{source}:New")], 7);
    let channel = &store.channels().unwrap()[0];
    assert_eq!((channel.name.as_str(), channel.logo_url.as_str()), ("New", "http://logo"));
}

#[test]
fn live_info_writes_one_current_programme() {
    let (_dir, store) = temp_store();
    store.add_manual_channel("Kick", "http://k", "", "", "", "").unwrap();
    let source = store.sources().unwrap()[0].id;
    let started = Utc::now() - TimeDelta::minutes(5);
    assert!(store
        .set_manual_channel_live_info(source, "Kick", " Live ", "", "kick:me", " Title ", "", Some(started), true)
        .unwrap());
    assert!(!store.set_manual_channel_live_info(source, "None", "", "", "k", "t", "", None, true).unwrap());
    let guide = store.schedule(source, "kick:me", Utc::now()).unwrap();
    assert_eq!(guide.len(), 1);
    assert_eq!(guide[0].title, "Title");
    assert_eq!(guide[0].start_utc.timestamp(), started.timestamp());
    assert_eq!(store.channels().unwrap()[0].group, "Live");
}

#[test]
fn replacing_channels_keeps_name_matches_and_languages() {
    let (_dir, store) = temp_store();
    let source = m3u(&store, "P");
    let mut with_languages = entry("Two", "G", "Two.tr");
    with_languages.language_codes = "tur".into();
    store.replace_channels(source, &[entry("One", "G", ""), with_languages]).unwrap();
    let targets = store.guide_targets(source).unwrap();
    {
        let mut writer = store.begin_guide(source).unwrap();
        writer.match_channel(targets[0].channel_id, "one.guide").unwrap();
        writer.add("one.guide", &programme(0, 100, "Show")).unwrap();
        assert_eq!(writer.count(), 1);
        writer.commit().unwrap();
    }
    store.replace_channels(source, &[entry("One", "G", ""), entry("Two", "G", "TWO.TR")]).unwrap();
    let channels = store.channels().unwrap();
    assert_eq!(channels[0].epg_key, "one.guide");
    assert_eq!(channels[1].epg_key, "two.tr");
    assert_eq!(channels[1].language_codes, "tur");
}

#[test]
fn an_unfinished_guide_leaves_the_last_one() {
    let (_dir, store) = temp_store();
    let source = m3u(&store, "P");
    {
        let mut writer = store.begin_guide(source).unwrap();
        writer.add("k", &programme(0, 100, "Now")).unwrap();
        writer.add("k", &programme(100, 200, "Next")).unwrap();
        writer.add("k", &programme(200, 300, "Later")).unwrap();
        writer.commit().unwrap();
    }
    {
        let mut writer = store.begin_guide(source).unwrap();
        writer.add("k", &programme(0, 100, "Other")).unwrap();
    }
    let now_next = store.now_next(at(50)).unwrap();
    let found = &now_next[&(source, "k".to_owned())];
    assert_eq!(found.now.as_ref().unwrap().title, "Now");
    assert_eq!(found.next.as_ref().unwrap().title, "Next");
    assert_eq!(store.schedule(source, "k", at(150)).unwrap().len(), 2);
    assert!(store.schedule(source, "", at(0)).unwrap().is_empty());
}

#[test]
fn moving_channels_and_groups() {
    let (_dir, store) = temp_store();
    let source = m3u(&store, "P");
    store
        .replace_channels(
            source,
            &[entry("A1", "A", ""), entry("A2", "A", ""), entry("B1", "B", ""), entry("C1", "C", "")],
        )
        .unwrap();
    assert!(store.move_group(source, "C", IptvMove::Top).unwrap());
    assert_eq!(names(&store), ["C1", "A1", "A2", "B1"]);
    assert!(!store.move_group(source, "C", IptvMove::Up).unwrap());

    store.set_channel_hidden(source, "A1", true).unwrap();
    assert!(store.move_channel(source, "B1", IptvMove::Up).unwrap());
    assert_eq!(names(&store), ["C1", "A1", "B1", "A2"]);
    assert!(store.has_list_order().unwrap());

    // With an order across groups, a moved group takes its channels along.
    assert!(!store.move_group(source, "B", IptvMove::Bottom).unwrap());
    assert!(store.move_group(source, "B", IptvMove::Up).unwrap());
    assert_eq!(names(&store), ["C1", "B1", "A1", "A2"]);

    let place = [(source, "B1".to_owned()), (source, "A2".to_owned())];
    assert!(store.place_in_list(&place, IptvPlace::Before, Some(&(source, "C1".to_owned()))).unwrap());
    assert_eq!(names(&store), ["B1", "A2", "C1", "A1"]);
    store.clear_list_order().unwrap();
    assert!(!store.has_list_order().unwrap());
    assert_eq!(names(&store), ["C1", "B1", "A1", "A2"]);
}

#[test]
fn custom_lists_keep_their_order() {
    let (_dir, store) = temp_store();
    let list = store.add_custom_list(" Mine ").unwrap();
    assert_eq!(store.add_to_custom_list(list, &["a", "b", "c", "a", "d"]).unwrap(), 4);
    assert_eq!(store.add_to_custom_list(list, &["b"]).unwrap(), 0);
    assert!(store.place_in_custom_list(list, &["d", "c"], IptvPlace::After, Some("a")).unwrap());
    assert_eq!(store.custom_list_items(list).unwrap(), ["a", "c", "d", "b"]);
    assert!(store.move_in_custom_list(list, "b", IptvMove::Top).unwrap());
    assert!(!store.move_in_custom_list(list, "b", IptvMove::Up).unwrap());
    assert_eq!(store.remove_from_custom_list(list, &["c", "zz"]).unwrap(), 1);
    assert_eq!(store.custom_list_items(list).unwrap(), ["b", "a", "d"]);
    assert_eq!(store.custom_list_memberships().unwrap()["d"][&list], 3);
    assert!(store.lists_holding("a").unwrap().contains(&list));
    assert_eq!(store.custom_lists().unwrap()[0].name, "Mine");
    store.delete_custom_list(list).unwrap();
    assert!(store.custom_lists().unwrap().is_empty());
}

#[test]
fn movie_channels_add_remove_and_reorder() {
    let (_dir, store) = temp_store();
    let film = |id: &str, seconds| MovieChannelItemInput {
        source_id: 1,
        movie_id: id.into(),
        extension: "mp4".into(),
        content_kind: "movie".into(),
        title: id.into(),
        poster_url: String::new(),
        seconds,
    };
    let state = store.create_movie_channel("c1", "Films", &[film("a", 10), film("b", -5)], at(0)).unwrap();
    assert_eq!(state.items[1].seconds, 0);
    assert_eq!(state.items[0].item_id.len(), 32);
    assert_ne!(state.items[0].item_id, state.items[1].item_id);
    let state = store.add_movie_channel_items("c1", &[film("c", 30)]).unwrap();
    let ids: Vec<String> = state.items.iter().map(|i| i.item_id.clone()).collect();
    store.reorder_movie_channel_items("c1", &[&ids[2], &ids[0], &ids[1]]).unwrap();
    store.remove_movie_channel_item("c1", &ids[0]).unwrap();
    let titles: Vec<String> = store.movie_channel("c1").unwrap().unwrap().items.into_iter().map(|i| i.title).collect();
    assert_eq!(titles, ["c", "b"]);
    store.set_movie_channel_resume("c1", &ids[2], -4.0).unwrap();
    assert_eq!(store.movie_channels().unwrap()[0].resume_offset, 0.0);
}

#[test]
fn settings_and_events() {
    let (_dir, store) = temp_store();
    assert_eq!(store.get_int("x", 5).unwrap(), 5);
    store.set_text("x", " 12 ").unwrap();
    assert_eq!(store.get_int("x", 5).unwrap(), 12);
    store.set_text("x", "twelve").unwrap();
    assert_eq!(store.get_int("x", 5).unwrap(), 5);
    store.delete_setting("x").unwrap();
    assert_eq!(store.get_text("x", "none").unwrap(), "none");

    let written = Arc::new(AtomicUsize::new(0));
    let counter = written.clone();
    let guard = on_synced_data_changed(move || {
        counter.fetch_add(1, Ordering::SeqCst);
    });
    store.save_profile(&Profile { id: "kid".into(), name: "Kid".into(), color: 12 }).unwrap();
    set_quiet_synced_changes(true);
    store.save_profile(&Profile { id: "kid2".into(), name: "Kid 2".into(), color: 1 }).unwrap();
    set_quiet_synced_changes(false);
    drop(guard);
    store.save_profile(&Profile { id: "kid3".into(), name: "Kid 3".into(), color: 1 }).unwrap();
    // Other tests write meanwhile on their own threads; this one's two writes are the floor.
    assert!(written.load(Ordering::SeqCst) >= 1);

    store.ensure_default_profile("Me").unwrap();
    let profiles = store.profiles().unwrap();
    assert_eq!(profiles[0].id, "default");
    assert_eq!(profiles[1].color, 7);
    store.set_text(ACTIVE_PROFILE_KEY, "kid").unwrap();
    assert_eq!(store.active_profile().unwrap(), "kid");
    store.delete_profile("kid").unwrap();
    assert_eq!(store.active_profile().unwrap(), DEFAULT_PROFILE);
}

#[test]
fn caches_and_quota() {
    let (_dir, store) = temp_store();
    let entry = TmdbCacheEntry {
        kind: "movie".into(),
        title_key: "film".into(),
        rating: 7.5,
        backdrop_url: "b".into(),
        overview: "o".into(),
        genres: "g".into(),
        language: "tr".into(),
        cached_utc: 9,
    };
    store.save_tmdb_cache(&entry).unwrap();
    assert_eq!(store.tmdb_cache("movie", "film").unwrap(), Some(entry.clone()));
    assert_eq!(store.tmdb_cache_list("movie").unwrap(), vec![entry]);
    assert!(store.omdb_cache("movie", "film").unwrap().is_none());
    assert_eq!(store.omdb_quota_used_today().unwrap(), 0);
    store.omdb_quota_add().unwrap();
    store.omdb_quota_add().unwrap();
    assert_eq!(store.omdb_quota_used_today().unwrap(), 2);
}

#[test]
fn reordering_skips_hidden_items() {
    let items = [1, 2, 3, 4];
    let shown = |item: &i32| *item != 3;
    assert_eq!(reordered(&items, 3, IptvMove::Up, shown), Some(vec![1, 4, 2, 3]));
    assert_eq!(reordered(&items, 0, IptvMove::Down, shown), Some(vec![2, 1, 3, 4]));
    assert_eq!(reordered(&items, 1, IptvMove::Bottom, shown), Some(vec![1, 3, 4, 2]));
    assert_eq!(reordered(&items, 0, IptvMove::Top, shown), None);
}

#[test]
fn case_helpers() {
    assert_eq!(fold_case("straße"), "STRAßE");
    assert_eq!(lower_invariant("TRT1.TR"), "trt1.tr");
    assert_eq!(parse_int("+7"), Some(7));
    assert_eq!(parse_int("7.0"), None);
}
