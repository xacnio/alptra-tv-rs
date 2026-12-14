//! YouTube playlists played as TV: the schedule picks the video and offset, the player starts there, and at each
//! video's end the schedule is consulted again, so a pause or slow start does not leave the channel behind.

use std::rc::Rc;
use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant};

use alptra_engine::iptv::store::{IptvStore, YoutubeChannelState};
use alptra_engine::iptv::youtube::{self, YoutubeMedia, YoutubeVideo};
use alptra_engine::iptv::{youtube_channels, IptvChannel, IptvError};
use alptra_player::{Event, State};
use chrono::Utc;
use gpui::Context;

use super::super::playback::Source;
use super::super::seek::{SeekOwner, SeekState};
use super::super::tv;
use super::media::{self, MediaError, SEEK_FAILED};
use super::{read_visit_settings, setup, OnAir};
use super::AlptraApp;
use crate::i18n::{t, t_owned};

const MOST_ATTEMPTS: u32 = 6;
/// Openings slower than this show a notice; slow responses looked like a hang.
const SLOW_NOTICE: Duration = Duration::from_secs(8);
const LIMITED_FOR: Duration = Duration::from_secs(10 * 60);

/// One video being resolved and opened, with what previous attempts learnt.
#[derive(Clone)]
pub struct Attempt {
    pub channel: IptvChannel,
    pub playlist_id: String,
    pub state: Rc<YoutubeChannelState>,
    pub generation: u64,
    pub number: u32,
    pub forbidden: u32,
    /// Some videos' quick-start stream cannot seek far: such a video is retried with the full stream before
    /// being skipped.
    pub no_quick_start_for: Option<String>,
}

/// The video handed to the player, until it opens.
pub struct Opening {
    pub attempt: Attempt,
    pub serial: u64,
    pub index: usize,
    pub video: YoutubeVideo,
    pub media: YoutubeMedia,
    pub offset: f64,
    pub measured: Instant,
    pub quick: bool,
}

impl AlptraApp {
    pub(super) fn open_playlist(
        &mut self,
        channel: IptvChannel,
        playlist_id: String,
        generation: u64,
        cx: &mut Context<Self>,
    ) {
        self.end_transition();
        self.forget_upgrade();
        // Subtitles a YouTube channel enables are its own; leaving restores the previous state.
        if self.youtube.tracks_playlist.is_none() {
            self.youtube.subtitles.visible_before = self.subtitles.visible;
        }
        if self.youtube.tracks_playlist.as_deref() != Some(playlist_id.as_str()) {
            self.youtube.tracks_playlist = Some(playlist_id.clone());
            self.youtube.audio_choice = None;
            self.youtube.subtitles.choice = None;
        }
        if self.youtube.automatic_playlist.as_deref() != Some(playlist_id.as_str()) {
            self.youtube.automatic_playlist = Some(playlist_id.clone());
            self.youtube.automatic_max_height = 0;
        }
        self.youtube.opening_switch = Some(generation);
        self.youtube.gave_up = None;
        self.tv.stage_text = t("Opening the YouTube channel").into();
        cx.notify();
        tv::after(cx, SLOW_NOTICE, move |app, cx| {
            if app.tv.generation() == generation
                && app.youtube.opening_switch == Some(generation)
                && app.tv.opening
                && app.youtube.gave_up != Some(generation)
            {
                app.tv.stage_text = t("YouTube is answering slowly; still waiting").into();
                cx.notify();
            }
        });
        let id = playlist_id.clone();
        tv::work(
            cx,
            move || -> Result<(YoutubeChannelState, bool, bool, i32, Vec<String>), String> {
                setup();
                let (effect, languages) = read_visit_settings();
                let kept = IptvStore::open(None).ok().and_then(|store| store.youtube_channel(&id).ok().flatten());
                match kept {
                    Some(state) if !state.videos.is_empty() => {
                        let stale = Utc::now() - state.refreshed_utc >= youtube_channels::REFRESH_AGE;
                        Ok((state, false, stale, effect, languages))
                    }
                    _ => match youtube_channels::refresh(&id, None, &AtomicBool::new(false)) {
                        Ok(state) => Ok((state, true, false, effect, languages)),
                        Err(e) => Err(match e.downcast_ref::<IptvError>() {
                            Some(known) => t_owned(&known.spelled()),
                            None => format!("{e:#}"),
                        }),
                    },
                }
            },
            move |app, read, cx| {
                if app.tv.generation() != generation {
                    return;
                }
                match read {
                    Err(why) => {
                        app.give_up(generation, t("The YouTube channel could not be opened"), &why, cx);
                    }
                    Ok((state, refreshed, stale, effect, languages)) => {
                        app.youtube.effect = effect;
                        app.youtube.preferred_audio = languages;
                        if refreshed {
                            app.refresh_programme_shown(cx);
                        }
                        if stale {
                            app.refresh_playlist_later(playlist_id.clone(), cx);
                        }
                        if state.videos.is_empty() {
                            app.give_up(
                                generation,
                                t("The YouTube channel could not be opened"),
                                t("No video of this playlist could be played."),
                                cx,
                            );
                            return;
                        }
                        app.start_clock(&state);
                        let attempt = Attempt {
                            channel,
                            playlist_id,
                            state: Rc::new(state),
                            generation,
                            number: 0,
                            forbidden: 0,
                            no_quick_start_for: None,
                        };
                        app.try_scheduled_video(attempt, cx);
                    }
                }
            },
        );
    }

