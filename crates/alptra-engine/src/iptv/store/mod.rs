//! Internet channels, their guide and source playlists in their own database, `iptv.db`, beside the native
//! `dtv.db`. Nothing from the internet goes into the satellite list; its numbers and TKGS rules stay untouched.

mod arrange;
mod channels;
mod events;
mod guide;
mod media;
mod vod;

#[cfg(test)]
mod tests;

use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::Result;
use chrono::{DateTime, TimeDelta, Utc};
use rusqlite::types::ValueRef;
use rusqlite::{named_params, Connection, OpenFlags, OptionalExtension, Row, Transaction, TransactionBehavior};

use super::models::{IptvSource, IptvSourceKind};
use crate::data_folder;

pub use arrange::reordered;
pub use channels::{GuideTarget, ManualChannelEntry};
pub use events::{
    on_setting_written, on_synced_data_changed, quiet_synced_changes, set_quiet_synced_changes, StoreListenerGuard,
};
pub use guide::GuideWriter;
pub use media::{MovieChannelItem, MovieChannelItemInput, MovieChannelState, YoutubeChannelState};
pub use vod::{ChannelMark, GroupMark, OmdbCacheEntry, Profile, TmdbCacheEntry, VodProgressEntry};

/// Settings the window and the libraries both read.
pub struct IptvKeys;

impl IptvKeys {
    /// The country whose variants the mixed list prefers; empty for automatic.
    pub const PREFERRED_COUNTRY: &'static str = "preferred_country";
    /// What automatic came to, written as the mixed list is put together.
    pub const GUESSED_COUNTRY: &'static str = "guessed_country";
    /// What the application is used for: 1 the satellite, 2 internet channels, 3 both; absent until the setup has said.
    pub const USAGE: &'static str = "usage";
    /// The version whose tour was last seen; empty before the first run of all.
    pub const TOUR_SEEN: &'static str = "tour_seen";
    /// How long each satellite service must be held before it is played, for those that send their picture
    /// further ahead of their sound than the usual wait covers: "<service>=<milliseconds>", separated by semicolons.
    pub const SOUND_LEAD: &'static str = "sound_lead";
}

/// How long a finished programme is kept, as the satellite guide keeps it.
pub const KEEP_ENDED: TimeDelta = TimeDelta::hours(6);

/// How far ahead the guide is kept. Providers send a fortnight; nobody browses that far.
pub const KEEP_AHEAD: TimeDelta = TimeDelta::days(8);

/// The group a manual channel is in when it was given none, and the name of their source.
pub const DEFAULT_MANUAL_GROUP: &str = MANUAL_SOURCE_NAME;
const MANUAL_SOURCE_NAME: &str = "Manual channels";

/// The guide key of a playlist channel, and the prefix that tells one.
pub const YOUTUBE_GUIDE_PREFIX: &str = "youtube:";

/// The guide key of a movie channel, and the prefix that tells one.
pub const MOVIE_CHANNEL_GUIDE_PREFIX: &str = "movies:";

/// The profile that always exists.
pub const DEFAULT_PROFILE: &str = "default";

/// The profile this computer is on: its own setting, never synced.
pub const ACTIVE_PROFILE_KEY: &str = "active_profile";

// Where a film or a series' episode was left, so the catalogue's home screen can offer to pick it up.
// One row per film and one per series, kept for each profile, the time in milliseconds.
const VOD_PROGRESS_COLUMNS: &str = "
    profile TEXT NOT NULL DEFAULT 'default',
    kind TEXT NOT NULL,
    source_id INTEGER NOT NULL,
    item_id TEXT NOT NULL,
    episode_id TEXT NOT NULL DEFAULT '',
    stream_url TEXT NOT NULL,
    title TEXT NOT NULL,
    subtitle TEXT NOT NULL DEFAULT '',
    poster_url TEXT NOT NULL DEFAULT '',
    position_seconds REAL NOT NULL,
    duration_seconds REAL NOT NULL,
    updated_ms INTEGER NOT NULL,
    season INTEGER NOT NULL DEFAULT 0,
    episode_number INTEGER NOT NULL DEFAULT 0,
    finished INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (profile, kind, source_id, item_id)
    ";

