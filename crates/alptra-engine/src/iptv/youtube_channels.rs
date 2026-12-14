//! Keeps the playlist channels: reads a playlist again once a day, and writes the guide its schedule makes,
//! from a little before now to two days on.

use std::path::Path;
use std::sync::atomic::AtomicBool;

use anyhow::Result;
use chrono::{TimeDelta, Utc};

use super::models::IptvError;
use super::store::{IptvStore, YoutubeChannelState};
use super::youtube;
use super::youtube_schedule;

pub const REFRESH_AGE: TimeDelta = TimeDelta::hours(20);

/// Reads a playlist and keeps it; the schedule's start is kept from its first reading.
pub fn refresh(playlist_id: &str, database_path: Option<&Path>, cancel: &AtomicBool) -> Result<YoutubeChannelState> {
    let playlist = youtube::get_playlist(playlist_id, cancel)?;
    let store = IptvStore::open(database_path)?;
    let state = store.save_youtube_playlist(&playlist, Utc::now())?;
    write_guide(&store, &state)?;
    Ok(state)
}

/// Writes the guide from six hours ago to two days on.
pub fn write_guide(store: &IptvStore, state: &YoutubeChannelState) -> Result<usize> {
    let now = Utc::now();
    store.replace_youtube_guide(
        &state.playlist_id,
        &youtube_schedule::programmes(
            &state.videos,
            youtube_schedule::effective_epoch(state, now),
            now - TimeDelta::hours(6),
            now + TimeDelta::days(2),
            &state.title,
        ),
    )
}

/// Reads again the playlists read longer ago than `age`, and writes every playlist channel's guide on from
/// now. One that cannot be read keeps its videos and its schedule.
pub fn refresh_due(
    age: TimeDelta,
    log: Option<&dyn Fn(&str)>,
    database_path: Option<&Path>,
    cancel: &AtomicBool,
) -> Result<()> {
    let ids = IptvStore::open(database_path)?.youtube_playlist_ids()?;
    for id in ids {
        let Some(state) = IptvStore::open(database_path)?.youtube_channel(&id)? else {
            continue;
        };
        if Utc::now() - state.refreshed_utc >= age {
            match refresh(&id, database_path, cancel) {
                Ok(_) => {
                    if let Some(log) = log {
                        log(&format!("youtube playlist {id} read again"));
                    }
                    continue;
                }
                Err(error) => match error.downcast_ref::<IptvError>() {
                    Some(failure) => {
                        if let Some(log) = log {
                            log(&format!("youtube playlist {id} could not be read again: {}", failure.spelled()));
                        }
                    }
                    None => return Err(error),
                },
            }
        }
        write_guide(&IptvStore::open(database_path)?, &state)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::iptv::youtube::YoutubeVideo;

    #[test]
    fn writes_the_guide_of_playlists_not_yet_due() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("iptv.db");
        {
            let store = IptvStore::open(Some(&path)).unwrap();
            store.add_manual_channel("Lofi", "https://example.invalid/p", "", "", "", "youtube:PL1").unwrap();
            let playlist = youtube::YoutubePlaylist {
                id: "PL1".into(),
                title: "Lofi".into(),
                channel: String::new(),
                logo_url: String::new(),
                videos: vec![YoutubeVideo { id: "v1".into(), title: "One".into(), seconds: 600 }],
            };
            store.save_youtube_playlist(&playlist, Utc::now()).unwrap();
        }
        let lines = std::cell::RefCell::new(Vec::new());
        let log = |line: &str| lines.borrow_mut().push(line.to_owned());
        refresh_due(TimeDelta::days(365), Some(&log), Some(&path), &AtomicBool::new(false)).unwrap();
        assert!(lines.borrow().is_empty());

        let store = IptvStore::open(Some(&path)).unwrap();
        let source = store.sources().unwrap()[0].id;
        let guide = store.schedule(source, "youtube:PL1", Utc::now()).unwrap();
        assert!(guide.len() >= 280);
        assert_eq!(guide[0].title, "One");
        assert_eq!(guide[0].description, "Lofi");
    }
}
