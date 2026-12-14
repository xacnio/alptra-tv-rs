//! Film channels: films from the playlist accounts played back to back as a continuous channel. Each film's
//! URL is rebuilt from its account's current sign-in; unknown lengths are learnt from the player.

use std::rc::Rc;
use std::time::{Duration, Instant};

use alptra_engine::iptv::movie_channels::{self, MovieChannelSpot};
use alptra_engine::iptv::store::{IptvStore, MovieChannelItem, MovieChannelState};
use alptra_engine::iptv::xtream::XtreamClient;
use alptra_engine::iptv::youtube_options::YoutubeChannelMode;
use alptra_engine::iptv::IptvChannel;
use alptra_player::{Event, State};
use chrono::{DateTime, TimeDelta, Utc};
use gpui::Context;

use super::super::playback::Source;
use super::super::seek::{SeekOwner, SeekState};
use super::super::tv;
use super::clock::seconds;
use super::media::escape;
use super::{AlptraApp, MovieOnAir};
use crate::i18n::t;

const MOST_ATTEMPTS: usize = 12;
const SAVE_EVERY: Duration = Duration::from_secs(5);
const GUIDE_AFTER: Duration = Duration::from_millis(800);
/// An account allowing one stream at a time gets this long to release the previous one.
const SINGLE_CONNECTION_PAUSE: Duration = Duration::from_millis(700);

/// A film being opened.
pub struct MovieOpening {
    channel_id: String,
    channel: IptvChannel,
    state: Rc<MovieChannelState>,
    generation: u64,
    attempts: usize,
    serial: u64,
    index: usize,
    item_id: String,
    offset: f64,
}

#[derive(Default)]
pub struct MovieClock {
    epoch: DateTime<Utc>,
    channel: Option<String>,
    /// Resume mode: position to open at while the film is resolved and opened.
    anchor: Option<(String, f64)>,
    /// A skip opens this film at this position regardless of the clock, until it starts.
    forced: Option<(String, f64)>,
    saved_at: Option<Instant>,
    guide_serial: u64,
    /// A position chosen in the channel settings is kept instead of being overwritten on leave.
    pub keep_stored_place: bool,
}

impl AlptraApp {
    pub(super) fn open_movie_channel(&mut self, channel: IptvChannel, channel_id: String, generation: u64, cx: &mut Context<Self>) {
        self.tv.stage_text = t("Opening the channel").into();
        cx.notify();
        let id = channel_id.clone();
        tv::work(
            cx,
            move || IptvStore::open(None).and_then(|store| store.movie_channel(&id)),
            move |app, state, cx| {
                if app.tv.generation() != generation {
                    return;
                }
                let state = match state {
                    Ok(Some(state)) if !state.items.is_empty() => state,
                    other => {
                        if let Err(e) = other {
                            log::info!("movie channel: could not be read: {e}");
                        }
                        app.show_message(t("The channel could not be opened"), t("This channel has no films left in it."), cx);
                        return;
                    }
                };
                app.start_movie_clock(&state);
                let opening = MovieOpening {
                    channel_id,
                    channel,
                    state: Rc::new(state),
                    generation,
                    attempts: 0,
                    serial: 0,
                    index: 0,
                    item_id: String::new(),
                    offset: 0.0,
                };
                app.try_movie_item(opening, cx);
            },
        );
    }