const SCHEMA: &str = "
    CREATE TABLE IF NOT EXISTS source (
        id INTEGER PRIMARY KEY AUTOINCREMENT,
        kind INTEGER NOT NULL,
        name TEXT NOT NULL,
        url TEXT NOT NULL,
        username TEXT NOT NULL DEFAULT '',
        password TEXT NOT NULL DEFAULT '',
        epg_url TEXT NOT NULL DEFAULT '',
        single_connection INTEGER NOT NULL DEFAULT 1,
        position INTEGER NOT NULL DEFAULT 0,
        updated_utc INTEGER,
        last_error TEXT NOT NULL DEFAULT '');

    CREATE TABLE IF NOT EXISTS channel (
        id INTEGER PRIMARY KEY AUTOINCREMENT,
        source_id INTEGER NOT NULL REFERENCES source(id) ON DELETE CASCADE,
        position INTEGER NOT NULL,
        name TEXT NOT NULL,
        group_title TEXT NOT NULL,
        logo_url TEXT NOT NULL,
        stream_url TEXT NOT NULL,
        tvg_id TEXT NOT NULL,
        tvg_name TEXT NOT NULL,
        epg_key TEXT NOT NULL,
        radio INTEGER NOT NULL,
        user_agent TEXT NOT NULL,
        referrer TEXT NOT NULL,
        languages TEXT NOT NULL DEFAULT '',
        catchup_mode TEXT NOT NULL DEFAULT '',
        catchup_source TEXT NOT NULL DEFAULT '',
        catchup_days INTEGER NOT NULL DEFAULT 0,
        catchup_seconds INTEGER NOT NULL DEFAULT 0,
        catchup_start_unix INTEGER NOT NULL DEFAULT 0);
    CREATE INDEX IF NOT EXISTS channel_by_source ON channel(source_id, position);

    CREATE TABLE IF NOT EXISTS favourite (
        source_id INTEGER NOT NULL REFERENCES source(id) ON DELETE CASCADE,
        channel_name TEXT NOT NULL,
        PRIMARY KEY (source_id, channel_name));

    CREATE TABLE IF NOT EXISTS programme (
        source_id INTEGER NOT NULL REFERENCES source(id) ON DELETE CASCADE,
        epg_key TEXT NOT NULL,
        start_utc INTEGER NOT NULL,
        stop_utc INTEGER NOT NULL,
        title TEXT NOT NULL,
        description TEXT NOT NULL,
        PRIMARY KEY (source_id, epg_key, start_utc));
    CREATE INDEX IF NOT EXISTS programme_by_start ON programme(start_utc);

    CREATE TABLE IF NOT EXISTS setting (
        key TEXT PRIMARY KEY,
        value TEXT NOT NULL);

    -- How the user arranged the list. Apart from the channels, which a
    -- refresh writes again, and keyed like the favourites: by source and
    -- group title or channel name. A null position keeps the playlist's own
    -- place, after every placed one.
    CREATE TABLE IF NOT EXISTS group_pref (
        source_id INTEGER NOT NULL REFERENCES source(id) ON DELETE CASCADE,
        group_title TEXT NOT NULL,
        position INTEGER,
        hidden INTEGER NOT NULL DEFAULT 0,
        PRIMARY KEY (source_id, group_title));

    CREATE TABLE IF NOT EXISTS channel_pref (
        source_id INTEGER NOT NULL REFERENCES source(id) ON DELETE CASCADE,
        channel_name TEXT NOT NULL,
        position INTEGER,
        hidden INTEGER NOT NULL DEFAULT 0,
        PRIMARY KEY (source_id, channel_name));

    -- The internet source the user chose for a satellite channel in the
    -- mixed list, where the automatic one is not wanted. The channel is
    -- the window's key for it (\"sat:<satellite>:<service>\"); an empty
    -- name is none at all.
    CREATE TABLE IF NOT EXISTS backup_pref (
        channel_key TEXT PRIMARY KEY,
        source_id INTEGER NOT NULL,
        channel_name TEXT NOT NULL);

    -- Lists of the user's own. A channel is kept by the window's key for it
    -- (\"sat:<satellite>:<service>\", \"iptv:<source>:<name>\"), so a list holds
    -- satellite and internet channels alike, and a channel a playlist drops
    -- for a while is still in its list when it comes back.
    CREATE TABLE IF NOT EXISTS custom_list (
        id INTEGER PRIMARY KEY AUTOINCREMENT,
        name TEXT NOT NULL,
        position INTEGER NOT NULL DEFAULT 0);

    CREATE TABLE IF NOT EXISTS custom_list_item (
        list_id INTEGER NOT NULL,
        channel_key TEXT NOT NULL,
        position INTEGER NOT NULL,
        PRIMARY KEY (list_id, channel_key));

    -- The channel manager's filters, kept by name as JSON.
    CREATE TABLE IF NOT EXISTS saved_filter (
        name TEXT PRIMARY KEY,
        query TEXT NOT NULL,
        saved_utc INTEGER NOT NULL);

    -- The IPTV list in an order of the user's own, across groups and
    -- playlists: once a channel is moved past its group, every channel is
    -- given its place here, and one a playlist adds later comes after them.
    CREATE TABLE IF NOT EXISTS list_order (
        source_id INTEGER NOT NULL REFERENCES source(id) ON DELETE CASCADE,
        channel_name TEXT NOT NULL,
        position INTEGER NOT NULL,
        PRIMARY KEY (source_id, channel_name));

    -- The mixed list as the user arranged it: a number for each channel,
    -- by the window's key for it. Empty while it is put together by itself.
    CREATE TABLE IF NOT EXISTS mixed_place (
        channel_key TEXT PRIMARY KEY,
        number INTEGER NOT NULL);

    -- YouTube playlists played as channels. epoch_utc is when the channel
    -- was added: its schedule runs from then, round and round the videos,
    -- and a daily reading of the playlist keeps it.
    CREATE TABLE IF NOT EXISTS youtube_playlist (
        playlist_id TEXT PRIMARY KEY,
        title TEXT NOT NULL,
        epoch_utc INTEGER NOT NULL,
        refreshed_utc INTEGER NOT NULL);

    CREATE TABLE IF NOT EXISTS youtube_video (
        playlist_id TEXT NOT NULL,
        position INTEGER NOT NULL,
        video_id TEXT NOT NULL,
        title TEXT NOT NULL,
        seconds INTEGER NOT NULL,
        PRIMARY KEY (playlist_id, position));

    -- Videos of a playlist channel left out of it by the viewer. Kept by
    -- video, apart from the videos, which a daily reading rewrites.
    CREATE TABLE IF NOT EXISTS youtube_hidden (
        playlist_id TEXT NOT NULL,
        video_id TEXT NOT NULL,
        PRIMARY KEY (playlist_id, video_id));

    -- The people watching (docs/sync.md 3.2): \"default\" and any added.
    -- Which one this computer is on is a setting, never synced.
    CREATE TABLE IF NOT EXISTS profile (
        id TEXT PRIMARY KEY,
        name TEXT NOT NULL,
        color INTEGER NOT NULL DEFAULT 0);

    -- A themoviedb.org match for a film or series' name, kept a while
    -- so the same name is not looked up again every time the catalogue
    -- is read. overview and genres are kept for filtering later, not
    -- read anywhere yet.
    CREATE TABLE IF NOT EXISTS tmdb_cache (
        kind TEXT NOT NULL,
        title_key TEXT NOT NULL,
        rating REAL NOT NULL,
        backdrop_url TEXT NOT NULL,
        overview TEXT NOT NULL DEFAULT '',
        genres TEXT NOT NULL DEFAULT '',
        cached_utc INTEGER NOT NULL,
        PRIMARY KEY (kind, title_key));

    -- omdbapi.com's own match, asked only where TMDB had none: a second
    -- opinion, not a first one, and the daily count omdb_quota tracks is
    -- why -- OMDb's free key allows a thousand lookups a day.
    CREATE TABLE IF NOT EXISTS omdb_cache (
        kind TEXT NOT NULL,
        title_key TEXT NOT NULL,
        rating REAL NOT NULL,
        imdb_id TEXT NOT NULL DEFAULT '',
        genres TEXT NOT NULL DEFAULT '',
        cached_utc INTEGER NOT NULL,
        PRIMARY KEY (kind, title_key));

    CREATE TABLE IF NOT EXISTS omdb_quota (
        day TEXT PRIMARY KEY,
        used INTEGER NOT NULL);

    -- A user's own films, played as a channel: like youtube_playlist,
    -- but curated by hand rather than read from an outside source, so
    -- there is no daily re-read and no separate \"hidden\" table --
    -- taking a film out of the channel is simply removing its row.
    CREATE TABLE IF NOT EXISTS movie_channel (
        channel_id TEXT PRIMARY KEY,
        title TEXT NOT NULL,
        epoch_utc INTEGER NOT NULL,
        mode INTEGER NOT NULL DEFAULT 0,
        resume_item TEXT NOT NULL DEFAULT '',
        resume_offset REAL NOT NULL DEFAULT 0);

    -- item_id is generated, not the film's own id: the same film can
    -- sit in a channel more than once, and the schedule needs to tell
    -- those occurrences apart. source_id and movie_id rebuild the
    -- stream address from the account's current credentials at play
    -- time, rather than trusting a URL saved once, which a changed
    -- password would quietly break.
    CREATE TABLE IF NOT EXISTS movie_channel_item (
        channel_id TEXT NOT NULL,
        position INTEGER NOT NULL,
        item_id TEXT NOT NULL,
        source_id INTEGER NOT NULL,
        movie_id TEXT NOT NULL,
        extension TEXT NOT NULL,
        content_kind TEXT NOT NULL DEFAULT 'movie',
        title TEXT NOT NULL,
        poster_url TEXT NOT NULL DEFAULT '',
        seconds INTEGER NOT NULL DEFAULT 0,
        PRIMARY KEY (channel_id, position));
    ";

pub struct IptvStore {
    connection: Connection,
}

impl IptvStore {
    /// `iptv.db` beside the channel database, in the one folder everything is kept in.
    pub fn default_path() -> PathBuf {
        data_folder::root().join("iptv.db")
    }

    /// Opens the store, creating the file and its tables where they are missing.
    pub fn open(path: Option<&Path>) -> Result<Self> {
        let file = path.map(Path::to_path_buf).unwrap_or_else(Self::default_path);
        if let Some(folder) = file.parent().filter(|folder| !folder.as_os_str().is_empty()) {
            fs::create_dir_all(folder)?;
        }
        let flags = OpenFlags::SQLITE_OPEN_READ_WRITE
            | OpenFlags::SQLITE_OPEN_CREATE
            | OpenFlags::SQLITE_OPEN_NO_MUTEX
            | OpenFlags::SQLITE_OPEN_PRIVATE_CACHE;
        let connection = Connection::open_with_flags(&file, flags)?;
        // A refresh writes the guide in one transaction; the interface reads meanwhile.
        connection.busy_timeout(Duration::from_secs(30))?;
        connection.execute_batch("PRAGMA foreign_keys = 1;")?;
        let store = Self { connection };
        store.create_tables()?;
        Ok(store)
    }

    pub fn connection(&self) -> &Connection {
        &self.connection
    }

    fn create_tables(&self) -> Result<()> {
        let connection = &self.connection;
        connection.query_row("PRAGMA journal_mode = WAL", [], |_| Ok(()))?;
        connection.execute_batch(SCHEMA)?;
        connection.execute_batch(&format!("CREATE TABLE IF NOT EXISTS vod_progress ({VOD_PROGRESS_COLUMNS})"))?;

        // Film and series categories put away from the catalogue:
        // kind is "movie" or "series", category the panel's own name for it.
        connection.execute_batch(
            "CREATE TABLE IF NOT EXISTS vod_category_pref (
                source_id INTEGER NOT NULL REFERENCES source(id) ON DELETE CASCADE,
                kind TEXT NOT NULL,
                category TEXT NOT NULL,
                PRIMARY KEY (source_id, kind, category))",
        )?;

        // Columns added after tmdb_cache was created.
        self.add_column("tmdb_cache", "overview", "TEXT NOT NULL DEFAULT ''")?;
        self.add_column("tmdb_cache", "genres", "TEXT NOT NULL DEFAULT ''")?;

        // Stream limits are per provider account; existing databases copy the old global setting once.
        if !self.has_column("source", "single_connection")? {
            let inherited = i32::from(self.get_int("serial_vod_switching", 1)? != 0);
            connection.execute("ALTER TABLE source ADD COLUMN single_connection INTEGER NOT NULL DEFAULT 1", [])?;
            connection
                .execute("UPDATE source SET single_connection = $single", named_params! {"$single": inherited})?;
        }

        // Series episodes use the /series path rather than /movie; old channels remain films.
        self.add_column("movie_channel_item", "content_kind", "TEXT NOT NULL DEFAULT 'movie'")?;

        // The TMDB locale the overview was fetched in ('' for English).
        self.add_column("tmdb_cache", "language", "TEXT NOT NULL DEFAULT ''")?;

        // Columns added after their tables were created.
        self.add_column("youtube_playlist", "mode", "INTEGER NOT NULL DEFAULT 0")?;
        self.add_column("youtube_playlist", "resume_video", "TEXT NOT NULL DEFAULT ''")?;
        self.add_column("youtube_playlist", "resume_offset", "REAL NOT NULL DEFAULT 0")?;
        self.add_column("youtube_playlist", "sponsorblock", "TEXT NOT NULL DEFAULT ''")?;
        // The order the phone plays a playlist in, kept so it goes back as it came.
        self.add_column("youtube_playlist", "play_order", "INTEGER NOT NULL DEFAULT 0")?;

        // A name of the user's own, and whether the stream turned out to be radio (null until played).
        self.add_column("channel_pref", "alias", "TEXT NOT NULL DEFAULT ''")?;
        self.add_column("channel_pref", "radio", "INTEGER")?;
        self.add_column("channel", "languages", "TEXT NOT NULL DEFAULT ''")?;

        // What a provider keeps of a channel, for going back over it.
        if !self.has_column("channel", "catchup_mode")? {
            connection.execute("ALTER TABLE channel ADD COLUMN catchup_mode TEXT NOT NULL DEFAULT ''", [])?;
            connection.execute("ALTER TABLE channel ADD COLUMN catchup_source TEXT NOT NULL DEFAULT ''", [])?;
            connection.execute("ALTER TABLE channel ADD COLUMN catchup_days INTEGER NOT NULL DEFAULT 0", [])?;
        }
        self.add_column("channel", "catchup_seconds", "INTEGER NOT NULL DEFAULT 0")?;
        self.add_column("channel", "catchup_start_unix", "INTEGER NOT NULL DEFAULT 0")?;

        // Continue watching is per profile, in milliseconds. SQLite cannot alter the key, so the table is rebuilt:
        // existing rows go to the default profile and series titles lose their trailing episode label.
        if !self.has_column("vod_progress", "profile")? {
            let transaction = self.begin()?;
            transaction.execute_batch(&format!("CREATE TABLE vod_progress_new ({VOD_PROGRESS_COLUMNS})"))?;
            transaction.execute(
                "INSERT INTO vod_progress_new (profile, kind, source_id, item_id, episode_id, stream_url, title, subtitle,
                                               poster_url, position_seconds, duration_seconds, updated_ms)
                 SELECT 'default', kind, source_id, item_id, episode_id, stream_url,
                        CASE WHEN kind = 'series' AND subtitle <> ''
                                  AND substr(title, -length(subtitle) - 3) = ' · ' || subtitle
                             THEN substr(title, 1, length(title) - length(subtitle) - 3) ELSE title END,
                        subtitle, poster_url, position_seconds, duration_seconds, updated_utc * 1000
                 FROM vod_progress",
                [],
            )?;
            transaction.execute("DROP TABLE vod_progress", [])?;
            transaction.execute("ALTER TABLE vod_progress_new RENAME TO vod_progress", [])?;
            transaction.commit()?;
        }
        Ok(())
    }

    fn add_column(&self, table: &str, column: &str, definition: &str) -> Result<()> {
        if !self.has_column(table, column)? {
            self.connection.execute(&format!("ALTER TABLE {table} ADD COLUMN {column} {definition}"), [])?;
        }
        Ok(())
    }

    fn has_column(&self, table: &str, column: &str) -> Result<bool> {
        let count: i64 = self.connection.query_row(
            &format!("SELECT COUNT(*) FROM pragma_table_info('{table}') WHERE name = $column"),
            named_params! {"$column": column},
            |row| row.get(0),
        )?;
        Ok(count > 0)
    }

    /// A write transaction taken at once, as the other application takes its own.
    fn begin(&self) -> rusqlite::Result<Transaction<'_>> {
        Transaction::new_unchecked(&self.connection, TransactionBehavior::Immediate)
    }

    // --- sources ---

    pub fn sources(&self) -> Result<Vec<IptvSource>> {
        let mut statement = self.connection.prepare(
            "SELECT s.id, s.kind, s.name, s.url, s.username, s.password, s.epg_url, s.single_connection, s.updated_utc,
                    s.last_error,
                    (SELECT COUNT(*) FROM channel c WHERE c.source_id = s.id),
                    (SELECT COUNT(*) FROM programme p WHERE p.source_id = s.id)
             FROM source s
             ORDER BY s.position, s.id",
        )?;
        let sources = statement.query_map([], |row| {
            let updated: Option<i64> = row.get(8)?;
            Ok(IptvSource {
                id: row.get(0)?,
                kind: IptvSourceKind::from_i64(row.get(1)?),
                name: text(row, 2)?,
                url: text(row, 3)?,
                username: text(row, 4)?,
                password: text(row, 5)?,
                epg_url: text(row, 6)?,
                updated_utc: updated.map(from_unix),
                last_error: text(row, 9)?,
                channels: row.get(10)?,
                programmes: row.get(11)?,
                single_connection: row.get::<_, i32>(7)? != 0,
            })
        })?;
        Ok(sources.collect::<rusqlite::Result<_>>()?)
    }

    pub fn source(&self, id: i64) -> Result<Option<IptvSource>> {
        Ok(self.sources()?.into_iter().find(|source| source.id == id))
    }

    pub fn add_source(&self, source: &IptvSource) -> Result<i64> {
        self.connection.execute(
            "INSERT INTO source (kind, name, url, username, password, epg_url, single_connection, position)
             VALUES ($kind, $name, $url, $username, $password, $epg, $single,
                     (SELECT COALESCE(MAX(position), 0) + 1 FROM source))",
            named_params! {
                "$kind": source.kind as i32,
                "$name": source.name,
                "$url": source.url,
                "$username": source.username,
                "$password": source.password,
                "$epg": source.epg_url,
                "$single": i32::from(source.single_connection),
            },
        )?;
        let id = self.connection.last_insert_rowid();
        events::synced_change();
        Ok(id)
    }

    /// What the user can change about a source. Its channels stay until the next refresh.
    pub fn update_source(&self, source: &IptvSource) -> Result<()> {
        self.connection.execute(
            "UPDATE source SET kind = $kind, name = $name, url = $url, username = $username,
                               password = $password, epg_url = $epg, single_connection = $single
             WHERE id = $id",
            named_params! {
                "$kind": source.kind as i32,
                "$name": source.name,
                "$url": source.url,
                "$username": source.username,
                "$password": source.password,
                "$epg": source.epg_url,
                "$single": i32::from(source.single_connection),
                "$id": source.id,
            },
        )?;
        events::synced_change();
        Ok(())
    }

    /// A source goes with its channels, favourites and guide.
    pub fn delete_source(&self, id: i64) -> Result<()> {
        let transaction = self.begin()?;
        for table in [
            "programme",
            "favourite",
            "channel_pref",
            "group_pref",
            "backup_pref",
            "list_order",
            "vod_category_pref",
            "channel",
        ] {
            transaction.execute(&format!("DELETE FROM {table} WHERE source_id = $id"), named_params! {"$id": id})?;
        }
        transaction.execute("DELETE FROM source WHERE id = $id", named_params! {"$id": id})?;
        transaction.commit()?;
        events::synced_change();
        Ok(())
    }

    /// Records how a refresh ended. A failed one keeps the time of the last that worked.
    pub fn mark_refreshed(&self, id: i64, updated_utc: Option<DateTime<Utc>>, error: &str) -> Result<()> {
        match updated_utc {
            None => self.connection.execute(
                "UPDATE source SET last_error = $error WHERE id = $id",
                named_params! {"$id": id, "$error": error},
            )?,
            Some(updated) => self.connection.execute(
                "UPDATE source SET last_error = $error, updated_utc = $updated WHERE id = $id",
                named_params! {"$id": id, "$error": error, "$updated": updated.timestamp()},
            )?,
        };
        Ok(())
    }

    // --- preferences ---

    pub fn get_int(&self, key: &str, fallback: i32) -> Result<i32> {
        Ok(self.setting(key)?.and_then(|text| parse_int(&text)).unwrap_or(fallback))
    }

    pub fn get_text(&self, key: &str, fallback: &str) -> Result<String> {
        Ok(self.setting(key)?.unwrap_or_else(|| fallback.to_owned()))
    }

    /// A stored value that is text; any other kind counts as none, as there.
    fn setting(&self, key: &str) -> Result<Option<String>> {
        let value = self
            .connection
            .query_row("SELECT value FROM setting WHERE key = $key", named_params! {"$key": key}, |row| {
                Ok(match row.get_ref(0)? {
                    ValueRef::Text(bytes) => Some(String::from_utf8_lossy(bytes).into_owned()),
                    _ => None,
                })
            })
            .optional()?;
        Ok(value.flatten())
    }

    pub fn set_text(&self, key: &str, value: &str) -> Result<()> {
        self.connection.execute(
            "INSERT INTO setting (key, value) VALUES ($key, $value) ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            named_params! {"$key": key, "$value": value},
        )?;
        events::setting_written(key);
        Ok(())
    }

    pub fn set_int(&self, key: &str, value: i32) -> Result<()> {
        self.set_text(key, &value.to_string())
    }

    /// Back to the default: the setting is no longer stored.
    pub fn delete_setting(&self, key: &str) -> Result<()> {
        self.connection.execute("DELETE FROM setting WHERE key = $key", named_params! {"$key": key})?;
        events::setting_written(key);
        Ok(())
    }
}