    /// Re-resolved in the background; this opening uses the cached URLs.
    fn refresh_playlist_later(&mut self, playlist_id: String, cx: &mut Context<Self>) {
        tv::work(
            cx,
            move || youtube_channels::refresh(&playlist_id, None, &AtomicBool::new(false)).map(|_| ()).map_err(|e| (playlist_id, e.to_string())),
            |app, result, cx| match result {
                Ok(()) => app.refresh_programme_shown(cx),
                Err((id, e)) => log::info!("youtube playlist {id} could not be read again: {e}"),
            },
        );
    }

    /// Current video and offset, among the playable videos.
    fn scheduled(&self, state: &YoutubeChannelState) -> (usize, f64) {
        let spot = self.spot_now(state);
        let count = state.videos.len();
        let (mut index, mut offset) = (spot.index, spot.offset);
        // Too close to its end to be worth opening: the next one, from its start.
        if spot.left < 3.0 {
            index = (index + 1) % count;
            offset = 0.0;
        }
        let mut skipped = 0;
        while skipped < count && self.youtube.refused.contains(&state.videos[index].id) {
            index = (index + 1) % count;
            offset = 0.0;
            skipped += 1;
        }
        (index, offset)
    }

    pub(super) fn try_scheduled_video(&mut self, attempt: Attempt, cx: &mut Context<Self>) {
        if attempt.generation != self.tv.generation() {
            return;
        }
        if attempt.number >= MOST_ATTEMPTS {
            self.give_up(
                attempt.generation,
                t("The YouTube channel could not be opened"),
                t("No video of this playlist could be played."),
                cx,
            );
            return;
        }
        let (index, offset) = self.scheduled(&attempt.state);
        let video = attempt.state.videos[index].clone();
        let id = video.id.clone();
        self.with_media(&id, move |app, result, cx| app.media_for_attempt(attempt, index, offset, video, result, cx), cx);
    }

