//! Channels: the manual ones, a playlist's as a refresh writes them, and what the channel manager keeps of them.

use std::collections::HashMap;

use anyhow::{bail, Result};
use chrono::{DateTime, TimeDelta, Utc};
use rusqlite::{named_params, OptionalExtension};

use super::super::models::{IptvChannel, IptvSourceKind, ManualIptvChannel, PlaylistEntry};
use super::super::platform_playlist::PlatformProgrammeUpdate;
use super::{
    events, fold_case, lower_invariant, text, IptvStore, MANUAL_SOURCE_NAME, MOVIE_CHANNEL_GUIDE_PREFIX,
    YOUTUBE_GUIDE_PREFIX,
};

/// A channel as the guide matcher needs it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GuideTarget {
    pub channel_id: i64,
    pub name: String,
    pub tvg_name: String,
    pub tvg_id: String,
}

/// A manual channel as sync carries it: its address, name, group and logo.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ManualChannelEntry {
    pub id: i64,
    pub name: String,
    pub group: String,
    pub logo_url: String,
    pub stream_url: String,
}

const MANUAL: i32 = IptvSourceKind::Manual as i32;

/// Every channel in list order: user order first, then sources, placed groups (others in playlist order after).
/// A group's first place comes from a window function; a join back to groups took 0.5 s over 17,000 rows.
pub(super) const ORDERED_CHANNELS: &str = "
    FROM (SELECT *, MIN(position) OVER (PARTITION BY source_id, group_title) AS group_first FROM channel) c
    JOIN source s ON s.id = c.source_id
    LEFT JOIN favourite f ON f.source_id = c.source_id AND f.channel_name = c.name
    LEFT JOIN group_pref gp ON gp.source_id = c.source_id AND gp.group_title = c.group_title
    LEFT JOIN channel_pref cp ON cp.source_id = c.source_id AND cp.channel_name = c.name
    LEFT JOIN list_order lo ON lo.source_id = c.source_id AND lo.channel_name = c.name
    ORDER BY lo.position IS NULL, lo.position, s.position, s.id,
             COALESCE(gp.position, 1000000 + c.group_first), c.group_title,
             COALESCE(cp.position, 1000000 + c.position), c.position";

