//! Movie channels: hand-picked films looping since the channel was created; the time since then, modulo the
//! total length, is the position. A separate copy of the playlist-channel schedule so neither breaks the other.

use anyhow::Result;
use chrono::{DateTime, TimeDelta, Utc};

use super::models::IptvProgramme;
use super::store::{IptvStore, MovieChannelItem, MovieChannelState};
use super::youtube_options::YoutubeChannelMode;
use super::youtube_schedule::{seconds, total_seconds, whole_seconds};

/// Where a movie channel is at a moment: which film, and how far into it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MovieChannelSpot {
    pub index: usize,
    pub offset: f64,
    pub left: f64,
}

/// Writes the guide from six hours ago to two days on.
pub fn write_guide(store: &IptvStore, state: &MovieChannelState) -> Result<usize> {
    let now = Utc::now();
    store.replace_movie_channel_guide(
        &state.channel_id,
        &programmes(
            &state.items,
            effective_epoch(state, now),
            now - TimeDelta::hours(6),
            now + TimeDelta::days(2),
            &state.title,
        ),
    )
}

pub fn locate(items: &[MovieChannelItem], epoch_utc: DateTime<Utc>, moment: DateTime<Utc>) -> MovieChannelSpot {
    let total: i64 = items.iter().map(|item| i64::from(item.seconds)).sum();
    if total <= 0 {
        return MovieChannelSpot { index: 0, offset: 0.0, left: 0.0 };
    }
    let mut into = total_seconds(moment - epoch_utc) % total as f64;
    if into < 0.0 {
        into += total as f64;
    }
    for (index, item) in items.iter().enumerate() {
        let length = f64::from(item.seconds);
        if into < length {
            return MovieChannelSpot { index, offset: into, left: length - into };
        }
        into -= length;
    }
    let last = items.len() - 1;
    MovieChannelSpot { index: last, offset: f64::from(items[last].seconds), left: 0.0 }
}

/// How far round the list a place is: the lengths of the films before the one named, and the offset into
/// it. A film no longer among them is the list's start.
pub fn loop_position(items: &[MovieChannelItem], item_id: &str, offset: f64) -> f64 {
    let mut before = 0.0;
    for item in items {
        if item.item_id == item_id {
            return before + offset.clamp(0.0, f64::from((item.seconds - 1).max(0)));
        }
        before += f64::from(item.seconds);
    }
    0.0
}

/// The start a schedule needs for a place to be where it is at a moment.
pub fn epoch_for(items: &[MovieChannelItem], item_id: &str, offset: f64, moment: DateTime<Utc>) -> DateTime<Utc> {
    moment - seconds(loop_position(items, item_id, offset))
}

/// The start a channel's schedule runs from now: its own for a channel on round the clock, and for one
/// that goes on from where it was left, the start that puts that place at this moment.
pub fn effective_epoch(state: &MovieChannelState, moment: DateTime<Utc>) -> DateTime<Utc> {
    if state.mode == YoutubeChannelMode::RESUME {
        epoch_for(&state.items, &state.resume_item, state.resume_offset, moment)
    } else {
        state.epoch_utc
    }
}

/// The channel's guide between two moments: each film as a programme, starting where the schedule starts it.
pub fn programmes(
    items: &[MovieChannelItem],
    epoch_utc: DateTime<Utc>,
    from: DateTime<Utc>,
    to: DateTime<Utc>,
    channel: &str,
) -> Vec<IptvProgramme> {
    let mut programmes = Vec::new();
    if items.is_empty() || items.iter().all(|item| item.seconds <= 0) || to <= from {
        return programmes;
    }
    let spot = locate(items, epoch_utc, from);
    // Whole seconds, as the guide keeps them.
    let mut start = whole_seconds(from - seconds(spot.offset));
    let mut index = spot.index;
    while start < to && programmes.len() < 5_000 {
        let item = &items[index];
        let end = start + TimeDelta::seconds(i64::from(item.seconds));
        if item.seconds > 0 {
            programmes.push(IptvProgramme {
                start_utc: start,
                end_utc: end,
                title: item.title.clone(),
                description: channel.to_owned(),
            });
        }
        start = end;
        index = (index + 1) % items.len();
    }
    programmes
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(id: &str, seconds: i32) -> MovieChannelItem {
        MovieChannelItem {
            item_id: id.into(),
            source_id: 1,
            movie_id: format!("m{id}"),
            extension: "mkv".into(),
            content_kind: "movie".into(),
            title: format!("Film {id}"),
            poster_url: String::new(),
            seconds,
        }
    }

    fn at(seconds: i64) -> DateTime<Utc> {
        DateTime::from_timestamp(1_700_000_000 + seconds, 0).unwrap()
    }

    #[test]
    fn resume_mode_puts_the_place_at_now() {
        let state = MovieChannelState {
            channel_id: "c".into(),
            title: "Films".into(),
            epoch_utc: at(0),
            items: vec![item("a", 3600), item("b", 5400)],
            mode: YoutubeChannelMode::RESUME,
            resume_item: "b".into(),
            resume_offset: 60.0,
        };
        let epoch = effective_epoch(&state, at(100_000));
        assert_eq!(locate(&state.items, epoch, at(100_000)), MovieChannelSpot { index: 1, offset: 60.0, left: 5340.0 });
        let live = MovieChannelState { mode: YoutubeChannelMode::LIVE, ..state.clone() };
        assert_eq!(effective_epoch(&live, at(100_000)), at(0));

        let guide = programmes(&state.items, epoch, at(100_000), at(100_000 + 9000), &state.title);
        assert_eq!(guide[0].start_utc, at(100_000 - 60));
        assert_eq!(guide[0].title, "Film b");
        assert_eq!(guide[1].title, "Film a");
        assert_eq!(guide[0].description, "Films");
    }

    #[test]
    fn series_episode_by_kind() {
        let mut episode = item("e", 10);
        episode.content_kind = "Series".into();
        assert!(episode.is_series_episode());
        assert!(!item("m", 10).is_series_episode());
    }
}
