//! Playlist channels and movie channels: what they play, where their schedule starts, and their guide.

use std::collections::hash_map::RandomState;
use std::collections::HashSet;
use std::hash::{BuildHasher, Hasher};
use std::sync::atomic::{AtomicU64, Ordering};

use anyhow::{anyhow, Result};
use chrono::{DateTime, Utc};
use rusqlite::{named_params, OptionalExtension, Transaction};

use super::super::models::IptvProgramme;
use super::super::youtube::{YoutubePlaylist, YoutubeVideo};
use super::super::youtube_options::YoutubeSponsorBlockSettings;
use super::{from_unix, text, IptvStore, MOVIE_CHANNEL_GUIDE_PREFIX, YOUTUBE_GUIDE_PREFIX};

/// A playlist channel as stored: when its schedule started, when it was last read, and the videos it plays.
/// `videos` leaves out the ones hidden, `all_videos` has them all.
#[derive(Clone, Debug, PartialEq)]
pub struct YoutubeChannelState {
    pub playlist_id: String,
    pub title: String,
    pub epoch_utc: DateTime<Utc>,
    pub refreshed_utc: DateTime<Utc>,
    pub videos: Vec<YoutubeVideo>,
    pub all_videos: Vec<YoutubeVideo>,
    pub hidden: HashSet<String>,
    /// `YoutubeChannelMode::LIVE` or `YoutubeChannelMode::RESUME`.
    pub mode: i32,
    /// Where a channel that goes on from where it was left was left: the video, and how far into it.
    pub resume_video: String,
    pub resume_offset: f64,
    pub sponsor_block: YoutubeSponsorBlockSettings,
    /// The phone's order of the videos (0 the playlist's, 1 reversed, 2 shuffled); this computer plays the playlist's.
    pub order: i32,
}

#[derive(Clone, Debug, PartialEq)]
pub struct MovieChannelItem {
    pub item_id: String,
    pub source_id: i64,
    pub movie_id: String,
    pub extension: String,
    pub content_kind: String,
    pub title: String,
    pub poster_url: String,
    pub seconds: i32,
}

impl MovieChannelItem {
    pub fn is_series_episode(&self) -> bool {
        self.content_kind.eq_ignore_ascii_case("series")
    }
}

/// An item chosen in the catalogue for a channel. An episode differs only in its stream path; its own
/// episode id stays in `movie_id` so credentials can still be rebuilt at play time.
#[derive(Clone, Debug, PartialEq)]
pub struct MovieChannelItemInput {
    pub source_id: i64,
    pub movie_id: String,
    pub extension: String,
    pub content_kind: String,
    pub title: String,
    pub poster_url: String,
    pub seconds: i32,
}

/// A movie channel as stored: when its schedule started, its films, and where it plays from.
#[derive(Clone, Debug, PartialEq)]
pub struct MovieChannelState {
    pub channel_id: String,
    pub title: String,
    pub epoch_utc: DateTime<Utc>,
    pub items: Vec<MovieChannelItem>,
    /// `YoutubeChannelMode::LIVE` or `YoutubeChannelMode::RESUME`.
    pub mode: i32,
    pub resume_item: String,
    pub resume_offset: f64,
}

impl IptvStore {
    // --- playlist channels ---