    fn media_for_attempt(
        &mut self,
        mut attempt: Attempt,
        index: usize,
        offset: f64,
        video: YoutubeVideo,
        result: Result<YoutubeMedia, MediaError>,
        cx: &mut Context<Self>,
    ) {
        let generation = attempt.generation;
        let media = match result {
            Ok(media) => media,
            Err(error) => {
                self.forget_media(&video.id);
                if generation != self.tv.generation() {
                    return;
                }
                let why = t_owned(&error.spelled);
                if error.limiting {
                    // Requesting more videos would only prolong the rate limit.
                    self.note_limited("not a bot");
                    self.give_up(generation, t("The YouTube channel could not be opened"), &why, cx);
                    self.offer_robot_check(Some(video.id.clone()), cx);
                    return;
                }
                self.youtube.refused.insert(video.id.clone());
                if self.youtube.refused.len() >= attempt.state.videos.len() || attempt.number + 1 >= MOST_ATTEMPTS {
                    self.give_up(generation, t("The YouTube channel could not be opened"), &why, cx);
                    return;
                }
                attempt.number += 1;
                self.try_scheduled_video(attempt, cx);
                return;
            }
        };
        if generation != self.tv.generation() {
            return;
        }
        // Where the schedule is now, after URL resolution took its time.
        let (now_index, now_offset) = self.scheduled(&attempt.state);
        let offset = if now_index == index { now_offset } else { offset };

        // Quick start: the low-quality stream first, the requested one once it plays.
        let wanted = media::picture_for(&media, self.youtube.height_choice, self.youtube.codec_choice.as_deref());
        let start = media
            .start
            .clone()
            .filter(|small| {
                youtube::quick_start()
                    && attempt.no_quick_start_for.as_deref() != Some(video.id.as_str())
                    && small.height < wanted.height
            });
        let opening_media = match &start {
            Some(small) => wanted.with_picture(small),
            None => wanted.clone(),
        };
        // The higher-quality stream opens now, alongside the low one. Not while YouTube is rate-limiting.
        if start.is_some() && !self.youtube.limited() {
            self.begin_upgrade(&attempt.channel, video.id.clone(), generation, wanted, cx);
        }
        self.play_media(attempt, index, video, opening_media, offset, start.is_some(), cx);
    }

    /// Hands the stream and audio to the player; it seeks to the schedule position as soon as it opens.
    #[allow(clippy::too_many_arguments)]
    fn play_media(
        &mut self,
        attempt: Attempt,
        index: usize,
        video: YoutubeVideo,
        media: YoutubeMedia,
        offset: f64,
        quick: bool,
        cx: &mut Context<Self>,
    ) {
        let options = self.media_options(&attempt.channel, &media);
        let generation = attempt.generation;
        self.tv.picture_ready = false;
        self.tv.opening = true;
        self.start_player(Source::Url(media.video_url.clone()), options, generation, cx);
        let serial = self.tv.player_serial;
        self.youtube.opening =
            Some(Opening { attempt, serial, index, video, media, offset, measured: Instant::now(), quick });
    }

    /// Player events on a playlist channel: seek after opening, next video at the end, a stall taken as a slow
    /// connection.
    pub(super) fn playlist_player_event(&mut self, event: &Event, cx: &mut Context<Self>) -> bool {
        let generation = self.tv.generation();
        let serial = self.tv.player.as_ref().map_or(0, |p| p.serial);
        if self.youtube.opening.as_ref().is_some_and(|o| o.serial == serial && o.attempt.generation == generation) {
            return self.opening_event(event, cx);
        }
        if self.youtube.opening_switch == Some(generation) || self.youtube.gave_up == Some(generation) {
            return matches!(event, Event::State(State::Ended | State::Error(_)));
        }
        let Some(on_air) = self.youtube.on_air.clone().filter(|o| o.generation == generation) else {
            return false;
        };
        match event {
            Event::State(state @ (State::Ended | State::Error(_))) => {
                if !self.tv.paused && !self.youtube.changing_video {
                    let ended = matches!(state, State::Ended);
                    log::info!(
                        "youtube: {} {}; following the schedule",
                        on_air.video_id,
                        if ended { "ended" } else { "failed" }
                    );
                    if !ended {
                        self.forget_media(&on_air.video_id);
                    }
                    self.youtube.changing_video = true;
                    self.follow_schedule(on_air, ended, cx);
                }
                true
            }
            Event::State(State::Buffering) => {
                self.ran_dry(cx);
                false
            }
            _ => false,
        }
    }

