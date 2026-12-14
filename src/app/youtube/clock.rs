//! Playlist channel clock. Both play modes reduce to a schedule start time: round-the-clock keeps a fixed one;
//! resume derives it from the saved position and follows playback. Skips and seeks shift it persistently.

use std::time::{Duration, Instant};

use alptra_engine::iptv::store::{IptvStore, YoutubeChannelState};
use alptra_engine::iptv::youtube_options::YoutubeChannelMode;
use alptra_engine::iptv::youtube_schedule::{self, YoutubeSpot};
use chrono::{DateTime, TimeDelta, Utc};
use gpui::Context;

use super::super::tv;
use super::super::AlptraApp;

const SAVE_EVERY: Duration = Duration::from_secs(5);
/// Redraw the guide once seeking stops; a held seek key moves the clock several times a second.
const GUIDE_AFTER: Duration = Duration::from_millis(800);

#[derive(Default)]
pub struct Clock {
    pub epoch: DateTime<Utc>,
    /// Playlist the clock runs for; another playlist, or the same one reopened, restarts it.
    pub playlist: Option<String>,
    /// Resume mode: position to open at, held while the video is resolved and opened.
    pub anchor: Option<(String, f64)>,
    saved_at: Option<Instant>,
    /// Last saved position (playlist, video, whole seconds), so it is not rewritten.
    written: Option<(String, String, i64)>,
    /// After a skip the player takes a moment to catch up; the clock ignores it until then.
    pub held_until: Option<Instant>,
    /// A position chosen in the channel settings is kept instead of being overwritten on leave.
    pub keep_stored_place: bool,
    guide_serial: u64,
}

impl Clock {
    pub fn held(&self) -> bool {
        self.held_until.is_some_and(|until| Instant::now() < until)
    }
}

pub fn seconds(value: f64) -> TimeDelta {
    TimeDelta::microseconds((value * 1e6).round() as i64)
}

impl AlptraApp {
    /// Starts the clock for a channel being opened; an already running channel keeps its own.
    pub(super) fn start_clock(&mut self, state: &YoutubeChannelState) {
        let now = Utc::now();
        let clock = &mut self.youtube.clock;
        if clock.playlist.as_deref() != Some(state.playlist_id.as_str()) {
            clock.playlist = Some(state.playlist_id.clone());
            clock.epoch = youtube_schedule::effective_epoch(state, now);
        }
        clock.anchor = if state.mode == YoutubeChannelMode::RESUME && !state.videos.is_empty() {
            let spot = youtube_schedule::locate(&state.videos, clock.epoch, now);
            Some((state.videos[spot.index].id.clone(), spot.offset))
        } else {
            None
        };
    }

    /// Current position: the anchor while a resumed channel opens, otherwise the clock.
    pub(super) fn spot_now(&self, state: &YoutubeChannelState) -> YoutubeSpot {
        let now = Utc::now();
        let epoch = match &self.youtube.clock.anchor {
            Some((video, offset)) => youtube_schedule::epoch_for(&state.videos, video, *offset, now),
            None => self.youtube.clock.epoch,
        };
        youtube_schedule::locate(&state.videos, epoch, now)
    }

    /// Position by the running clock.
    pub(super) fn clock_spot(&self, state: &YoutubeChannelState) -> YoutubeSpot {
        youtube_schedule::locate(&state.videos, self.youtube.clock.epoch, Utc::now())
    }

    /// A video started at an offset: sets a resumed channel's clock from it and releases the anchor.
    pub(super) fn video_started(&mut self, state: &YoutubeChannelState, video_id: &str, offset: f64) {
        if state.mode != YoutubeChannelMode::RESUME {
            return;
        }
        self.youtube.clock.anchor = None;
        self.youtube.clock.epoch = youtube_schedule::epoch_for(&state.videos, video_id, offset, Utc::now());
    }