/// A text column as stored; bytes that are not UTF-8 are read as near as they can be, not refused.
fn text(row: &Row, index: usize) -> rusqlite::Result<String> {
    Ok(match row.get_ref(index)? {
        ValueRef::Null => String::new(),
        ValueRef::Text(bytes) | ValueRef::Blob(bytes) => String::from_utf8_lossy(bytes).into_owned(),
        ValueRef::Integer(value) => value.to_string(),
        ValueRef::Real(value) => value.to_string(),
    })
}

fn from_unix(seconds: i64) -> DateTime<Utc> {
    DateTime::from_timestamp(seconds, 0).unwrap_or_default()
}

/// A whole number as the other application parses one: optional sign, blanks around it.
fn parse_int(text: &str) -> Option<i32> {
    text.trim_matches(|c: char| matches!(c, '\u{9}'..='\u{d}' | ' ')).parse().ok()
}

/// One character at a time, without the expansions full case mapping makes.
fn fold_case(text: &str) -> String {
    text.chars().map(|c| single(c.to_uppercase()).unwrap_or(c)).collect()
}

fn lower_invariant(text: &str) -> String {
    text.chars().map(|c| c.to_lowercase().next().unwrap_or(c)).collect()
}

fn single(mut chars: impl Iterator<Item = char>) -> Option<char> {
    let first = chars.next()?;
    chars.next().is_none().then_some(first)
}