    fn opening_event(&mut self, event: &Event, cx: &mut Context<Self>) -> bool {
        match event {
            Event::Opened(info) => {
                let Some(opening) = self.youtube.opening.take() else { return false };
                let duration = info.duration.filter(|d| *d > 0.0).unwrap_or(f64::from(opening.video.seconds));
                // Time the opening took while the schedule moved on; not for a channel waiting for its viewer.
                let mut offset = opening.offset;
                if self.youtube.clock.anchor.is_none() {
                    offset += opening.measured.elapsed().as_secs_f64();
                }
                if duration > 0.0 {
                    offset = offset.min((duration - 0.5).max(0.0));
                }
                if offset >= 1.0 {
                    let sent = self.tv.player.as_ref().is_some_and(|p| p.player.seek(offset));
                    if !sent {
                        log::info!("youtube: {} could not seek to {offset:.1} s", opening.media.video_id);
                        self.opening_failed(opening, SEEK_FAILED, cx);
                        return true;
                    }
                }
                self.video_on_air(opening, offset, duration, cx);
                false
            }
            Event::State(State::Error(message)) => {
                let message = message.clone();
                if let Some(opening) = self.youtube.opening.take() {
                    log::info!("youtube: {} did not open: {message}", opening.media.video_id);
                    self.opening_failed(opening, &message, cx);
                }
                true
            }
            Event::State(State::Ended) => true,
            _ => false,
        }
    }

    /// The video plays: channel, clock, timeline and segments follow it.
    fn video_on_air(&mut self, opening: Opening, offset: f64, duration: f64, cx: &mut Context<Self>) {
        let Opening { attempt, index, video, media, quick, .. } = opening;
        let generation = attempt.generation;
        let on_air = OnAir {
            playlist_id: attempt.playlist_id.clone(),
            channel: attempt.channel.clone(),
            state: attempt.state.clone(),
            generation,
            index,
            video_id: video.id.clone(),
            height: media.height,
            picture: media.picture.clone(),
            used_account: media.used_account,
        };
        log::info!(
            "switch {generation}: youtube {} video {}/{} {} from {offset:.0} s of {} s at {}p{}",
            attempt.playlist_id,
            index + 1,
            attempt.state.videos.len(),
            video.id,
            video.seconds,
            media.height,
            if quick { " (quick start)" } else { "" }
        );
        self.youtube.on_air = Some(on_air);
        self.youtube.opening_switch = None;
        self.youtube.changing_video = false;
        self.youtube.handover.preparation_failed = None;
        self.youtube.played_at = Some(Instant::now());
        self.video_started(&attempt.state, &video.id, offset);
        self.take_timeline(SeekOwner::Youtube, Some(duration));
        self.watch_sponsor_block(cx);
        self.prepare_next_media(&attempt.state, index, cx);
    }

    /// A video failed to open: re-resolve, retry with the full stream, or skip it.
    fn opening_failed(&mut self, opening: Opening, error: &str, cx: &mut Context<Self>) {
        self.forget_upgrade();
        let Opening { mut attempt, video, media, quick, .. } = opening;
        let generation = attempt.generation;
        if generation != self.tv.generation() {
            self.forget_media(&video.id);
            return;
        }
        attempt.number += 1;
        if error == SEEK_FAILED && quick {
            log::info!("youtube: {} opened again in the full stream, which seeks", video.id);
            attempt.no_quick_start_for = Some(video.id);
            self.try_scheduled_video(attempt, cx);
            return;
        }
        // A Premium stream failed to open: re-resolve the video without it.
        if media.picture.as_ref().is_some_and(|p| p.premium) {
            report_failure(&media);
            self.forget_media(&video.id);
            log::info!("youtube: the Premium picture of {} did not play ({error}); asking without it", video.id);
            self.try_scheduled_video(attempt, cx);
            return;
        }
        // 403: YouTube refused the stream. Retry the same URLs once shortly after, then fresh ones;
        // refused again, the channel stops there.
        if media::forbidden(error) {
            attempt.forbidden += 1;
            if attempt.forbidden == 1 {
                self.tv.stage_text = t("YouTube turned the video away for now; trying again").into();
                cx.notify();
                tv::after(cx, Duration::from_millis(1_500), move |app, cx| app.try_scheduled_video(attempt, cx));
                return;
            }
            report_failure(&media);
            self.forget_media(&video.id);
            if attempt.forbidden > 2 {
                self.note_limited("403");
                self.give_up(
                    generation,
                    t("The YouTube channel could not be opened"),
                    t("YouTube refused the video's stream (403). It is probably limiting this connection for a while; try again in a few minutes."),
                    cx,
                );
                self.offer_robot_check(Some(video.id), cx);
                return;
            }
            self.try_scheduled_video(attempt, cx);
            return;
        }
        self.forget_media(&video.id);
        if attempt.number > 1 {
            self.youtube.refused.insert(video.id);
        }
        self.try_scheduled_video(attempt, cx);
    }