    /// The film the schedule is on, or the next one that plays this time.
    fn try_movie_item(&mut self, mut opening: MovieOpening, cx: &mut Context<Self>) {
        if opening.generation != self.tv.generation() {
            return;
        }
        let state = opening.state.clone();
        while opening.attempts < state.items.len().min(MOST_ATTEMPTS) {
            opening.attempts += 1;
            let spot = self.movie_spot_now(&state);
            let item = &state.items[spot.index];
            if self.youtube.movie_refused.contains(&item.item_id) && self.youtube.movie_refused.len() < state.items.len() {
                // Skipped this time; otherwise the schedule would stay on it.
                self.youtube.movie_clock.epoch -= TimeDelta::seconds(i64::from(item.seconds.max(1)));
                self.youtube.movie_clock.anchor = None;
                continue;
            }
            let Some((url, single)) = self.movie_item_url(item) else {
                log::info!("movie channel: {} has no account any more", item.title);
                self.youtube.movie_refused.insert(item.item_id.clone());
                continue;
            };
            opening.index = spot.index;
            opening.item_id = item.item_id.clone();
            opening.offset = spot.offset;
            let options = self.player_options(Some(&opening.channel), false);
            let generation = opening.generation;
            self.tv.picture_ready = false;
            self.tv.opening = true;
            if single && self.tv.player.is_some() {
                // One stream at a time: release the previous one before requesting the next.
                self.drop_player();
                self.youtube.movie_opening = Some(opening);
                tv::after(cx, SINGLE_CONNECTION_PAUSE, move |app, cx| {
                    if app.tv.generation() != generation {
                        return;
                    }
                    if app.youtube.movie_opening.is_some() {
                        app.start_player(Source::Url(url), options, generation, cx);
                        let serial = app.tv.player_serial;
                        if let Some(opening) = app.youtube.movie_opening.as_mut() {
                            opening.serial = serial;
                        }
                    }
                });
                return;
            }
            self.start_player(Source::Url(url), options, generation, cx);
            opening.serial = self.tv.player_serial;
            self.youtube.movie_opening = Some(opening);
            return;
        }
        self.youtube.movie_opening = None;
        self.youtube.movie_changing = false;
        // Not in the string table; falls back to English.
        self.show_message(t("The channel could not be opened"), t("No item of this channel could be played."), cx);
    }

    /// A film's playback URL from its account's current sign-in, and whether the account allows only one stream.
    fn movie_item_url(&self, item: &MovieChannelItem) -> Option<(String, bool)> {
        let source = self.tv.lists.sources.iter().find(|s| s.id == item.source_id)?;
        let client = XtreamClient::new(ureq::Agent::new(), &source.url, &source.username, &source.password);
        let kind = if item.is_series_episode() { "series" } else { "movie" };
        let url = format!(
            "{}/{kind}/{}/{}/{}.{}",
            client.server(),
            escape(&source.username),
            escape(&source.password),
            item.movie_id,
            item.extension
        );
        Some((url, source.single_connection))
    }

    /// Player events on a film channel; true when this is one.
    pub(super) fn movie_player_event(&mut self, event: &Event, cx: &mut Context<Self>) -> bool {
        let generation = self.tv.generation();
        let serial = self.tv.player.as_ref().map_or(0, |p| p.serial);
        if self.youtube.movie_opening.as_ref().is_some_and(|o| o.generation == generation && o.serial == serial) {
            return self.movie_opening_event(event, cx);
        }
        let Some(on_air) = self.youtube.movie.clone().filter(|m| m.generation == generation) else { return false };
        if let Event::State(state @ (State::Ended | State::Error(_))) = event {
            if !self.tv.paused && !self.youtube.movie_changing {
                let ended = matches!(state, State::Ended);
                log::info!("movie channel: {} {}; following the schedule", on_air.item_id, if ended { "ended" } else { "failed" });
                self.youtube.movie_changing = true;
                if ended && on_air.state.items.len() > 1 {
                    // On to the next film from its start; the clock follows.
                    self.aim_movie(&on_air, 1, cx);
                }
                self.reopen_movie_channel(on_air, cx);
            }
            return true;
        }
        false
    }

