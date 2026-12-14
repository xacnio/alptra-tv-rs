//! Films and series: where each profile left them, the profiles, and the rating lookups kept a while.

use anyhow::Result;
use chrono::Utc;
use rusqlite::{named_params, OptionalExtension};

use super::{events, text, IptvStore, ACTIVE_PROFILE_KEY, DEFAULT_PROFILE};

/// Where a film or series episode was left (a series' entry is its last watched episode). `updated_ms` is Unix ms;
/// `season`/`episode_number` are 0 for a film; `stream_url` is empty for another device's entry (looked up on play).
#[derive(Clone, Debug, PartialEq)]
pub struct VodProgressEntry {
    pub kind: String,
    pub source_id: i64,
    pub item_id: String,
    pub episode_id: String,
    pub stream_url: String,
    pub title: String,
    pub subtitle: String,
    pub poster_url: String,
    pub position_seconds: f64,
    pub duration_seconds: f64,
    pub updated_ms: i64,
    pub profile: String,
    pub season: i32,
    pub episode_number: i32,
    pub finished: bool,
}

/// A group as sync carries it: source, title, hidden, and its place (none for the playlist's own order).
pub type GroupMark = (i64, String, bool, Option<i32>);

/// A channel as sync carries it: source, name, hidden, the user's name for it, and its place in its group.
pub type ChannelMark = (i64, String, bool, String, Option<i32>);

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Profile {
    pub id: String,
    pub name: String,
    pub color: i32,
}

/// A themoviedb.org match kept a while. Rating 0 with no backdrop is a cached miss, so it is not retried each time.
/// `language` is the overview's locale ('' for English).
#[derive(Clone, Debug, PartialEq)]
pub struct TmdbCacheEntry {
    pub kind: String,
    pub title_key: String,
    pub rating: f64,
    pub backdrop_url: String,
    pub overview: String,
    pub genres: String,
    pub language: String,
    pub cached_utc: i64,
}

/// An omdbapi.com match kept a while, the second opinion asked only where TMDB had none.
/// Rating 0 means asked and nothing found, retried only once the cache goes stale.
#[derive(Clone, Debug, PartialEq)]
pub struct OmdbCacheEntry {
    pub kind: String,
    pub title_key: String,
    pub rating: f64,
    pub imdb_id: String,
    pub genres: String,
    pub cached_utc: i64,
}

impl IptvStore {
    // --- continue watching ---