    /// Gives up on the channel with a message; its player's failures are not retried.
    pub(super) fn give_up(&mut self, generation: u64, title: &str, why: &str, cx: &mut Context<Self>) {
        if generation != self.tv.generation() {
            return;
        }
        self.youtube.gave_up = Some(generation);
        self.youtube.opening_switch = None;
        self.youtube.opening = None;
        self.youtube.changing_video = false;
        self.show_message(title, why, cx);
    }

    pub(super) fn note_limited(&mut self, why: &str) {
        if !self.youtube.limited() {
            log::info!("youtube: limiting this connection ({why}); nothing extra is asked for 10 minutes");
        }
        self.youtube.limited_until = Some(Instant::now() + LIMITED_FOR);
        self.forget_upgrade();
    }

    /// At a video's end: the already open next one comes on, or the schedule is reopened.
    fn follow_schedule(&mut self, on_air: OnAir, ended_normally: bool, cx: &mut Context<Self>) {
        if ended_normally {
            let spot = self.clock_spot(&on_air.state);
            // The file ends slightly before its rounded length: the last frame holds until the boundary.
            if spot.index == on_air.index && spot.left > 0.0 && spot.left <= 3.0 {
                let wait = Duration::from_secs_f64(spot.left);
                tv::after(cx, wait, move |app, cx| app.follow_after_end(on_air, cx));
                return;
            }
            self.follow_after_end(on_air, cx);
            return;
        }
        self.forget_preparation();
        self.reopen_playlist(on_air, cx);
    }

    fn follow_after_end(&mut self, on_air: OnAir, cx: &mut Context<Self>) {
        if on_air.generation != self.tv.generation() {
            return;
        }
        // Wait briefly for a next video that is still opening.
        if self.youtube.handover.prepared.is_none() && self.youtube.handover.preparing {
            let started = Instant::now();
            self.wait_for_prepared(on_air, started, cx);
            return;
        }
        if self.use_prepared(&on_air, cx) {
            return;
        }
        self.forget_preparation();
        self.reopen_playlist(on_air, cx);
    }

    fn wait_for_prepared(&mut self, on_air: OnAir, started: Instant, cx: &mut Context<Self>) {
        tv::after(cx, Duration::from_millis(100), move |app, cx| {
            if on_air.generation != app.tv.generation() {
                return;
            }
            let waiting = app.youtube.handover.prepared.is_none() && app.youtube.handover.preparing;
            if waiting && started.elapsed() < Duration::from_secs(3) {
                app.wait_for_prepared(on_air, started, cx);
                return;
            }
            if !app.use_prepared(&on_air, cx) {
                app.forget_preparation();
                app.reopen_playlist(on_air, cx);
            }
        });
    }

    /// Reopens the channel's playlist at the schedule position, in the same switch.
    pub(super) fn reopen_playlist(&mut self, on_air: OnAir, cx: &mut Context<Self>) {
        if on_air.generation != self.tv.generation() {
            return;
        }
        self.youtube.changing_video = true;
        self.end_transition();
        self.forget_upgrade();
        self.hide_sponsor_skip();
        self.youtube.opening_switch = Some(on_air.generation);
        self.tv.stage_text = t("Opening the YouTube channel").into();
        self.start_clock(&on_air.state);
        let attempt = Attempt {
            channel: on_air.channel,
            playlist_id: on_air.playlist_id,
            state: on_air.state,
            generation: on_air.generation,
            number: 0,
            forbidden: 0,
            no_quick_start_for: None,
        };
        self.try_scheduled_video(attempt, cx);
    }

    /// Resolves the next video's URLs now, so the change at the end of this one is quick.
    pub(super) fn prepare_next_media(&mut self, state: &YoutubeChannelState, index: usize, cx: &mut Context<Self>) {
        if state.videos.len() < 2 {
            return;
        }
        let next = state.videos[(index + 1) % state.videos.len()].id.clone();
        self.with_media(
            &next.clone(),
            move |_, result, _| {
                if let Err(e) = result {
                    log::info!("youtube: the next video {next} could not be prepared: {}", e.spelled);
                }
            },
            cx,
        );
    }