    fn movie_opening_event(&mut self, event: &Event, cx: &mut Context<Self>) -> bool {
        match event {
            Event::Opened(info) => {
                let Some(opening) = self.youtube.movie_opening.take() else { return false };
                let item = opening.state.items[opening.index].clone();
                let duration = info.duration.filter(|d| *d > 0.0).unwrap_or(f64::from(item.seconds));
                let mut offset = opening.offset;
                if duration > 0.0 {
                    offset = offset.min((duration - 1.0).max(0.0));
                }
                if offset >= 1.0 && !self.tv.player.as_ref().is_some_and(|p| p.player.seek(offset)) {
                    log::info!("movie channel: {} could not seek to {offset:.0} s; from its start", item.title);
                    offset = 0.0;
                }
                log::info!(
                    "switch {}: movie channel {} item {}/{} {} from {offset:.0} s",
                    opening.generation,
                    opening.channel_id,
                    opening.index + 1,
                    opening.state.items.len(),
                    item.title
                );
                self.youtube.movie = Some(MovieOnAir {
                    channel_id: opening.channel_id.clone(),
                    channel: opening.channel.clone(),
                    state: opening.state.clone(),
                    generation: opening.generation,
                    index: opening.index,
                    item_id: item.item_id.clone(),
                });
                self.youtube.movie_changing = false;
                self.movie_item_started(&opening.state, &item.item_id, offset);
                self.take_timeline(SeekOwner::MovieChannel, (duration > 0.0).then_some(duration));
                self.heal_movie_duration(&opening.channel_id, &item, info.duration);
                false
            }
            Event::State(State::Error(message)) => {
                let Some(opening) = self.youtube.movie_opening.take() else { return true };
                log::info!("movie channel: {} did not open: {message}", opening.item_id);
                self.youtube.movie_refused.insert(opening.item_id.clone());
                self.try_movie_item(opening, cx);
                true
            }
            Event::State(State::Ended) => true,
            _ => false,
        }
    }

    /// Reopens the channel at its schedule position, in the same switch.
    fn reopen_movie_channel(&mut self, on_air: MovieOnAir, cx: &mut Context<Self>) {
        if on_air.generation != self.tv.generation() {
            return;
        }
        self.tv.stage_text = t("Opening the channel").into();
        self.start_movie_clock(&on_air.state);
        let opening = MovieOpening {
            channel_id: on_air.channel_id,
            channel: on_air.channel,
            state: on_air.state,
            generation: on_air.generation,
            attempts: 0,
            serial: 0,
            index: 0,
            item_id: String::new(),
            offset: 0.0,
        };
        self.try_movie_item(opening, cx);
    }

    /// Previous or next film: the clock jumps to its start and holds it there.
    pub(super) fn skip_movie(&mut self, step: i32, cx: &mut Context<Self>) {
        let generation = self.tv.generation();
        let Some(on_air) = self.youtube.movie.clone().filter(|m| m.generation == generation) else { return };
        if self.youtube.movie_changing || self.youtube.movie_opening.is_some() {
            return;
        }
        // Lengths may have been learnt since opening: recompute the schedule.
        let id = on_air.channel_id.clone();
        self.youtube.movie_changing = true;
        tv::work(
            cx,
            move || IptvStore::open(None).and_then(|store| store.movie_channel(&id)).ok().flatten(),
            move |app, fresh, cx| {
                if app.tv.generation() != generation {
                    return;
                }
                let on_air = match fresh {
                    Some(state) if !state.items.is_empty() => MovieOnAir { state: Rc::new(state), ..on_air },
                    _ => on_air,
                };
                let Some(title) = app.aim_movie(&on_air, step, cx) else {
                    app.youtube.movie_changing = false;
                    return;
                };
                log::info!("movie channel: {} film: {title}", if step < 0 { "previous" } else { "next" });
                app.tv.paused = false;
                app.show_controls(None, cx);
                app.reopen_movie_channel(on_air, cx);
            },
        );
    }