    pub fn save_vod_progress(&self, entry: &VodProgressEntry) -> Result<()> {
        self.connection.execute(
            "INSERT INTO vod_progress (profile, kind, source_id, item_id, episode_id, stream_url, title, subtitle,
                                       poster_url, position_seconds, duration_seconds, updated_ms, season,
                                       episode_number, finished)
             VALUES ($profile, $kind, $source, $item, $episode, $url, $title, $subtitle, $poster,
                     $position, $duration, $updated, $season, $number, $finished)
             ON CONFLICT(profile, kind, source_id, item_id) DO UPDATE SET
                 episode_id = excluded.episode_id, stream_url = excluded.stream_url, title = excluded.title,
                 subtitle = excluded.subtitle, poster_url = excluded.poster_url,
                 position_seconds = excluded.position_seconds, duration_seconds = excluded.duration_seconds,
                 updated_ms = excluded.updated_ms, season = excluded.season,
                 episode_number = excluded.episode_number, finished = excluded.finished",
            named_params! {
                "$profile": entry.profile,
                "$kind": entry.kind,
                "$source": entry.source_id,
                "$item": entry.item_id,
                "$episode": entry.episode_id,
                "$url": entry.stream_url,
                "$title": entry.title,
                "$subtitle": entry.subtitle,
                "$poster": entry.poster_url,
                "$position": entry.position_seconds,
                "$duration": entry.duration_seconds,
                "$updated": entry.updated_ms,
                "$season": entry.season,
                "$number": entry.episode_number,
                "$finished": i32::from(entry.finished),
            },
        )?;
        events::synced_change();
        Ok(())
    }

    pub fn remove_vod_progress(&self, profile: &str, kind: &str, source_id: i64, item_id: &str) -> Result<()> {
        self.connection.execute(
            "DELETE FROM vod_progress
             WHERE profile = $profile AND kind = $kind AND source_id = $source AND item_id = $item",
            named_params! {"$profile": profile, "$kind": kind, "$source": source_id, "$item": item_id},
        )?;
        events::synced_change();
        Ok(())
    }

    /// Everything left part-way through by one profile, or by every profile for none, most recent first.
    pub fn vod_progress_list(&self, profile: Option<&str>) -> Result<Vec<VodProgressEntry>> {
        let mut statement = self.connection.prepare(
            "SELECT kind, source_id, item_id, episode_id, stream_url, title, subtitle, poster_url, position_seconds,
                    duration_seconds, updated_ms, profile, season, episode_number, finished
             FROM vod_progress WHERE $profile IS NULL OR profile = $profile ORDER BY updated_ms DESC",
        )?;
        let rows = statement.query_map(named_params! {"$profile": profile}, |row| {
            Ok(VodProgressEntry {
                kind: text(row, 0)?,
                source_id: row.get(1)?,
                item_id: text(row, 2)?,
                episode_id: text(row, 3)?,
                stream_url: text(row, 4)?,
                title: text(row, 5)?,
                subtitle: text(row, 6)?,
                poster_url: text(row, 7)?,
                position_seconds: row.get(8)?,
                duration_seconds: row.get(9)?,
                updated_ms: row.get(10)?,
                profile: text(row, 11)?,
                season: row.get(12)?,
                episode_number: row.get(13)?,
                finished: row.get::<_, i32>(14)? != 0,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    // --- profiles ---

    /// Every profile, the default one first.
    pub fn profiles(&self) -> Result<Vec<Profile>> {
        let mut statement = self
            .connection
            .prepare("SELECT id, name, color FROM profile ORDER BY id <> 'default', name COLLATE NOCASE, id")?;
        let rows = statement
            .query_map([], |row| Ok(Profile { id: text(row, 0)?, name: text(row, 1)?, color: row.get(2)? }))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Makes the default profile where it is missing, under the name given; one already there keeps its own.
    pub fn ensure_default_profile(&self, name: &str) -> Result<()> {
        self.connection.execute(
            "INSERT OR IGNORE INTO profile (id, name, color) VALUES ('default', $name, 0)",
            named_params! {"$name": name},
        )?;
        Ok(())
    }

    pub fn save_profile(&self, profile: &Profile) -> Result<()> {
        self.connection.execute(
            "INSERT INTO profile (id, name, color) VALUES ($id, $name, $color)
             ON CONFLICT(id) DO UPDATE SET name = excluded.name, color = excluded.color",
            named_params! {"$id": profile.id, "$name": profile.name, "$color": profile.color.clamp(0, 7)},
        )?;
        events::synced_change();
        Ok(())
    }

    /// A profile goes with where it left everything. The default one stays.
    pub fn delete_profile(&self, id: &str) -> Result<()> {
        if id == DEFAULT_PROFILE {
            return Ok(());
        }
        let transaction = self.begin()?;
        transaction.execute("DELETE FROM vod_progress WHERE profile = $id", named_params! {"$id": id})?;
        transaction.execute("DELETE FROM profile WHERE id = $id", named_params! {"$id": id})?;
        transaction.commit()?;
        events::synced_change();
        Ok(())
    }

    /// The profile this computer is on; the default one where the chosen one is gone.
    pub fn active_profile(&self) -> Result<String> {
        let id = self.get_text(ACTIVE_PROFILE_KEY, DEFAULT_PROFILE)?;
        if id == DEFAULT_PROFILE {
            return Ok(id);
        }
        let exists = self
            .connection
            .query_row("SELECT 1 FROM profile WHERE id = $id", named_params! {"$id": id}, |_| Ok(()))
            .optional()?
            .is_some();
        Ok(if exists { id } else { DEFAULT_PROFILE.to_owned() })
    }

    // --- TMDB cache ---

    pub fn save_tmdb_cache(&self, entry: &TmdbCacheEntry) -> Result<()> {
        self.connection.execute(
            "INSERT INTO tmdb_cache (kind, title_key, rating, backdrop_url, overview, genres, language, cached_utc)
             VALUES ($kind, $key, $rating, $backdrop, $overview, $genres, $language, $cached)
             ON CONFLICT(kind, title_key) DO UPDATE SET
                 rating = excluded.rating, backdrop_url = excluded.backdrop_url,
                 overview = excluded.overview, genres = excluded.genres, language = excluded.language,
                 cached_utc = excluded.cached_utc",
            named_params! {
                "$kind": entry.kind,
                "$key": entry.title_key,
                "$rating": entry.rating,
                "$backdrop": entry.backdrop_url,
                "$overview": entry.overview,
                "$genres": entry.genres,
                "$language": entry.language,
                "$cached": entry.cached_utc,
            },
        )?;
        Ok(())
    }

    pub fn tmdb_cache(&self, kind: &str, title_key: &str) -> Result<Option<TmdbCacheEntry>> {
        Ok(self
            .connection
            .query_row(
                "SELECT rating, backdrop_url, overview, genres, language, cached_utc
                 FROM tmdb_cache WHERE kind = $kind AND title_key = $key",
                named_params! {"$kind": kind, "$key": title_key},
                |row| {
                    Ok(TmdbCacheEntry {
                        kind: kind.to_owned(),
                        title_key: title_key.to_owned(),
                        rating: row.get(0)?,
                        backdrop_url: text(row, 1)?,
                        overview: text(row, 2)?,
                        genres: text(row, 3)?,
                        language: text(row, 4)?,
                        cached_utc: row.get(5)?,
                    })
                },
            )
            .optional()?)
    }

    /// A kind's whole cache in one read, for ordering the catalogue.
    pub fn tmdb_cache_list(&self, kind: &str) -> Result<Vec<TmdbCacheEntry>> {
        let mut statement = self.connection.prepare(
            "SELECT title_key, rating, backdrop_url, overview, genres, language, cached_utc
             FROM tmdb_cache WHERE kind = $kind",
        )?;
        let rows = statement.query_map(named_params! {"$kind": kind}, |row| {
            Ok(TmdbCacheEntry {
                kind: kind.to_owned(),
                title_key: text(row, 0)?,
                rating: row.get(1)?,
                backdrop_url: text(row, 2)?,
                overview: text(row, 3)?,
                genres: text(row, 4)?,
                language: text(row, 5)?,
                cached_utc: row.get(6)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    // --- OMDb cache ---

    pub fn save_omdb_cache(&self, entry: &OmdbCacheEntry) -> Result<()> {
        self.connection.execute(
            "INSERT INTO omdb_cache (kind, title_key, rating, imdb_id, genres, cached_utc)
             VALUES ($kind, $key, $rating, $imdb, $genres, $cached)
             ON CONFLICT(kind, title_key) DO UPDATE SET
                 rating = excluded.rating, imdb_id = excluded.imdb_id, genres = excluded.genres,
                 cached_utc = excluded.cached_utc",
            named_params! {
                "$kind": entry.kind,
                "$key": entry.title_key,
                "$rating": entry.rating,
                "$imdb": entry.imdb_id,
                "$genres": entry.genres,
                "$cached": entry.cached_utc,
            },
        )?;
        Ok(())
    }

    /// A kind's whole OMDb cache in one read, the same shape as the TMDB one.
    pub fn omdb_cache_list(&self, kind: &str) -> Result<Vec<OmdbCacheEntry>> {
        let mut statement = self
            .connection
            .prepare("SELECT title_key, rating, imdb_id, genres, cached_utc FROM omdb_cache WHERE kind = $kind")?;
        let rows = statement.query_map(named_params! {"$kind": kind}, |row| {
            Ok(OmdbCacheEntry {
                kind: kind.to_owned(),
                title_key: text(row, 0)?,
                rating: row.get(1)?,
                imdb_id: text(row, 2)?,
                genres: text(row, 3)?,
                cached_utc: row.get(4)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn omdb_cache(&self, kind: &str, title_key: &str) -> Result<Option<OmdbCacheEntry>> {
        Ok(self
            .connection
            .query_row(
                "SELECT rating, imdb_id, genres, cached_utc FROM omdb_cache WHERE kind = $kind AND title_key = $key",
                named_params! {"$kind": kind, "$key": title_key},
                |row| {
                    Ok(OmdbCacheEntry {
                        kind: kind.to_owned(),
                        title_key: title_key.to_owned(),
                        rating: row.get(0)?,
                        imdb_id: text(row, 1)?,
                        genres: text(row, 2)?,
                        cached_utc: row.get(3)?,
                    })
                },
            )
            .optional()?)
    }

    /// How many lookups today (UTC) have already spent the free key's daily count.
    pub fn omdb_quota_used_today(&self) -> Result<i32> {
        let used: Option<rusqlite::types::Value> = self
            .connection
            .query_row("SELECT used FROM omdb_quota WHERE day = $day", named_params! {"$day": today()}, |row| {
                row.get(0)
            })
            .optional()?;
        Ok(match used {
            Some(rusqlite::types::Value::Integer(used)) => used as i32,
            _ => 0,
        })
    }

    /// One more lookup spent today.
    pub fn omdb_quota_add(&self) -> Result<()> {
        self.connection.execute(
            "INSERT INTO omdb_quota (day, used) VALUES ($day, 1) ON CONFLICT(day) DO UPDATE SET used = used + 1",
            named_params! {"$day": today()},
        )?;
        Ok(())
    }

    // --- what sync reads and writes ---

    /// Each source's place in the list, by id.
    pub fn source_positions(&self) -> Result<std::collections::HashMap<i64, i32>> {
        let mut statement = self.connection.prepare("SELECT id, position FROM source")?;
        let rows = statement.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn set_source_position(&self, id: i64, position: i32) -> Result<()> {
        self.connection.execute(
            "UPDATE source SET position = $position WHERE id = $id",
            named_params! {"$id": id, "$position": position},
        )?;
        Ok(())
    }

    /// Every favourite internet channel, by source and the playlist's name for it.
    pub fn favourite_channels(&self) -> Result<Vec<(i64, String)>> {
        self.pairs("SELECT source_id, channel_name FROM favourite")
    }

    /// Every hidden group, by source and title.
    pub fn hidden_groups(&self) -> Result<Vec<(i64, String)>> {
        self.pairs("SELECT source_id, group_title FROM group_pref WHERE hidden <> 0")
    }

    /// Every channel hidden or given a name of the user's own: source, name, hidden, alias.
    pub fn channel_prefs(&self) -> Result<Vec<(i64, String, bool, String)>> {
        let mut statement = self.connection.prepare(
            "SELECT source_id, channel_name, hidden, alias FROM channel_pref WHERE hidden <> 0 OR alias <> ''",
        )?;
        let rows = statement
            .query_map([], |row| Ok((row.get(0)?, text(row, 1)?, row.get::<_, i32>(2)? != 0, text(row, 3)?)))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// A channel's hiding and name of the user's own at once, as a synced record carries both.
    pub fn set_channel_pref(&self, source_id: i64, channel_name: &str, hidden: bool, alias: &str) -> Result<()> {
        self.connection.execute(
            "INSERT INTO channel_pref (source_id, channel_name, hidden, alias) VALUES ($source, $name, $hidden, $alias)
             ON CONFLICT(source_id, channel_name) DO UPDATE SET hidden = excluded.hidden, alias = excluded.alias",
            named_params! {
                "$source": source_id,
                "$name": channel_name,
                "$hidden": i32::from(hidden),
                "$alias": alias.trim(),
            },
        )?;
        events::synced_change();
        Ok(())
    }

    /// Every group hidden or given a place by the user: source, title, hidden, position (none for the
    /// playlist's own order).
    pub fn group_marks(&self) -> Result<Vec<GroupMark>> {
        let mut statement = self.connection.prepare(
            "SELECT source_id, group_title, hidden, position FROM group_pref WHERE hidden <> 0 OR position IS NOT NULL",
        )?;
        let rows =
            statement.query_map([], |row| Ok((row.get(0)?, text(row, 1)?, row.get::<_, i32>(2)? != 0, row.get(3)?)))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Every channel hidden, renamed or given a place within its group: source, name, hidden, alias, position.
    pub fn channel_marks(&self) -> Result<Vec<ChannelMark>> {
        let mut statement = self.connection.prepare(
            "SELECT source_id, channel_name, hidden, alias, position FROM channel_pref
             WHERE hidden <> 0 OR alias <> '' OR position IS NOT NULL",
        )?;
        let rows = statement.query_map([], |row| {
            Ok((row.get(0)?, text(row, 1)?, row.get::<_, i32>(2)? != 0, text(row, 3)?, row.get(4)?))
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// A group's hiding and place at once, as a synced record carries both.
    pub fn set_group_marks(&self, source_id: i64, title: &str, hidden: bool, position: Option<i32>) -> Result<()> {
        self.connection.execute(
            "INSERT INTO group_pref (source_id, group_title, hidden, position) VALUES ($source, $title, $hidden, $position)
             ON CONFLICT(source_id, group_title) DO UPDATE SET hidden = excluded.hidden, position = excluded.position",
            named_params! {"$source": source_id, "$title": title, "$hidden": i32::from(hidden), "$position": position},
        )?;
        events::synced_change();
        Ok(())
    }

    /// A channel's hiding, name of the user's own and place at once, as a synced record carries them.
    pub fn set_channel_marks(
        &self,
        source_id: i64,
        channel_name: &str,
        hidden: bool,
        alias: &str,
        position: Option<i32>,
    ) -> Result<()> {
        self.connection.execute(
            "INSERT INTO channel_pref (source_id, channel_name, hidden, alias, position)
             VALUES ($source, $name, $hidden, $alias, $position)
             ON CONFLICT(source_id, channel_name) DO UPDATE SET
                 hidden = excluded.hidden, alias = excluded.alias, position = excluded.position",
            named_params! {
                "$source": source_id,
                "$name": channel_name,
                "$hidden": i32::from(hidden),
                "$alias": alias.trim(),
                "$position": position,
            },
        )?;
        events::synced_change();
        Ok(())
    }

    /// Every film or series category put away from the catalogue: source, "movie" or "series", and name.
    pub fn hidden_vod_categories(&self) -> Result<Vec<(i64, String, String)>> {
        let mut statement = self.connection.prepare("SELECT source_id, kind, category FROM vod_category_pref")?;
        let rows = statement.query_map([], |row| Ok((row.get(0)?, text(row, 1)?, text(row, 2)?)))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn set_vod_category_hidden(&self, source_id: i64, kind: &str, category: &str, hidden: bool) -> Result<()> {
        let sql = if hidden {
            "INSERT OR IGNORE INTO vod_category_pref (source_id, kind, category) VALUES ($source, $kind, $category)"
        } else {
            "DELETE FROM vod_category_pref WHERE source_id = $source AND kind = $kind AND category = $category"
        };
        self.connection.execute(sql, named_params! {"$source": source_id, "$kind": kind, "$category": category})?;
        events::synced_change();
        Ok(())
    }

    fn pairs(&self, sql: &str) -> Result<Vec<(i64, String)>> {
        let mut statement = self.connection.prepare(sql)?;
        let rows = statement.query_map([], |row| Ok((row.get(0)?, text(row, 1)?)))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }
}

fn today() -> String {
    Utc::now().format("%Y-%m-%d").to_string()
}