    /// In auto quality a real stall drops one rung for the rest of the visit; the first within two minutes is
    /// ignored, as is buffering after opening, a quality change or a seek.
    fn ran_dry(&mut self, cx: &mut Context<Self>) {
        let generation = self.tv.generation();
        let since = |at: Option<Instant>, ms: u64| at.is_some_and(|at| at.elapsed() < Duration::from_millis(ms));
        let y = &self.youtube;
        let Some(on_air) = y.on_air.clone() else { return };
        if youtube::quality_mode() == youtube::FIXED_QUALITY
            || y.height_choice > 0
            || y.opening_switch == Some(generation)
            || y.played_at.is_none()
            || since(y.played_at, 3_000)
            || since(y.quality_changed_at, 10_000)
            || since(y.seeked_at, 10_000)
        {
            return;
        }
        let lower = media::lower_height(on_air.height);
        if lower <= 0 || (y.automatic_max_height > 0 && lower >= y.automatic_max_height) {
            return;
        }
        match &y.dry {
            Some((video, at)) if *video == on_air.video_id && at.elapsed() <= Duration::from_secs(120) => {
                // The same buffering, reported again.
                if at.elapsed() < Duration::from_secs(2) {
                    return;
                }
            }
            _ => {
                self.youtube.dry = Some((on_air.video_id.clone(), Instant::now()));
                log::info!("youtube: buffer ran dry at {}p; once, the quality stays", on_air.height);
                return;
            }
        }
        self.youtube.dry = None;
        self.youtube.automatic_max_height = lower;
        self.youtube.quality_changed_at = Some(Instant::now());
        self.forget_preparation();
        self.youtube.handover.preparation_failed = None;
        log::info!("youtube: buffer ran dry at {}p again; automatic quality now at most {lower}p", on_air.height);
        // Switch to the lower stream of the URLs at hand, alongside the playing one: the channel keeps going.
        if let Some(current) = self.current_media() {
            if let Some(picture) = current.pictures.iter().filter(|p| p.height <= lower).max_by_key(|p| p.height).cloned() {
                self.youtube.asked.retain(|id, _| *id == on_air.video_id);
                let wanted = if picture.video_url == current.video_url { current } else { current.with_picture(&picture) };
                self.begin_upgrade(&on_air.channel, on_air.video_id.clone(), generation, wanted, cx);
                return;
            }
        }
        self.youtube.asked.clear();
        self.reopen_playlist(on_air, cx);
    }

    /// The quality setting changed: everything is re-resolved at the new one.
    pub(super) fn youtube_quality_changed(&mut self, cx: &mut Context<Self>) {
        self.youtube.automatic_max_height = 0;
        self.youtube.asked.clear();
        self.forget_preparation();
        self.forget_upgrade();
        let Some(on_air) = self.youtube.on_air.clone().filter(|o| o.generation == self.tv.generation()) else {
            return;
        };
        self.youtube.quality_changed_at = Some(Instant::now());
        self.reopen_playlist(on_air, cx);
    }

    pub(super) fn leave_playlist(&mut self, cx: &mut Context<Self>) {
        self.end_transition();
        self.forget_upgrade();
        self.stop_clock();
        self.stop_sponsor_block();
        self.forget_preparation();
        self.youtube.changing_video = false;
        self.youtube.on_air = None;
        self.youtube.opening = None;
        self.youtube.opening_switch = None;
        self.youtube.handover.preparation_failed = None;
        self.youtube.automatic_playlist = None;
        self.youtube.automatic_max_height = 0;
        self.youtube.up_next_clear();
        self.cancel_ramp();
        if self.youtube.tracks_playlist.take().is_some() {
            self.youtube_subtitles_left(cx);
        }
        if self.seek.owner == Some(SeekOwner::Youtube) {
            self.seek = SeekState::default();
        }
        cx.notify();
    }
}

fn report_failure(media: &YoutubeMedia) {
    youtube::report_playback_failure(media);
}