    /// Every second: a resumed channel's clock follows playback and its position is saved periodically.
    pub(super) fn tick_clock(&mut self) {
        let generation = self.tv.generation();
        let Some(on_air) = self.youtube.on_air.clone() else { return };
        if on_air.state.mode != YoutubeChannelMode::RESUME
            || on_air.generation != generation
            || self.youtube.changing_video
            || self.youtube.opening_switch == Some(generation)
        {
            return;
        }
        let playing = self.tv.player.as_ref().is_some_and(|p| p.player.state() == alptra_player::State::Playing);
        if playing && !self.youtube.clock.held() {
            if let Some(at) = self.picture_position() {
                self.youtube.clock.epoch =
                    youtube_schedule::epoch_for(&on_air.state.videos, &on_air.video_id, at, Utc::now());
            }
        }
        if self.youtube.clock.saved_at.is_none_or(|at| at.elapsed() >= SAVE_EVERY) {
            self.save_place();
        }
    }

    /// Saves a resumed channel's position: the current video and the playback offset.
    pub(super) fn save_place(&mut self) {
        let Some(on_air) = self.youtube.on_air.clone() else { return };
        if on_air.state.mode != YoutubeChannelMode::RESUME || !self.tv.playing() {
            return;
        }
        let offset = if self.youtube.clock.held() {
            self.clock_spot(&on_air.state).offset
        } else {
            match self.picture_position() {
                Some(at) => at,
                None => return,
            }
        };
        self.youtube.clock.saved_at = Some(Instant::now());
        let place = (on_air.playlist_id.clone(), on_air.video_id.clone(), offset.floor() as i64);
        if self.youtube.clock.written.as_ref() == Some(&place) {
            return;
        }
        self.youtube.clock.written = Some(place);
        let (playlist, video) = (on_air.playlist_id, on_air.video_id);
        self.tv.write(move || IptvStore::open(None)?.set_youtube_resume(&playlist, &video, offset), "keeping the youtube place");
    }

    /// Leaving the channel: saves its position and stops the clock.
    pub(super) fn stop_clock(&mut self) {
        if !self.youtube.clock.keep_stored_place {
            self.save_place();
        }
        let clock = &mut self.youtube.clock;
        clock.keep_stored_place = false;
        clock.playlist = None;
        clock.anchor = None;
    }

    /// A skip or seek moved the channel: shifts its start; a round-the-clock channel persists the new start.
    pub(super) fn move_clock(&mut self, seconds_moved: f64, cx: &mut Context<Self>) {
        let Some(on_air) = self.youtube.on_air.clone() else { return };
        if seconds_moved == 0.0 {
            return;
        }
        self.youtube.clock.epoch -= seconds(seconds_moved);
        self.youtube.clock.held_until = Some(Instant::now() + Duration::from_secs(3));
        // The prefetched next video was prepared for a time that has moved.
        self.forget_preparation();
        if on_air.state.mode == YoutubeChannelMode::LIVE {
            let (playlist, epoch) = (on_air.playlist_id.clone(), self.youtube.clock.epoch);
            self.tv.write(move || IptvStore::open(None)?.set_youtube_epoch(&playlist, epoch), "keeping the youtube schedule");
        }
        self.youtube.clock.guide_serial += 1;
        let serial = self.youtube.clock.guide_serial;
        tv::after(cx, GUIDE_AFTER, move |app, cx| {
            if app.youtube.clock.guide_serial == serial {
                app.write_guide_now(cx);
            }
        });
    }

    /// Guide of the on-screen channel from its current clock, and the programme shown under it.
    fn write_guide_now(&mut self, cx: &mut Context<Self>) {
        let Some(on_air) = self.youtube.on_air.clone() else { return };
        let epoch = self.youtube.clock.epoch;
        let now = Utc::now();
        let programmes = youtube_schedule::programmes(
            &on_air.state.videos,
            epoch,
            now - TimeDelta::hours(6),
            now + TimeDelta::days(2),
            &on_air.state.title,
        );
        let playlist = on_air.playlist_id;
        tv::work(
            cx,
            move || -> anyhow::Result<()> {
                IptvStore::open(None)?.replace_youtube_guide(&playlist, &programmes)?;
                Ok(())
            },
            |app, written, cx| match written {
                Ok(()) => app.refresh_programme_shown(cx),
                Err(e) => log::info!("youtube: the moved guide could not be written: {e}"),
            },
        );
    }

    /// Refreshes what is on for every channel in the list and on the bar for the on-screen channel.
    pub(super) fn refresh_programme_shown(&mut self, cx: &mut Context<Self>) {
        self.reload_lists(None, cx);
        if let Some(row) = self.tv.current.clone().filter(|_| !self.tv.opening) {
            self.fill_banner_guide(&row, cx);
        }
    }
}