    /// Moves the clock to the start of the film `step` away from the current one; returns its title.
    fn aim_movie(&mut self, on_air: &MovieOnAir, step: i32, cx: &mut Context<Self>) -> Option<String> {
        let items = &on_air.state.items;
        let count = items.len();
        let current = items.iter().position(|item| item.item_id == on_air.item_id)?;
        if count < 2 {
            return None;
        }
        let target = &items[(current + count + if step < 0 { count - 1 } else { 1 }) % count];
        let clock = &mut self.youtube.movie_clock;
        clock.epoch = movie_channels::epoch_for(items, &target.item_id, 0.0, Utc::now());
        clock.anchor = (on_air.state.mode == YoutubeChannelMode::RESUME).then(|| (target.item_id.clone(), 0.0));
        clock.forced = Some((target.item_id.clone(), 0.0));
        if on_air.state.mode == YoutubeChannelMode::LIVE {
            let (id, epoch) = (on_air.channel_id.clone(), clock.epoch);
            self.tv.write(move || IptvStore::open(None)?.set_movie_channel_epoch(&id, epoch), "keeping the movie schedule");
        }
        let title = target.title.clone();
        self.write_movie_guide_later(cx);
        Some(title)
    }

    /// A film's length learnt from the player once, stored where it was unknown or wrong.
    fn heal_movie_duration(&mut self, channel_id: &str, item: &MovieChannelItem, duration: Option<f64>) {
        if !self.youtube.movie_healed.insert(item.item_id.clone()) {
            return;
        }
        let Some(seconds) = duration.map(|d| d as i32).filter(|s| *s > 0) else { return };
        if (seconds - item.seconds).abs() < 2 {
            return;
        }
        log::info!("movie channel: {} is {seconds} s long, not {}", item.title, item.seconds);
        let (id, item_id) = (channel_id.to_owned(), item.item_id.clone());
        self.tv.write(
            move || {
                let store = IptvStore::open(None)?;
                store.update_movie_channel_item_seconds(&id, &item_id, seconds)?;
                if let Some(state) = store.movie_channel(&id)? {
                    movie_channels::write_guide(&store, &state)?;
                }
                Ok(())
            },
            "keeping a film's length",
        );
    }

    pub(super) fn leave_movie_channel(&mut self) {
        self.stop_movie_clock();
        self.youtube.movie = None;
        self.youtube.movie_opening = None;
        self.youtube.movie_changing = false;
        self.youtube.movie_refused.clear();
        self.youtube.movie_healed.clear();
        if self.seek.owner == Some(SeekOwner::MovieChannel) {
            self.seek = SeekState::default();
        }
    }

    // --- clock ---

    fn start_movie_clock(&mut self, state: &MovieChannelState) {
        let now = Utc::now();
        let clock = &mut self.youtube.movie_clock;
        if clock.channel.as_deref() != Some(state.channel_id.as_str()) {
            clock.channel = Some(state.channel_id.clone());
            clock.epoch = movie_channels::effective_epoch(state, now);
        }
        clock.anchor = if state.mode == YoutubeChannelMode::RESUME {
            let spot = movie_channels::locate(&state.items, clock.epoch, now);
            Some((state.items[spot.index].item_id.clone(), spot.offset))
        } else {
            None
        };
    }

    fn movie_spot_now(&mut self, state: &MovieChannelState) -> MovieChannelSpot {
        let clock = &mut self.youtube.movie_clock;
        if let Some((item_id, offset)) = clock.forced.clone() {
            if let Some(index) = state.items.iter().position(|item| item.item_id == item_id) {
                let length = f64::from(state.items[index].seconds);
                let offset = offset.clamp(0.0, (length - 1.0).max(0.0));
                return MovieChannelSpot { index, offset, left: (length - offset).max(0.0) };
            }
            clock.forced = None;
        }
        let now = Utc::now();
        let epoch = match &clock.anchor {
            Some((item_id, offset)) => movie_channels::epoch_for(&state.items, item_id, *offset, now),
            None => clock.epoch,
        };
        movie_channels::locate(&state.items, epoch, now)
    }

    fn movie_item_started(&mut self, state: &MovieChannelState, item_id: &str, offset: f64) {
        let clock = &mut self.youtube.movie_clock;
        if clock.forced.as_ref().is_some_and(|(id, _)| id == item_id) {
            clock.forced = None;
        }
        if state.mode != YoutubeChannelMode::RESUME {
            return;
        }
        clock.anchor = None;
        clock.epoch = movie_channels::epoch_for(&state.items, item_id, offset, Utc::now());
    }