    pub fn youtube_channel(&self, playlist_id: &str) -> Result<Option<YoutubeChannelState>> {
        let found = self
            .connection
            .query_row(
                "SELECT title, epoch_utc, refreshed_utc, mode, resume_video, resume_offset, sponsorblock, play_order
                 FROM youtube_playlist WHERE playlist_id = $id",
                named_params! {"$id": playlist_id},
                |row| {
                    Ok((
                        text(row, 0)?,
                        from_unix(row.get(1)?),
                        from_unix(row.get(2)?),
                        row.get::<_, i32>(3)?,
                        text(row, 4)?,
                        row.get::<_, f64>(5)?,
                        text(row, 6)?,
                        row.get::<_, i32>(7)?,
                    ))
                },
            )
            .optional()?;
        let Some((title, epoch_utc, refreshed_utc, mode, resume_video, resume_offset, sponsor_block, order)) = found
        else {
            return Ok(None);
        };

        let hidden: HashSet<String> = {
            let mut read = self.connection.prepare("SELECT video_id FROM youtube_hidden WHERE playlist_id = $id")?;
            let rows = read.query_map(named_params! {"$id": playlist_id}, |row| text(row, 0))?;
            rows.collect::<rusqlite::Result<_>>()?
        };
        let all_videos: Vec<YoutubeVideo> = {
            let mut read = self.connection.prepare(
                "SELECT video_id, title, seconds FROM youtube_video WHERE playlist_id = $id ORDER BY position",
            )?;
            let rows = read.query_map(named_params! {"$id": playlist_id}, |row| {
                Ok(YoutubeVideo { id: text(row, 0)?, title: text(row, 1)?, seconds: row.get(2)? })
            })?;
            rows.collect::<rusqlite::Result<_>>()?
        };

        Ok(Some(YoutubeChannelState {
            playlist_id: playlist_id.to_owned(),
            title,
            epoch_utc,
            refreshed_utc,
            videos: all_videos.iter().filter(|video| !hidden.contains(&video.id)).cloned().collect(),
            all_videos,
            hidden,
            mode,
            resume_video,
            resume_offset,
            sponsor_block: YoutubeSponsorBlockSettings::parse(&sponsor_block),
            order,
        }))
    }

    pub fn set_youtube_order(&self, playlist_id: &str, order: i32) -> Result<()> {
        self.connection.execute(
            "UPDATE youtube_playlist SET play_order = $order WHERE playlist_id = $id",
            named_params! {"$order": order, "$id": playlist_id},
        )?;
        Ok(())
    }

    /// A playlist channel another device's sync places before this computer has read the playlist: its row,
    /// to be read (refreshed never), so its place is kept until then. Reading it keeps the schedule's start.
    pub fn ensure_youtube_playlist(&self, playlist_id: &str) -> Result<()> {
        self.connection.execute(
            "INSERT INTO youtube_playlist (playlist_id, title, epoch_utc, refreshed_utc) VALUES ($id, $id, 0, 0)
             ON CONFLICT (playlist_id) DO NOTHING",
            named_params! {"$id": playlist_id},
        )?;
        Ok(())
    }

    /// Where a round-the-clock channel's schedule starts; moved by a skip, or by a place chosen for it.
    pub fn set_youtube_epoch(&self, playlist_id: &str, epoch_utc: DateTime<Utc>) -> Result<()> {
        self.connection.execute(
            "UPDATE youtube_playlist SET epoch_utc = $epoch WHERE playlist_id = $id",
            named_params! {"$epoch": epoch_utc.timestamp(), "$id": playlist_id},
        )?;
        Ok(())
    }

    /// Where a channel that goes on from where it was left was left.
    pub fn set_youtube_resume(&self, playlist_id: &str, video_id: &str, offset: f64) -> Result<()> {
        self.connection.execute(
            "UPDATE youtube_playlist SET resume_video = $video, resume_offset = $offset WHERE playlist_id = $id",
            named_params! {"$video": video_id, "$offset": max0(offset), "$id": playlist_id},
        )?;
        Ok(())
    }

    pub fn set_youtube_mode(&self, playlist_id: &str, mode: i32) -> Result<()> {
        self.connection.execute(
            "UPDATE youtube_playlist SET mode = $mode WHERE playlist_id = $id",
            named_params! {"$mode": mode, "$id": playlist_id},
        )?;
        Ok(())
    }

    pub fn set_youtube_sponsor_block(&self, playlist_id: &str, settings: &YoutubeSponsorBlockSettings) -> Result<()> {
        self.connection.execute(
            "UPDATE youtube_playlist SET sponsorblock = $json WHERE playlist_id = $id",
            named_params! {"$json": settings.to_json(), "$id": playlist_id},
        )?;
        Ok(())
    }

