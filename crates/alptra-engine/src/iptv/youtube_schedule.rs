//! Plays a playlist as a channel that never stopped: videos loop from the moment it was added, watched or not;
//! the time since then, modulo the playlist's length, is the position.

use chrono::{DateTime, TimeDelta, Utc};

use super::models::IptvProgramme;
use super::store::YoutubeChannelState;
use super::youtube::YoutubeVideo;
use super::youtube_options::YoutubeChannelMode;

/// Where a playlist channel is at a moment: which video, and how far into it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct YoutubeSpot {
    pub index: usize,
    pub offset: f64,
    pub left: f64,
}

pub fn locate(videos: &[YoutubeVideo], epoch_utc: DateTime<Utc>, moment: DateTime<Utc>) -> YoutubeSpot {
    let total: i64 = videos.iter().map(|video| i64::from(video.seconds)).sum();
    if total <= 0 {
        return YoutubeSpot { index: 0, offset: 0.0, left: 0.0 };
    }
    let mut into = total_seconds(moment - epoch_utc) % total as f64;
    if into < 0.0 {
        into += total as f64;
    }
    for (index, video) in videos.iter().enumerate() {
        let length = f64::from(video.seconds);
        if into < length {
            return YoutubeSpot { index, offset: into, left: length - into };
        }
        into -= length;
    }
    let last = videos.len() - 1;
    YoutubeSpot { index: last, offset: f64::from(videos[last].seconds), left: 0.0 }
}

/// How far round the playlist a place is: the lengths of the videos before the one named, and the offset
/// into it. A video no longer among them is the playlist's start.
pub fn loop_position(videos: &[YoutubeVideo], video_id: &str, offset: f64) -> f64 {
    let mut before = 0.0;
    for video in videos {
        if video.id == video_id {
            return before + offset.clamp(0.0, f64::from((video.seconds - 1).max(0)));
        }
        before += f64::from(video.seconds);
    }
    0.0
}

/// The start a schedule needs for a place to be where it is at a moment.
pub fn epoch_for(videos: &[YoutubeVideo], video_id: &str, offset: f64, moment: DateTime<Utc>) -> DateTime<Utc> {
    moment - seconds(loop_position(videos, video_id, offset))
}

/// The start a channel's schedule runs from now: its own for a channel on round the clock, and for one
/// that goes on from where it was left, the start that puts that place at this moment.
pub fn effective_epoch(state: &YoutubeChannelState, moment: DateTime<Utc>) -> DateTime<Utc> {
    if state.mode == YoutubeChannelMode::RESUME {
        epoch_for(&state.videos, &state.resume_video, state.resume_offset, moment)
    } else {
        state.epoch_utc
    }
}

/// The channel's guide between two moments: each video as a programme, starting where the schedule starts
/// it. `channel` is the description of every programme ("YouTube" where there is nothing better).
pub fn programmes(
    videos: &[YoutubeVideo],
    epoch_utc: DateTime<Utc>,
    from: DateTime<Utc>,
    to: DateTime<Utc>,
    channel: &str,
) -> Vec<IptvProgramme> {
    let mut programmes = Vec::new();
    if videos.is_empty() || videos.iter().all(|video| video.seconds <= 0) || to <= from {
        return programmes;
    }
    let spot = locate(videos, epoch_utc, from);
    // Whole seconds, as the guide keeps them.
    let mut start = whole_seconds(from - seconds(spot.offset));
    let mut index = spot.index;
    while start < to && programmes.len() < 5_000 {
        let video = &videos[index];
        let end = start + TimeDelta::seconds(i64::from(video.seconds));
        if video.seconds > 0 {
            programmes.push(IptvProgramme {
                start_utc: start,
                end_utc: end,
                title: video.title.clone(),
                description: channel.to_owned(),
            });
        }
        start = end;
        index = (index + 1) % videos.len();
    }
    programmes
}

/// A span in seconds with its fraction, to the tenth of a microsecond the other application counts in.
pub(crate) fn total_seconds(span: TimeDelta) -> f64 {
    match span.num_nanoseconds() {
        Some(nanos) => nanos as f64 / 1e9,
        None => span.num_milliseconds() as f64 / 1e3,
    }
}

pub(crate) fn seconds(value: f64) -> TimeDelta {
    if !value.is_finite() {
        return TimeDelta::zero();
    }
    TimeDelta::microseconds((value * 1e6).round() as i64)
}

/// The second a moment falls in.
pub(crate) fn whole_seconds(moment: DateTime<Utc>) -> DateTime<Utc> {
    DateTime::from_timestamp(moment.timestamp(), 0).unwrap_or(moment)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn video(id: &str, seconds: i32) -> YoutubeVideo {
        YoutubeVideo { id: id.into(), title: format!("Video {id}"), seconds }
    }

    fn at(seconds: i64) -> DateTime<Utc> {
        DateTime::from_timestamp(1_700_000_000 + seconds, 0).unwrap()
    }

    #[test]
    fn locates_round_and_round() {
        let videos = [video("a", 100), video("b", 50)];
        assert_eq!(locate(&videos, at(0), at(120)), YoutubeSpot { index: 1, offset: 20.0, left: 30.0 });
        assert_eq!(locate(&videos, at(0), at(150 * 3 + 10)), YoutubeSpot { index: 0, offset: 10.0, left: 90.0 });
        // Before the start, counted backwards round the loop.
        assert_eq!(locate(&videos, at(0), at(-10)), YoutubeSpot { index: 1, offset: 40.0, left: 10.0 });
        assert_eq!(locate(&[video("a", 0)], at(0), at(5)), YoutubeSpot { index: 0, offset: 0.0, left: 0.0 });
    }

    #[test]
    fn loop_position_and_epoch() {
        let videos = [video("a", 100), video("b", 50)];
        assert_eq!(loop_position(&videos, "b", 10.0), 110.0);
        assert_eq!(loop_position(&videos, "b", 500.0), 149.0);
        assert_eq!(loop_position(&videos, "gone", 10.0), 0.0);
        let epoch = epoch_for(&videos, "b", 10.0, at(1000));
        assert_eq!(epoch, at(890));
        assert_eq!(locate(&videos, epoch, at(1000)).index, 1);
    }

    #[test]
    fn programmes_cover_the_span_in_whole_seconds() {
        let videos = [video("a", 100), video("skip", 0), video("b", 50)];
        let from = at(120) + TimeDelta::milliseconds(500);
        let list = programmes(&videos, at(0), from, at(400), "Channel");
        assert_eq!(list[0].start_utc, at(100));
        assert_eq!(list[0].title, "Video b");
        assert_eq!(list[1].start_utc, at(150));
        assert_eq!(list[1].title, "Video a");
        assert_eq!(list.last().unwrap().end_utc, at(400));
        assert!(list.iter().all(|p| p.description == "Channel" && p.end_utc > p.start_utc));
        assert!(programmes(&videos, at(0), at(10), at(10), "x").is_empty());
        assert!(programmes(&[video("z", 0)], at(0), at(0), at(10), "x").is_empty());
    }
}