    /// Every second: a resumed channel's clock follows playback; its position is saved periodically.
    pub(super) fn tick_movie_clock(&mut self) {
        let Some(on_air) = self.youtube.movie.clone() else { return };
        if on_air.state.mode != YoutubeChannelMode::RESUME
            || on_air.generation != self.tv.generation()
            || self.youtube.movie_changing
        {
            return;
        }
        let playing = self.tv.player.as_ref().is_some_and(|p| p.player.state() == State::Playing);
        if playing {
            if let Some(at) = self.picture_position() {
                self.youtube.movie_clock.epoch = movie_channels::epoch_for(&on_air.state.items, &on_air.item_id, at, Utc::now());
            }
        }
        if self.youtube.movie_clock.saved_at.is_none_or(|at| at.elapsed() >= SAVE_EVERY) {
            self.save_movie_place();
        }
    }

    fn save_movie_place(&mut self) {
        let Some(on_air) = self.youtube.movie.clone() else { return };
        let playing = self.tv.player.as_ref().is_some_and(|p| matches!(p.player.state(), State::Playing | State::Paused));
        if on_air.state.mode != YoutubeChannelMode::RESUME || !playing {
            return;
        }
        let Some(at) = self.picture_position() else { return };
        self.youtube.movie_clock.saved_at = Some(Instant::now());
        let (id, item) = (on_air.channel_id, on_air.item_id);
        self.tv.write(move || IptvStore::open(None)?.set_movie_channel_resume(&id, &item, at), "keeping the film place");
    }

    fn stop_movie_clock(&mut self) {
        if !self.youtube.movie_clock.keep_stored_place {
            self.save_movie_place();
        }
        let clock = &mut self.youtube.movie_clock;
        clock.keep_stored_place = false;
        clock.channel = None;
        clock.anchor = None;
        clock.forced = None;
    }

    /// A seek or pause moved the channel: its start shifts, persisted for a round-the-clock channel.
    pub(super) fn move_movie_clock(&mut self, seconds_moved: f64, cx: &mut Context<Self>) {
        let Some(on_air) = self.youtube.movie.clone() else { return };
        if seconds_moved == 0.0 {
            return;
        }
        self.youtube.movie_clock.epoch -= seconds(seconds_moved);
        if on_air.state.mode == YoutubeChannelMode::LIVE {
            let (id, epoch) = (on_air.channel_id.clone(), self.youtube.movie_clock.epoch);
            self.tv.write(move || IptvStore::open(None)?.set_movie_channel_epoch(&id, epoch), "keeping the movie schedule");
        }
        self.write_movie_guide_later(cx);
    }

    /// Redraws the guide once seeking stops, and the programme shown under it.
    fn write_movie_guide_later(&mut self, cx: &mut Context<Self>) {
        self.youtube.movie_clock.guide_serial += 1;
        let serial = self.youtube.movie_clock.guide_serial;
        tv::after(cx, GUIDE_AFTER, move |app, cx| {
            if app.youtube.movie_clock.guide_serial != serial {
                return;
            }
            let Some(on_air) = app.youtube.movie.clone() else { return };
            let now = Utc::now();
            let programmes = movie_channels::programmes(
                &on_air.state.items,
                app.youtube.movie_clock.epoch,
                now - TimeDelta::hours(6),
                now + TimeDelta::days(2),
                &on_air.state.title,
            );
            let channel = on_air.channel_id;
            tv::work(
                cx,
                move || -> anyhow::Result<()> {
                    IptvStore::open(None)?.replace_movie_channel_guide(&channel, &programmes)?;
                    Ok(())
                },
                |app, written, cx| match written {
                    Ok(()) => app.refresh_programme_shown(cx),
                    Err(e) => log::info!("movie channel: the moved guide could not be written: {e}"),
                },
            );
        });
    }
}