impl IptvStore {
    /// The channels entered one at a time, in the order they were added.
    pub fn manual_channels(&self) -> Result<Vec<ManualIptvChannel>> {
        let mut statement = self.connection.prepare(
            "SELECT c.id, c.name, c.stream_url
             FROM channel c
             JOIN source s ON s.id = c.source_id
             WHERE s.kind = $kind
             ORDER BY c.position, c.id",
        )?;
        let rows = statement.query_map(named_params! {"$kind": MANUAL}, |row| {
            Ok(ManualIptvChannel { id: row.get(0)?, name: text(row, 1)?, stream_url: text(row, 2)? })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Adds one user-entered channel, creating its private source when necessary. An empty group is
    /// [`super::DEFAULT_MANUAL_GROUP`].
    pub fn add_manual_channel(
        &self,
        name: &str,
        stream_url: &str,
        group: &str,
        logo_url: &str,
        referrer: &str,
        epg_key: &str,
    ) -> Result<i64> {
        let (name, stream_url, group) = (name.trim(), stream_url.trim(), group.trim());
        let (logo_url, referrer, epg_key) = (logo_url.trim(), referrer.trim(), epg_key.trim());
        if name.is_empty() || stream_url.is_empty() {
            bail!("A manual channel needs a name and stream address.");
        }
        let folded = fold_case(name);
        if self.manual_channels()?.iter().any(|channel| fold_case(&channel.name) == folded) {
            bail!("A manual channel with this name already exists.");
        }

        let transaction = self.begin()?;
        let found: Option<i64> = transaction
            .query_row(
                "SELECT id FROM source WHERE kind = $kind ORDER BY id LIMIT 1",
                named_params! {"$kind": MANUAL},
                |row| row.get(0),
            )
            .optional()?;
        let source_id = match found {
            Some(id) => id,
            None => {
                transaction.execute(
                    "INSERT INTO source (kind, name, url, username, password, epg_url, position)
                     VALUES ($kind, $name, '', '', '', '', (SELECT COALESCE(MAX(position), 0) + 1 FROM source))",
                    named_params! {"$kind": MANUAL, "$name": MANUAL_SOURCE_NAME},
                )?;
                transaction.last_insert_rowid()
            }
        };

        let duplicates: i64 = transaction.query_row(
            "SELECT COUNT(*) FROM channel WHERE source_id = $source AND name = $name COLLATE NOCASE",
            named_params! {"$source": source_id, "$name": name},
            |row| row.get(0),
        )?;
        if duplicates > 0 {
            bail!("A manual channel with this name already exists.");
        }

        transaction.execute(
            "INSERT INTO channel (source_id, position, name, group_title, logo_url, stream_url, tvg_id, tvg_name,
                                  epg_key, radio, user_agent, referrer, languages)
             VALUES ($source, (SELECT COALESCE(MAX(position), 0) + 1 FROM channel WHERE source_id = $source),
                     $name, $group, $logo, $stream, '', '', $epg, 0, '', $referrer, '')",
            named_params! {
                "$source": source_id,
                "$name": name,
                "$group": if group.is_empty() { MANUAL_SOURCE_NAME } else { group },
                "$logo": logo_url,
                "$stream": stream_url,
                "$referrer": referrer,
                "$epg": epg_key,
            },
        )?;
        let id = transaction.last_insert_rowid();
        transaction.commit()?;
        events::synced_change();
        Ok(id)
    }

    /// Updates a manually added live platform channel and its one current guide entry.
    #[allow(clippy::too_many_arguments)]
    pub fn set_manual_channel_live_info(
        &self,
        source_id: i64,
        channel_name: &str,
        group: &str,
        logo_url: &str,
        epg_key: &str,
        title: &str,
        description: &str,
        started_utc: Option<DateTime<Utc>>,
        live: bool,
    ) -> Result<bool> {
        let transaction = self.begin()?;
        let group = group.trim();
        let updated = transaction.execute(
            "UPDATE channel
             SET group_title = $group,
                 logo_url = CASE WHEN $logo = '' THEN logo_url ELSE $logo END,
                 epg_key = $epg
             WHERE source_id = $source AND name = $name
               AND EXISTS (SELECT 1 FROM source s WHERE s.id = channel.source_id AND s.kind = $kind)",
            named_params! {
                "$group": if group.is_empty() { MANUAL_SOURCE_NAME } else { group },
                "$logo": logo_url.trim(),
                "$epg": epg_key.trim(),
                "$source": source_id,
                "$name": channel_name,
                "$kind": MANUAL,
            },
        )?;
        if updated == 0 {
            return Ok(false);
        }

        transaction.execute(
            "DELETE FROM programme WHERE source_id = $source AND epg_key = $epg",
            named_params! {"$source": source_id, "$epg": epg_key},
        )?;
        if live && !title.trim().is_empty() {
            let now = Utc::now();
            let start = started_utc.filter(|started| *started <= now).unwrap_or(now);
            transaction.execute(
                "INSERT INTO programme (source_id, epg_key, start_utc, stop_utc, title, description)
                 VALUES ($source, $epg, $start, $stop, $title, $description)",
                named_params! {
                    "$source": source_id,
                    "$epg": epg_key,
                    "$start": start.timestamp(),
                    "$stop": (now + TimeDelta::days(1)).timestamp(),
                    "$title": title.trim(),
                    "$description": description.trim(),
                },
            )?;
        }
        transaction.commit()?;
        Ok(true)
    }

    /// Removes one user-entered channel and everything that refers to it.
    pub fn delete_manual_channel(&self, channel_id: i64) -> Result<bool> {
        let transaction = self.begin()?;
        let found = transaction
            .query_row(
                "SELECT c.source_id, c.name, c.epg_key
                 FROM channel c JOIN source s ON s.id = c.source_id
                 WHERE c.id = $id AND s.kind = $kind",
                named_params! {"$id": channel_id, "$kind": MANUAL},
                |row| Ok((row.get::<_, i64>(0)?, text(row, 1)?, text(row, 2)?)),
            )
            .optional()?;
        let Some((source_id, name, epg_key)) = found else {
            return Ok(false);
        };

        let key = format!("iptv:{source_id}:{name}");
        transaction.execute("DELETE FROM custom_list_item WHERE channel_key = $key", named_params! {"$key": key})?;
        for table in ["favourite", "channel_pref", "backup_pref"] {
            transaction.execute(
                &format!("DELETE FROM {table} WHERE source_id = $source AND channel_name = $name"),
                named_params! {"$source": source_id, "$name": name},
            )?;
        }
        if !epg_key.is_empty() {
            transaction.execute(
                "DELETE FROM programme WHERE source_id = $source AND epg_key = $epg",
                named_params! {"$source": source_id, "$epg": epg_key},
            )?;
        }
        // A playlist added again later starts a schedule of its own.
        if let Some(playlist_id) = epg_key.strip_prefix(YOUTUBE_GUIDE_PREFIX) {
            for table in ["youtube_video", "youtube_hidden", "youtube_playlist"] {
                transaction.execute(
                    &format!("DELETE FROM {table} WHERE playlist_id = $id"),
                    named_params! {"$id": playlist_id},
                )?;
            }
        }
        if let Some(movie_channel_id) = epg_key.strip_prefix(MOVIE_CHANNEL_GUIDE_PREFIX) {
            for table in ["movie_channel_item", "movie_channel"] {
                transaction.execute(
                    &format!("DELETE FROM {table} WHERE channel_id = $id"),
                    named_params! {"$id": movie_channel_id},
                )?;
            }
        }
        transaction.execute("DELETE FROM channel WHERE id = $id", named_params! {"$id": channel_id})?;

        let remaining: i64 = transaction.query_row(
            "SELECT COUNT(*) FROM channel WHERE source_id = $source",
            named_params! {"$source": source_id},
            |row| row.get(0),
        )?;
        if remaining == 0 {
            transaction
                .execute("DELETE FROM group_pref WHERE source_id = $source", named_params! {"$source": source_id})?;
            transaction.execute("DELETE FROM source WHERE id = $source", named_params! {"$source": source_id})?;
        }
        transaction.commit()?;
        events::synced_change();
        Ok(true)
    }

    /// Every channel of every source, hidden ones included and marked, in the list's order.
    pub fn channels(&self) -> Result<Vec<IptvChannel>> {
        let mut statement = self.connection.prepare(&format!(
            "SELECT c.source_id, c.position, c.name, c.group_title, c.logo_url, c.stream_url, c.epg_key,
                    COALESCE(cp.radio, c.radio),
                    f.channel_name IS NOT NULL, c.user_agent, c.referrer,
                    COALESCE(cp.hidden, 0), COALESCE(gp.hidden, 0), COALESCE(cp.alias, ''), c.tvg_id, c.languages,
                    c.catchup_mode, c.catchup_source, c.catchup_days, c.catchup_seconds, c.catchup_start_unix
             {ORDERED_CHANNELS}"
        ))?;
        let rows = statement.query_map([], |row| {
            Ok(IptvChannel {
                source_id: row.get(0)?,
                position: row.get(1)?,
                name: text(row, 2)?,
                group: text(row, 3)?,
                logo_url: text(row, 4)?,
                stream_url: text(row, 5)?,
                epg_key: text(row, 6)?,
                is_radio: row.get::<_, i32>(7)? != 0,
                favourite: row.get::<_, i64>(8)? != 0,
                user_agent: text(row, 9)?,
                referrer: text(row, 10)?,
                hidden: row.get::<_, i32>(11)? != 0,
                group_hidden: row.get::<_, i32>(12)? != 0,
                alias: text(row, 13)?,
                tvg_id: text(row, 14)?,
                language_codes: text(row, 15)?,
                catchup_mode: text(row, 16)?,
                catchup_source: text(row, 17)?,
                catchup_days: row.get(18)?,
                catchup_seconds: row.get(19)?,
                catchup_start_unix: row.get(20)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Replaces a source's channels with what its playlist says now. A channel matched to the guide by
    /// its name, having no guide id of its own, keeps that match until the guide is read again.
    pub fn replace_channels(&self, source_id: i64, entries: &[PlaylistEntry]) -> Result<usize> {
        let transaction = self.begin()?;

        let mut previous: HashMap<String, String> = HashMap::new();
        let mut previous_languages: HashMap<String, String> = HashMap::new();
        {
            let mut read =
                transaction.prepare("SELECT name, epg_key, tvg_id, languages FROM channel WHERE source_id = $id")?;
            let mut rows = read.query(named_params! {"$id": source_id})?;
            while let Some(row) = rows.next()? {
                previous.entry(text(row, 0)?).or_insert(text(row, 1)?);
                let (old_tvg_id, old_languages) = (text(row, 2)?, text(row, 3)?);
                if !old_tvg_id.is_empty() && !old_languages.is_empty() {
                    previous_languages.entry(fold_case(&old_tvg_id)).or_insert(old_languages);
                }
            }
        }

        transaction.execute("DELETE FROM channel WHERE source_id = $id", named_params! {"$id": source_id})?;
        {
            let mut insert = transaction.prepare(
                "INSERT INTO channel (source_id, position, name, group_title, logo_url, stream_url, tvg_id, tvg_name,
                                      epg_key, radio, user_agent, referrer, languages,
                                      catchup_mode, catchup_source, catchup_days, catchup_seconds, catchup_start_unix)
                 VALUES ($source, $position, $name, $group, $logo, $stream, $tvg_id, $tvg_name, $epg, $radio, $agent,
                         $referrer, $languages, $catchup_mode, $catchup_source, $catchup_days, $catchup_seconds,
                         $catchup_start_unix)",
            )?;
            for (i, entry) in entries.iter().enumerate() {
                let epg = if !entry.tvg_id.is_empty() {
                    lower_invariant(&entry.tvg_id)
                } else {
                    previous.get(&entry.name).cloned().unwrap_or_default()
                };
                let languages = if !entry.language_codes.is_empty() {
                    entry.language_codes.clone()
                } else {
                    previous_languages.get(&fold_case(&entry.tvg_id)).cloned().unwrap_or_default()
                };
                insert.execute(named_params! {
                    "$source": source_id,
                    "$position": i as i64 + 1,
                    "$name": entry.name,
                    "$group": entry.group,
                    "$logo": entry.logo_url,
                    "$stream": entry.stream_url,
                    "$tvg_id": entry.tvg_id,
                    "$tvg_name": entry.tvg_name,
                    "$epg": epg,
                    "$radio": i32::from(entry.is_radio),
                    "$agent": entry.user_agent,
                    "$referrer": entry.referrer,
                    "$languages": languages,
                    "$catchup_mode": entry.catchup_mode,
                    "$catchup_source": entry.catchup_source,
                    "$catchup_days": entry.catchup_days,
                    "$catchup_seconds": entry.catchup_seconds,
                    "$catchup_start_unix": entry.catchup_start_unix,
                })?;
            }
        }
        transaction.commit()?;
        Ok(entries.len())
    }

    /// Replaces the short-lived current programmes live platforms supply. Runs after the guide was read,
    /// as a guide replacement clears the source's programmes.
    pub fn replace_platform_programmes(&self, source_id: i64, updates: &[PlatformProgrammeUpdate]) -> Result<usize> {
        let transaction = self.begin()?;
        transaction.execute(
            "DELETE FROM programme WHERE source_id = $source AND (epg_key LIKE 'kick:%' OR epg_key LIKE 'twitch:%')",
            named_params! {"$source": source_id},
        )?;
        let mut count = 0;
        {
            let mut insert = transaction.prepare(
                "INSERT OR REPLACE INTO programme (source_id, epg_key, start_utc, stop_utc, title, description)
                 VALUES ($source, $key, $start, $stop, $title, $description)",
            )?;
            for update in updates {
                let Some(programme) = &update.programme else { continue };
                insert.execute(named_params! {
                    "$source": source_id,
                    "$key": update.epg_key,
                    "$start": programme.start_utc.timestamp(),
                    "$stop": programme.end_utc.timestamp(),
                    "$title": programme.title,
                    "$description": programme.description,
                })?;
                count += 1;
            }
        }
        transaction.commit()?;
        Ok(count)
    }

    pub fn guide_targets(&self, source_id: i64) -> Result<Vec<GuideTarget>> {
        let mut statement = self
            .connection
            .prepare("SELECT id, name, tvg_name, tvg_id FROM channel WHERE source_id = $id ORDER BY position")?;
        let rows = statement.query_map(named_params! {"$id": source_id}, |row| {
            Ok(GuideTarget {
                channel_id: row.get(0)?,
                name: text(row, 1)?,
                tvg_name: text(row, 2)?,
                tvg_id: text(row, 3)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// The manual channels with their group and logo, in the order they were added.
    pub fn manual_channel_entries(&self) -> Result<Vec<ManualChannelEntry>> {
        let mut statement = self.connection.prepare(
            "SELECT c.id, c.name, c.group_title, c.logo_url, c.stream_url
             FROM channel c
             JOIN source s ON s.id = c.source_id
             WHERE s.kind = $kind
             ORDER BY c.position, c.id",
        )?;
        let rows = statement.query_map(named_params! {"$kind": MANUAL}, |row| {
            Ok(ManualChannelEntry {
                id: row.get(0)?,
                name: text(row, 1)?,
                group: text(row, 2)?,
                logo_url: text(row, 3)?,
                stream_url: text(row, 4)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// A manual channel's name, group and logo as another device left them. A new name is carried to
    /// everything kept by the old one (favourite, marks, lists and places), as those are kept by name.
    pub fn update_manual_channel(&self, channel_id: i64, name: &str, group: &str, logo_url: &str) -> Result<()> {
        let transaction = self.begin()?;
        let found = transaction
            .query_row("SELECT source_id, name FROM channel WHERE id = $id", named_params! {"$id": channel_id}, |row| {
                Ok((row.get::<_, i64>(0)?, text(row, 1)?))
            })
            .optional()?;
        let Some((source_id, before)) = found else {
            return Ok(());
        };

        let (name, group) = (name.trim(), group.trim());
        transaction.execute(
            "UPDATE channel SET name = $name, group_title = $group, logo_url = $logo WHERE id = $id",
            named_params! {
                "$name": if name.is_empty() { before.as_str() } else { name },
                "$group": if group.is_empty() { MANUAL_SOURCE_NAME } else { group },
                "$logo": logo_url.trim(),
                "$id": channel_id,
            },
        )?;
        if !name.is_empty() && name != before {
            for table in ["favourite", "channel_pref", "backup_pref", "list_order"] {
                transaction.execute(
                    &format!(
                        "UPDATE OR IGNORE {table} SET channel_name = $name WHERE source_id = $source AND channel_name = $before"
                    ),
                    named_params! {"$name": name, "$source": source_id, "$before": before},
                )?;
            }
            for table in ["custom_list_item", "mixed_place"] {
                transaction.execute(
                    &format!("UPDATE OR IGNORE {table} SET channel_key = $key WHERE channel_key = $old"),
                    named_params! {
                        "$key": format!("iptv:{source_id}:{name}"),
                        "$old": format!("iptv:{source_id}:{before}"),
                    },
                )?;
            }
        }
        transaction.commit()?;
        events::synced_change();
        Ok(())
    }

    // --- the channel manager ---

    /// Remembers that a channel's stream is radio, or is not, as the stream itself said the first time it
    /// was played. Kept apart from the channels, so a refresh does not lose it.
    pub fn set_channel_radio(&self, source_id: i64, channel_name: &str, radio: bool) -> Result<()> {
        self.connection.execute(
            "INSERT INTO channel_pref (source_id, channel_name, radio) VALUES ($source, $name, $radio)
             ON CONFLICT(source_id, channel_name) DO UPDATE SET radio = excluded.radio",
            named_params! {"$source": source_id, "$name": channel_name, "$radio": i32::from(radio)},
        )?;
        Ok(())
    }

    /// Gives channels names of the user's own, or takes them away with an empty one. Kept across refreshes.
    pub fn set_aliases<'a>(&self, aliases: impl IntoIterator<Item = (i64, &'a str, &'a str)>) -> Result<()> {
        let transaction = self.begin()?;
        for (source_id, name, alias) in aliases {
            transaction.execute(
                "INSERT INTO channel_pref (source_id, channel_name, alias) VALUES ($source, $name, $alias)
                 ON CONFLICT(source_id, channel_name) DO UPDATE SET alias = excluded.alias",
                named_params! {"$source": source_id, "$name": name, "$alias": alias.trim()},
            )?;
        }
        transaction.commit()?;
        events::synced_change();
        Ok(())
    }

    pub fn set_channels_hidden<'a>(
        &self,
        channels: impl IntoIterator<Item = (i64, &'a str)>,
        hidden: bool,
    ) -> Result<()> {
        let transaction = self.begin()?;
        for (source_id, name) in channels {
            transaction.execute(
                "INSERT INTO channel_pref (source_id, channel_name, hidden) VALUES ($source, $name, $hidden)
                 ON CONFLICT(source_id, channel_name) DO UPDATE SET hidden = excluded.hidden",
                named_params! {"$source": source_id, "$name": name, "$hidden": i32::from(hidden)},
            )?;
        }
        transaction.commit()?;
        events::synced_change();
        Ok(())
    }

    pub fn set_favourites<'a>(
        &self,
        channels: impl IntoIterator<Item = (i64, &'a str)>,
        favourite: bool,
    ) -> Result<()> {
        let transaction = self.begin()?;
        for (source_id, name) in channels {
            transaction.execute(favourite_sql(favourite), named_params! {"$source": source_id, "$name": name})?;
        }
        transaction.commit()?;
        events::synced_change();
        Ok(())
    }

    pub fn set_favourite(&self, source_id: i64, channel_name: &str, favourite: bool) -> Result<()> {
        self.connection
            .execute(favourite_sql(favourite), named_params! {"$source": source_id, "$name": channel_name})?;
        events::synced_change();
        Ok(())
    }

    pub fn set_channel_hidden(&self, source_id: i64, channel_name: &str, hidden: bool) -> Result<()> {
        self.connection.execute(
            "INSERT INTO channel_pref (source_id, channel_name, hidden) VALUES ($source, $name, $hidden)
             ON CONFLICT(source_id, channel_name) DO UPDATE SET hidden = excluded.hidden",
            named_params! {"$source": source_id, "$name": channel_name, "$hidden": i32::from(hidden)},
        )?;
        events::synced_change();
        Ok(())
    }

    /// The channel manager's filters by name, without regard to case.
    pub fn saved_filters(&self) -> Result<Vec<(String, String)>> {
        let mut statement =
            self.connection.prepare("SELECT name, query FROM saved_filter ORDER BY name COLLATE NOCASE")?;
        let rows = statement.query_map([], |row| Ok((text(row, 0)?, text(row, 1)?)))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn save_filter(&self, name: &str, query: &str) -> Result<()> {
        self.connection.execute(
            "INSERT INTO saved_filter (name, query, saved_utc) VALUES ($name, $query, $saved)
             ON CONFLICT(name) DO UPDATE SET query = excluded.query, saved_utc = excluded.saved_utc",
            named_params! {"$name": name.trim(), "$query": query, "$saved": Utc::now().timestamp()},
        )?;
        Ok(())
    }

    pub fn delete_filter(&self, name: &str) -> Result<()> {
        self.connection.execute("DELETE FROM saved_filter WHERE name = $name", named_params! {"$name": name})?;
        Ok(())
    }
}

fn favourite_sql(favourite: bool) -> &'static str {
    if favourite {
        "INSERT OR IGNORE INTO favourite (source_id, channel_name) VALUES ($source, $name)"
    } else {
        "DELETE FROM favourite WHERE source_id = $source AND channel_name = $name"
    }
}