    /// The videos left out of a playlist channel, in place of those that were.
    pub fn set_youtube_hidden<S: AsRef<str>>(&self, playlist_id: &str, video_ids: &[S]) -> Result<()> {
        let transaction = self.begin()?;
        transaction
            .execute("DELETE FROM youtube_hidden WHERE playlist_id = $id", named_params! {"$id": playlist_id})?;
        let mut seen = HashSet::new();
        for video_id in video_ids.iter().map(AsRef::as_ref).filter(|id| seen.insert(*id)) {
            transaction.execute(
                "INSERT INTO youtube_hidden (playlist_id, video_id) VALUES ($id, $video)",
                named_params! {"$id": playlist_id, "$video": video_id},
            )?;
        }
        transaction.commit()?;
        Ok(())
    }

    /// The playlists of the channels in the list.
    pub fn youtube_playlist_ids(&self) -> Result<Vec<String>> {
        let mut statement = self.connection.prepare("SELECT playlist_id FROM youtube_playlist ORDER BY playlist_id")?;
        let rows = statement.query_map([], |row| text(row, 0))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Keeps a playlist as it was just read. The schedule's start is written only the first time;
    /// reading the playlist again leaves it where it is.
    pub fn save_youtube_playlist(&self, playlist: &YoutubePlaylist, now: DateTime<Utc>) -> Result<YoutubeChannelState> {
        let transaction = self.begin()?;
        transaction.execute(
            "INSERT INTO youtube_playlist (playlist_id, title, epoch_utc, refreshed_utc)
             VALUES ($id, $title, $now, $now)
             ON CONFLICT (playlist_id) DO UPDATE SET title = excluded.title, refreshed_utc = excluded.refreshed_utc",
            named_params! {"$id": playlist.id, "$title": playlist.title, "$now": now.timestamp()},
        )?;
        transaction.execute("DELETE FROM youtube_video WHERE playlist_id = $id", named_params! {"$id": playlist.id})?;
        {
            let mut insert = transaction.prepare(
                "INSERT INTO youtube_video (playlist_id, position, video_id, title, seconds)
                 VALUES ($id, $position, $video, $title, $seconds)",
            )?;
            for (at, video) in playlist.videos.iter().enumerate() {
                insert.execute(named_params! {
                    "$id": playlist.id,
                    "$position": at as i64,
                    "$video": video.id,
                    "$title": video.title,
                    "$seconds": video.seconds,
                })?;
            }
        }
        transaction.commit()?;
        self.youtube_channel(&playlist.id)?.ok_or_else(|| anyhow!("The playlist {} was not kept.", playlist.id))
    }

    /// Writes a playlist channel's guide, for every manual channel that plays the playlist, in place of
    /// what was there.
    pub fn replace_youtube_guide(&self, playlist_id: &str, programmes: &[IptvProgramme]) -> Result<usize> {
        self.replace_manual_guide(&format!("{YOUTUBE_GUIDE_PREFIX}{playlist_id}"), programmes)
    }

    // --- movie channels ---

    pub fn movie_channel(&self, channel_id: &str) -> Result<Option<MovieChannelState>> {
        let found = self
            .connection
            .query_row(
                "SELECT title, epoch_utc, mode, resume_item, resume_offset FROM movie_channel WHERE channel_id = $id",
                named_params! {"$id": channel_id},
                |row| {
                    Ok((
                        text(row, 0)?,
                        from_unix(row.get(1)?),
                        row.get::<_, i32>(2)?,
                        text(row, 3)?,
                        row.get::<_, f64>(4)?,
                    ))
                },
            )
            .optional()?;
        let Some((title, epoch_utc, mode, resume_item, resume_offset)) = found else {
            return Ok(None);
        };

        let mut read = self.connection.prepare(
            "SELECT item_id, source_id, movie_id, extension, content_kind, title, poster_url, seconds
             FROM movie_channel_item WHERE channel_id = $id ORDER BY position",
        )?;
        let rows = read.query_map(named_params! {"$id": channel_id}, |row| {
            Ok(MovieChannelItem {
                item_id: text(row, 0)?,
                source_id: row.get(1)?,
                movie_id: text(row, 2)?,
                extension: text(row, 3)?,
                content_kind: text(row, 4)?,
                title: text(row, 5)?,
                poster_url: text(row, 6)?,
                seconds: row.get(7)?,
            })
        })?;
        let items = rows.collect::<rusqlite::Result<_>>()?;
        Ok(Some(MovieChannelState {
            channel_id: channel_id.to_owned(),
            title,
            epoch_utc,
            items,
            mode,
            resume_item,
            resume_offset,
        }))
    }

    /// All channels assembled from films by the viewer, newest first: the channel and its film schedule
    /// a catalogue page can show and edit, apart from the transport list of manual channels.
    pub fn movie_channels(&self) -> Result<Vec<MovieChannelState>> {
        let ids: Vec<String> = {
            let mut read = self.connection.prepare("SELECT channel_id FROM movie_channel ORDER BY rowid DESC")?;
            let rows = read.query_map([], |row| text(row, 0))?;
            rows.collect::<rusqlite::Result<_>>()?
        };
        let mut channels = Vec::with_capacity(ids.len());
        for id in ids {
            channels.extend(self.movie_channel(&id)?);
        }
        Ok(channels)
    }

    /// Where a round-the-clock channel's schedule starts; moved by a skip, or by a place chosen for it.
    pub fn set_movie_channel_epoch(&self, channel_id: &str, epoch_utc: DateTime<Utc>) -> Result<()> {
        self.connection.execute(
            "UPDATE movie_channel SET epoch_utc = $epoch WHERE channel_id = $id",
            named_params! {"$epoch": epoch_utc.timestamp(), "$id": channel_id},
        )?;
        Ok(())
    }

    /// Where a channel that goes on from where it was left was left.
    pub fn set_movie_channel_resume(&self, channel_id: &str, item_id: &str, offset: f64) -> Result<()> {
        self.connection.execute(
            "UPDATE movie_channel SET resume_item = $item, resume_offset = $offset WHERE channel_id = $id",
            named_params! {"$item": item_id, "$offset": max0(offset), "$id": channel_id},
        )?;
        Ok(())
    }

    pub fn set_movie_channel_mode(&self, channel_id: &str, mode: i32) -> Result<()> {
        self.connection.execute(
            "UPDATE movie_channel SET mode = $mode WHERE channel_id = $id",
            named_params! {"$mode": mode, "$id": channel_id},
        )?;
        Ok(())
    }

    /// A film's real length, once it has been opened and the panel's own guess turned out short or missing.
    pub fn update_movie_channel_item_seconds(&self, channel_id: &str, item_id: &str, seconds: i32) -> Result<()> {
        self.connection.execute(
            "UPDATE movie_channel_item SET seconds = $seconds WHERE channel_id = $id AND item_id = $item",
            named_params! {"$seconds": seconds, "$id": channel_id, "$item": item_id},
        )?;
        Ok(())
    }

    /// Creates a channel from a chosen set of films, its schedule starting now.
    pub fn create_movie_channel(
        &self,
        channel_id: &str,
        title: &str,
        movies: &[MovieChannelItemInput],
        now: DateTime<Utc>,
    ) -> Result<MovieChannelState> {
        let transaction = self.begin()?;
        transaction.execute(
            "INSERT INTO movie_channel (channel_id, title, epoch_utc) VALUES ($id, $title, $now)",
            named_params! {"$id": channel_id, "$title": title, "$now": now.timestamp()},
        )?;
        insert_movie_channel_items(&transaction, channel_id, movies, 0)?;
        transaction.commit()?;
        self.kept_movie_channel(channel_id)
    }

    /// Films added to a channel that already plays, after whatever it already had.
    pub fn add_movie_channel_items(
        &self,
        channel_id: &str,
        movies: &[MovieChannelItemInput],
    ) -> Result<MovieChannelState> {
        let transaction = self.begin()?;
        let start: i64 = transaction.query_row(
            "SELECT COALESCE(MAX(position), -1) + 1 FROM movie_channel_item WHERE channel_id = $id",
            named_params! {"$id": channel_id},
            |row| row.get(0),
        )?;
        insert_movie_channel_items(&transaction, channel_id, movies, start)?;
        transaction.commit()?;
        self.kept_movie_channel(channel_id)
    }

    fn kept_movie_channel(&self, channel_id: &str) -> Result<MovieChannelState> {
        self.movie_channel(channel_id)?.ok_or_else(|| anyhow!("The movie channel {channel_id} was not kept."))
    }

    /// Takes one film out of a channel and closes the gap it leaves in the order.
    pub fn remove_movie_channel_item(&self, channel_id: &str, item_id: &str) -> Result<()> {
        let transaction = self.begin()?;
        let found: Option<i64> = transaction
            .query_row(
                "SELECT position FROM movie_channel_item WHERE channel_id = $id AND item_id = $item",
                named_params! {"$id": channel_id, "$item": item_id},
                |row| row.get(0),
            )
            .optional()?;
        let Some(position) = found else {
            return Ok(());
        };
        transaction.execute(
            "DELETE FROM movie_channel_item WHERE channel_id = $id AND item_id = $item",
            named_params! {"$id": channel_id, "$item": item_id},
        )?;
        transaction.execute(
            "UPDATE movie_channel_item SET position = position - 1 WHERE channel_id = $id AND position > $position",
            named_params! {"$id": channel_id, "$position": position},
        )?;
        transaction.commit()?;
        Ok(())
    }

    /// Puts a channel's films in a new order, exactly as given.
    pub fn reorder_movie_channel_items<S: AsRef<str>>(&self, channel_id: &str, ordered_item_ids: &[S]) -> Result<()> {
        let transaction = self.begin()?;
        // (channel_id, position) is the key: every position goes to a disjoint negative range first, so
        // writing the new order a row at a time never collides with a row still in its old place.
        transaction.execute(
            "UPDATE movie_channel_item SET position = -position - 1 WHERE channel_id = $id",
            named_params! {"$id": channel_id},
        )?;
        {
            let mut update = transaction.prepare(
                "UPDATE movie_channel_item SET position = $position WHERE channel_id = $id AND item_id = $item",
            )?;
            for (at, item) in ordered_item_ids.iter().enumerate() {
                update.execute(named_params! {"$id": channel_id, "$position": at as i64, "$item": item.as_ref()})?;
            }
        }
        transaction.commit()?;
        Ok(())
    }

    /// Writes a movie channel's guide, for every manual channel that plays it, in place of what was there.
    pub fn replace_movie_channel_guide(&self, channel_id: &str, programmes: &[IptvProgramme]) -> Result<usize> {
        self.replace_manual_guide(&format!("{MOVIE_CHANNEL_GUIDE_PREFIX}{channel_id}"), programmes)
    }
}

fn insert_movie_channel_items(
    transaction: &Transaction,
    channel_id: &str,
    movies: &[MovieChannelItemInput],
    start: i64,
) -> rusqlite::Result<()> {
    let mut insert = transaction.prepare(
        "INSERT INTO movie_channel_item (channel_id, position, item_id, source_id, movie_id, extension, content_kind,
                                         title, poster_url, seconds)
         VALUES ($id, $position, $item, $source, $movie, $extension, $kind, $title, $poster, $seconds)",
    )?;
    for (at, movie) in movies.iter().enumerate() {
        insert.execute(named_params! {
            "$id": channel_id,
            "$position": start + at as i64,
            "$item": new_item_id(),
            "$source": movie.source_id,
            "$movie": movie.movie_id,
            "$extension": movie.extension,
            "$kind": movie.content_kind,
            "$title": movie.title,
            "$poster": movie.poster_url,
            "$seconds": movie.seconds.max(0),
        })?;
    }
    Ok(())
}

/// `Math.Max(0, x)` as the other application writes it: a NaN stays NaN.
fn max0(value: f64) -> f64 {
    if value < 0.0 {
        0.0
    } else {
        value
    }
}

/// A random version 4 identifier, as 32 lowercase hex digits without dashes.
pub(super) fn new_item_id() -> String {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let count = COUNTER.fetch_add(1, Ordering::Relaxed);
    let mut bytes = [0u8; 16];
    for (half, chunk) in bytes.chunks_mut(8).enumerate() {
        // Each RandomState is seeded from the system's random source.
        let mut hasher = RandomState::new().build_hasher();
        hasher.write_u64(count);
        hasher.write_usize(half);
        hasher.write_u128(
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_nanos(),
        );
        chunk.copy_from_slice(&hasher.finish().to_le_bytes());
    }
    bytes[6] = (bytes[6] & 0x0F) | 0x40;
    bytes[8] = (bytes[8] & 0x3F) | 0x80;
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}
