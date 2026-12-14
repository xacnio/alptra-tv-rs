//! Off-screen players swapped in without a stop: the next video, opened just before the current one ends and
//! crossfaded in; and a quick start's higher-quality stream, seeked slightly ahead and swapped in when playback
//! catches up. Cutting a video short moves the channel clock like a skip.

use std::collections::HashMap;
use std::f64::consts::FRAC_PI_2;
use std::time::{Duration, Instant};

use alptra_engine::iptv::youtube::{self, YoutubeMedia, YoutubeVideo};
use alptra_engine::iptv::IptvChannel;
use alptra_player::{Player, State};
use gpui::Context;

use super::super::seek::SeekOwner;
use super::super::transition::{ease, Effect};
use super::{media, Hidden, OnAir, EFFECT_OFF};
use super::AlptraApp;

/// How long before a transition the next video starts opening.
const PREPARE_LEAD: f64 = 30.0;
/// Time the next video gets to draw its first frame before fading in, and the upper limit for it.
const FIRST_FRAME_WAIT: Duration = Duration::from_millis(150);
const FIRST_FRAME_LONGEST: Duration = Duration::from_millis(1_000);
/// Added to the expected seek time of the higher-quality stream.
const UPGRADE_LEAD_MARGIN: f64 = 0.7;
/// Closer than this to its end, a video stays on the low-quality stream.
const UPGRADE_LATEST: f64 = 20.0;
const UPGRADE_CROSSFADE: f64 = 0.35;
const UPGRADE_START_EARLY: f64 = 0.06;
/// Buffer the higher-quality stream needs to start without waiting, in seconds.
const UPGRADE_BUFFERED: f64 = 0.8;
const UPGRADE_MOST_AIMS: u32 = 4;

/// The next video, opened and paused off screen.
pub struct Prepared {
    pub hidden: Hidden,
    pub video: YoutubeVideo,
    pub index: usize,
    pub generation: u64,
}

/// A higher-quality stream of the current video.
pub struct Upgrade {
    hidden: Option<Hidden>,
    media: YoutubeMedia,
    channel: IptvChannel,
    video_id: String,
    generation: u64,
    revision: u64,
    began: Instant,
    target: Option<f64>,
    aim_started: Instant,
    ready: bool,
    aims: u32,
    last_at: f64,
}

/// The previous player, fading out over the current one.
pub struct Transition {
    pub outgoing: Option<Player>,
    pub effect: Effect,
    handed_over: Instant,
    shown_at: Option<Instant>,
    seconds: f64,
    /// Through black: the next video stays paused until the previous one has faded out.
    held: bool,
}

/// How a transition renders at a given progress: each player's opacity, horizontal offset (in widths), scale
/// and, for wipes, the visible share from the right; plus the black between them.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Frame {
    pub outgoing: f32,
    pub incoming: f32,
    pub outgoing_x: f32,
    pub incoming_x: f32,
    pub outgoing_scale: f32,
    pub incoming_scale: f32,
    pub wipe: Option<f32>,
    pub black: f32,
}

pub fn frame(effect: Effect, share: f64) -> Frame {
    let s = share.clamp(0.0, 1.0) as f32;
    let eased = ease(s);
    let plain = Frame {
        outgoing: 1.0,
        incoming: 1.0,
        outgoing_x: 0.0,
        incoming_x: 0.0,
        outgoing_scale: 1.0,
        incoming_scale: 1.0,
        wipe: None,
        black: 0.0,
    };
    match effect {
        Effect::Cut | Effect::Crossfade => Frame { outgoing: 1.0, incoming: s, ..plain },
        Effect::Black => {
            if s < 0.5 {
                Frame { outgoing: 1.0 - 2.0 * s, incoming: 0.0, black: 1.0, ..plain }
            } else {
                Frame { outgoing: 0.0, incoming: 2.0 * s - 1.0, black: 1.0, ..plain }
            }
        }
        Effect::Slide => Frame { outgoing_x: -1.05 * eased, incoming_x: 1.05 * (1.0 - eased), black: 1.0, ..plain },
        Effect::Zoom => Frame { incoming: eased, outgoing_scale: 1.0 + 0.1 * eased, incoming_scale: 0.9 + 0.1 * eased, black: 1.0, ..plain },
        Effect::Wipe => Frame { wipe: Some(eased), ..plain },
    }
}

#[derive(Default)]
pub struct Handover {
    pub prepared: Option<Prepared>,
    pub preparing: bool,
    /// Next video that failed to open ahead of time; not retried for this boundary.
    pub preparation_failed: Option<String>,
    revision: u64,
    upgrade: Option<Upgrade>,
    upgrade_revision: u64,
    pub transition: Option<Transition>,
    /// Seek durations of the higher-quality stream, by height.
    seek_seconds: HashMap<i32, f64>,
}

impl Handover {
    pub fn busy(&self) -> bool {
        self.prepared.is_some() || self.preparing || self.upgrade.is_some() || self.transition.is_some()
    }

    fn seek_estimate(&self, height: i32) -> f64 {
        self.seek_seconds.get(&height).copied().unwrap_or(match height {
            h if h <= 720 => 1.5,
            h if h <= 1080 => 2.2,
            h if h <= 1440 => 3.2,
            _ => 5.0,
        })
    }

    fn note_seek(&mut self, height: i32, seconds: f64) {
        let value = match self.seek_seconds.get(&height) {
            Some(known) => known * 0.4 + seconds * 0.6,
            None => seconds,
        };
        self.seek_seconds.insert(height, value);
    }
}

/// Drops a player on its own thread, since stopping waits for its threads.
pub fn let_go(player: Player) {
    crate::app::tv::detach("worker", move || drop(player));
}

fn buffered(player: &Player) -> bool {
    !matches!(player.state(), State::Opening | State::Error(_)) && player.stats().video_buffered >= UPGRADE_BUFFERED
}

impl AlptraApp {
    pub(super) fn transition_lead(&self) -> f64 {
        if self.youtube.effect == EFFECT_OFF {
            0.0
        } else {
            f64::from(youtube::transition_seconds().clamp(1, 10))
        }
    }

    fn level(&self) -> f32 {
        if self.tv.settings.muted { 0.0 } else { self.tv.settings.volume as f32 / 100.0 }
    }

    /// Every second: opens the next video off screen shortly before the current one ends.
    pub(super) fn prepare_transition_if_near_end(&mut self, cx: &mut Context<Self>) {
        let generation = self.tv.generation();
        let h = &self.youtube.handover;
        if self.tv.paused || self.youtube.changing_video || h.prepared.is_some() || h.preparing {
            return;
        }
        let Some(on_air) = self.youtube.on_air.clone().filter(|o| o.generation == generation) else { return };
        let count = on_air.state.videos.len();
        if count < 2 {
            return;
        }
        let spot = self.clock_spot(&on_air.state);
        if spot.index != on_air.index || spot.left > PREPARE_LEAD + self.transition_lead() {
            return;
        }
        let index = (on_air.index + 1) % count;
        let next = on_air.state.videos[index].clone();
        if self.youtube.refused.contains(&next.id)
            || self.youtube.handover.preparation_failed.as_deref() == Some(next.id.as_str())
        {
            return;
        }
        self.youtube.handover.revision += 1;
        let revision = self.youtube.handover.revision;
        self.youtube.handover.preparing = true;
        let id = next.id.clone();
        self.with_media(
            &id,
            move |app, result, cx| {
                let current = move |app: &AlptraApp| {
                    app.youtube.handover.revision == revision && app.tv.generation() == generation
                };
                if !current(app) {
                    return;
                }
                let media = match result {
                    Ok(media) => media,
                    Err(e) => {
                        log::info!("youtube: the next video {} could not be resolved: {}", next.id, e.spelled);
                        app.youtube.handover.preparing = false;
                        app.youtube.handover.preparation_failed = Some(next.id);
                        return;
                    }
                };
                let wanted =
                    media::picture_for(&media, app.youtube.height_choice, app.youtube.codec_choice.as_deref());
                app.open_hidden(&on_air.channel, wanted, cx, move |app, hidden, _| {
                    if !current(app) {
                        let_go(hidden.player);
                        return;
                    }
                    log::info!("youtube: next video {} opening off screen at {}p", next.id, hidden.media.height);
                    app.youtube.handover.preparing = false;
                    app.youtube.handover.prepared = Some(Prepared { hidden, video: next, index, generation });
                });
            },
            cx,
        );
    }

    /// Releases the off-screen next video: it was prepared for a time or stream that changed.
    pub(super) fn forget_preparation(&mut self) {
        let h = &mut self.youtube.handover;
        h.revision += 1;
        h.preparing = false;
        if let Some(prepared) = h.prepared.take() {
            let_go(prepared.hidden.player);
        }
    }

    /// At a video's end without a transition: the already open next video comes on at once.
    pub(super) fn use_prepared(&mut self, on_air: &OnAir, cx: &mut Context<Self>) -> bool {
        let generation = self.tv.generation();
        let Some(prepared) = self.youtube.handover.prepared.take() else { return false };
        let failed = matches!(prepared.hidden.player.state(), State::Error(_));
        let spot = self.clock_spot(&on_air.state);
        if prepared.generation != generation
            || on_air.generation != generation
            || failed
            || spot.index != prepared.index
            || spot.offset > 3.0
        {
            if failed {
                self.youtube.handover.preparation_failed = Some(prepared.video.id.clone());
            }
            let_go(prepared.hidden.player);
            return false;
        }
        self.switch_to_prepared(on_air, prepared, 0.0, None, 0.0, cx);
        true
    }

    /// Skip to a next video already open off screen: it comes on at once, from its start.
    pub(super) fn skip_to_prepared(&mut self, on_air: &OnAir, left: f64, cx: &mut Context<Self>) {
        let Some(prepared) = self.youtube.handover.prepared.take() else { return };
        if matches!(prepared.hidden.player.state(), State::Error(_)) {
            let_go(prepared.hidden.player);
            self.move_clock(left, cx);
            self.reopen_playlist(on_air.clone(), cx);
            return;
        }
        self.switch_to_prepared(on_air, prepared, left, None, 0.0, cx);
    }

    /// Brings in the next video over the last seconds of the current one, if it is ready in time.
    pub(super) fn try_start_transition(&mut self, cx: &mut Context<Self>) {
        let generation = self.tv.generation();
        if self.youtube.effect == EFFECT_OFF
            || self.youtube.handover.transition.is_some()
            || self.tv.paused
            || self.youtube.changing_video
            || self.youtube.opening_switch == Some(generation)
        {
            return;
        }
        let Some(on_air) = self.youtube.on_air.clone().filter(|o| o.generation == generation) else { return };
        let count = on_air.state.videos.len();
        let ready = self.youtube.handover.prepared.as_ref().is_some_and(|p| {
            p.generation == generation
                && p.index == (on_air.index + 1) % count
                && matches!(p.hidden.player.state(), State::Paused | State::Playing)
        });
        let playing = self.tv.player.as_ref().is_some_and(|p| p.player.state() == State::Playing);
        if !ready || !playing {
            return;
        }
        let lead = self.transition_lead();
        let spot = self.clock_spot(&on_air.state);
        // Ready too late to be seen: hard cut at the end.
        if spot.index != on_air.index || spot.left > lead || spot.left < lead.min(2.0) / 2.0 {
            return;
        }
        let Some(prepared) = self.youtube.handover.prepared.take() else { return };
        self.forget_upgrade();
        self.youtube.up_next_clear();
        let seconds = lead.min(spot.left);
        let effect = match Effect::from_setting(self.youtube.effect) {
            Effect::Cut => Effect::Crossfade,
            effect => effect,
        };
        log::info!("youtube: {effect:?} to {} over {seconds:.1} s", prepared.video.id);
        self.switch_to_prepared(&on_air, prepared, spot.left.max(0.0), Some((seconds, effect)), 0.0, cx);
    }

    /// Puts the prepared player on air from where it waits. `skipped` is the remainder of the previous video cut
    /// off by the change; the clock moves on by that. `fade` keeps the previous player over it that long.
    fn switch_to_prepared(
        &mut self,
        on_air: &OnAir,
        prepared: Prepared,
        skipped: f64,
        fade: Option<(f64, Effect)>,
        offset: f64,
        cx: &mut Context<Self>,
    ) {
        let same_video = prepared.index == on_air.index && prepared.video.id == on_air.video_id;
        let Prepared { hidden, video, index, generation } = prepared;
        let Hidden { player, media } = hidden;
        let level = self.level();
        player.set_volume(if fade.is_some() { 0.0 } else { level });
        player.set_muted(false);
        let held = matches!(fade, Some((_, Effect::Black)));
        if !held {
            player.resume();
        }
        let old = self.install_player(player, cx);
        self.end_transition();
        self.youtube.on_air = Some(OnAir {
            index,
            video_id: video.id.clone(),
            height: media.height,
            picture: media.picture.clone(),
            used_account: media.used_account,
            generation,
            ..on_air.clone()
        });
        self.youtube.handover.preparation_failed = None;
        self.youtube.played_at = Some(Instant::now());
        if skipped > 0.05 {
            self.move_clock(skipped, cx);
        }
        self.video_started(&on_air.state, &video.id, offset);
        self.watch_sponsor_block(cx);
        if same_video {
            log::info!("youtube: {} up from {}p to {}p at {offset:.1} s", video.id, on_air.height, media.height);
        } else {
            let length = if media.seconds > 0.0 { media.seconds } else { f64::from(video.seconds) };
            self.take_timeline(SeekOwner::Youtube, Some(length));
            self.sponsor_marks();
            self.prepare_next_media(&on_air.state, index, cx);
            log::info!(
                "youtube: smooth change to video {}/{} {} at {}p{}",
                index + 1,
                on_air.state.videos.len(),
                video.id,
                media.height,
                if skipped > 0.05 { format!(", {skipped:.1} s early") } else { String::new() }
            );
        }
        match (fade, old) {
            (Some((seconds, effect)), Some(old)) => {
                self.youtube.handover.transition = Some(Transition {
                    outgoing: Some(old),
                    effect,
                    handed_over: Instant::now(),
                    shown_at: if held { Some(Instant::now()) } else { None },
                    seconds,
                    held,
                })
            }
            (Some(_), None) if held => {
                if let Some(playing) = &self.tv.player {
                    playing.player.resume();
                }
                self.push_volume();
            }
            (None, Some(old)) => {
                let_go(old);
                self.push_volume();
            }
            _ => self.push_volume(),
        }
        cx.notify();
    }

    /// Each transition tick: equal-power audio crossfade; the previous player is dropped at the end.
    pub(super) fn step_transition(&mut self, cx: &mut Context<Self>) {
        let level = self.level();
        let paused = self.tv.paused;
        let incoming_playing = self.tv.player.as_ref().is_some_and(|p| p.player.state() == State::Playing);
        let Some(transition) = self.youtube.handover.transition.as_mut() else { return };
        if paused {
            self.end_transition();
            return;
        }
        if transition.shown_at.is_none() {
            let waited = transition.handed_over.elapsed();
            if waited < FIRST_FRAME_LONGEST && (waited < FIRST_FRAME_WAIT || !incoming_playing) {
                return;
            }
            transition.shown_at = Some(Instant::now());
        }
        let share = transition_share(transition);
        let (incoming, outgoing) = if transition.effect == Effect::Black {
            // The previous one fades to silence, then the next one fades up.
            ((2.0 * share - 1.0).max(0.0) as f32 * level, (1.0 - 2.0 * share).max(0.0) as f32 * level)
        } else {
            // Equal power: combined loudness stays constant through the middle.
            (level * (share * FRAC_PI_2).sin() as f32, level * (share * FRAC_PI_2).cos() as f32)
        };
        let mut started = None;
        if transition.held && share >= 0.5 {
            // The next video starts out of black; the clock had it start at the handover.
            transition.held = false;
            started = Some(transition.handed_over.elapsed().as_secs_f64());
            if let Some(old) = &transition.outgoing {
                old.pause();
            }
        }
        if let Some(old) = &transition.outgoing {
            old.set_volume(outgoing);
        }
        if let Some(playing) = &self.tv.player {
            playing.player.set_volume(incoming);
            if started.is_some() {
                playing.player.resume();
            }
        }
        if let Some(late) = started {
            self.youtube.played_at = Some(Instant::now());
            self.move_clock(-late, cx);
        }
        if share >= 1.0 {
            self.end_transition();
        }
        cx.notify();
    }

    /// How the running transition renders now, with the previous player.
    pub(super) fn transition_frame(&self) -> Option<(Frame, &Player)> {
        let transition = self.youtube.handover.transition.as_ref()?;
        let player = transition.outgoing.as_ref()?;
        let effect = if transition.shown_at.is_none() { Effect::Cut } else { transition.effect };
        let mut drawn = frame(effect, transition_share(transition));
        if transition.shown_at.is_none() {
            // The next video's first frame is not ready yet: the previous one stays as it is.
            drawn.incoming = 0.0;
        }
        Some((drawn, player))
    }

    /// Ends any running transition: the current player at full level, the previous one dropped.
    pub(super) fn end_transition(&mut self) {
        if let Some(mut transition) = self.youtube.handover.transition.take() {
            if let Some(old) = transition.outgoing.take() {
                let_go(old);
            }
            self.push_volume();
        }
    }

    /// Opens the current video in a higher quality (or another audio track) alongside the playing one.
    pub(super) fn begin_upgrade(
        &mut self,
        channel: &IptvChannel,
        video_id: String,
        generation: u64,
        wanted: YoutubeMedia,
        cx: &mut Context<Self>,
    ) {
        self.forget_upgrade();
        self.youtube.handover.upgrade_revision += 1;
        let revision = self.youtube.handover.upgrade_revision;
        self.youtube.handover.upgrade = Some(Upgrade {
            hidden: None,
            media: wanted.clone(),
            channel: channel.clone(),
            video_id,
            generation,
            revision,
            began: Instant::now(),
            target: None,
            aim_started: Instant::now(),
            ready: false,
            aims: 0,
            last_at: -1.0,
        });
        self.open_hidden(channel, wanted, cx, move |app, hidden, _| {
            match app.youtube.handover.upgrade.as_mut().filter(|u| u.revision == revision && u.hidden.is_none()) {
                Some(upgrade) => {
                    log::info!(
                        "youtube: {} at {}p opening beside the picture",
                        hidden.media.video_id,
                        hidden.media.height
                    );
                    upgrade.hidden = Some(hidden);
                }
                None => let_go(hidden.player),
            }
        });
    }

    /// Cancels the upgrade: one being opened is dropped when it finishes, one waiting is dropped now.
    pub(super) fn forget_upgrade(&mut self) {
        let h = &mut self.youtube.handover;
        h.upgrade_revision += 1;
        if let Some(upgrade) = h.upgrade.take() {
            if let Some(hidden) = upgrade.hidden {
                let_go(hidden.player);
            }
        }
    }

    /// A Premium stream failed to open: the same height without Premium is opened instead.
    fn retry_upgrade_without_premium(&mut self, upgrade: Upgrade, cx: &mut Context<Self>) {
        if !upgrade.media.picture.as_ref().is_some_and(|p| p.premium) {
            return;
        }
        youtube::report_playback_failure(&upgrade.media);
        self.forget_media(&upgrade.video_id);
        let Upgrade { channel, video_id, generation, .. } = upgrade;
        self.with_media(
            &video_id.clone(),
            move |app, result, cx| {
                let Ok(media) = result else { return };
                let media = media::picture_for(&media, app.youtube.height_choice, app.youtube.codec_choice.as_deref());
                let on_air = app.youtube.on_air.as_ref().is_some_and(|o| o.video_id == video_id);
                if media.picture.as_ref().is_some_and(|p| p.premium) || generation != app.tv.generation() || !on_air {
                    return;
                }
                log::info!("youtube: {video_id} goes up to {}p without Premium", media.height);
                app.begin_upgrade(&channel, video_id, generation, media, cx);
            },
            cx,
        );
    }

    /// Each tick: seeks the higher-quality stream ahead of the playing one and swaps it in when playback gets there.
    pub(super) fn step_upgrade(&mut self, cx: &mut Context<Self>) {
        let generation = self.tv.generation();
        let Some(upgrade) = self.youtube.handover.upgrade.as_ref() else { return };
        let on_air = self.youtube.on_air.clone();
        let stale = upgrade.generation != generation
            || on_air.as_ref().is_some_and(|o| o.video_id != upgrade.video_id)
            || on_air.is_none() && self.youtube.opening_switch != Some(generation);
        if stale {
            self.forget_upgrade();
            return;
        }
        let Some(hidden) = upgrade.hidden.as_ref() else {
            if upgrade.began.elapsed() > Duration::from_secs(60) {
                self.forget_upgrade();
            }
            return;
        };
        if let State::Error(message) = hidden.player.state() {
            log::info!("youtube: the {}p picture of {} did not open: {message}", upgrade.media.height, upgrade.video_id);
            if let Some(upgrade) = self.youtube.handover.upgrade.take() {
                if let Some(hidden) = upgrade.hidden {
                    let_go(hidden.player);
                }
                self.retry_upgrade_without_premium(Upgrade { hidden: None, ..upgrade }, cx);
            }
            return;
        }
        // Nothing to get ahead of until the low-quality stream plays.
        let Some(on_air) = on_air else { return };
        let playing = self.tv.player.as_ref().is_some_and(|p| p.player.state() == State::Playing);
        if !playing || self.tv.paused || self.youtube.changing_video || hidden.player.info().is_none() {
            if upgrade.began.elapsed() > Duration::from_secs(45) && !playing && !self.tv.paused {
                self.forget_upgrade();
            }
            return;
        }
        let Some(at) = self.picture_position() else { return };
        let height = upgrade.media.height;
        let estimate = self.youtube.handover.seek_estimate(height);
        let (target, ready, last, took) =
            (upgrade.target, upgrade.ready, upgrade.last_at, upgrade.aim_started.elapsed().as_secs_f64());
        let in_hand = buffered(&hidden.player);

        let mut aim = target.is_none();
        if let Some(target) = target {
            if !ready {
                if in_hand && at < target - 0.3 {
                    self.youtube.handover.note_seek(height, took);
                    if let Some(upgrade) = self.youtube.handover.upgrade.as_mut() {
                        upgrade.ready = true;
                        upgrade.last_at = at;
                    }
                    log::info!(
                        "youtube: the {height}p picture waits at {target:.1} s ({:.0} ms to get there and fill, \
                         the picture at {at:.1} s)",
                        took * 1000.0
                    );
                    return;
                }
                if at >= target - 0.3 || took > 3.0 {
                    self.youtube.handover.note_seek(height, took);
                    // Connection too slow for a second stream.
                    if took > 8.0 {
                        log::info!(
                            "youtube: the {height}p picture took {:.0} ms to get anywhere; the small picture stays",
                            took * 1000.0
                        );
                        self.forget_upgrade();
                        return;
                    }
                    aim = true;
                }
            } else {
                if let Some(upgrade) = self.youtube.handover.upgrade.as_mut() {
                    upgrade.last_at = at;
                }
                // A seek or skip moved the playing stream: the upgrade follows it.
                if last >= 0.0 && (at < last - 0.5 || at > last + 2.0) || at > target + 0.25 {
                    aim = true;
                } else if at >= target - UPGRADE_START_EARLY {
                    if !in_hand {
                        aim = true;
                    } else {
                        self.hand_over_upgrade(on_air, target, cx);
                        return;
                    }
                }
            }
        }
        if !aim {
            return;
        }
        let Some(upgrade) = self.youtube.handover.upgrade.as_mut() else { return };
        upgrade.aims += 1;
        if upgrade.aims > UPGRADE_MOST_AIMS {
            log::info!("youtube: {} stays at the small picture; the better one never got ahead", upgrade.video_id);
            self.forget_upgrade();
            return;
        }
        let length = if upgrade.media.seconds > 0.0 { upgrade.media.seconds } else { f64::from(on_air.video().seconds) };
        let lead = estimate * if upgrade.aims == 1 { 1.2 } else { 1.6 } + UPGRADE_LEAD_MARGIN;
        let target = at + lead;
        if length > 0.0 && target > length - UPGRADE_LATEST {
            self.forget_upgrade();
            return;
        }
        let sent = upgrade.hidden.as_ref().is_some_and(|h| h.player.seek(target));
        if !sent {
            log::info!("youtube: the better picture of {} could not go to {target:.1} s", upgrade.video_id);
            self.forget_upgrade();
            return;
        }
        upgrade.target = Some(target);
        upgrade.aim_started = Instant::now();
        upgrade.ready = false;
    }

    fn hand_over_upgrade(&mut self, on_air: OnAir, target: f64, cx: &mut Context<Self>) {
        let Some(upgrade) = self.youtube.handover.upgrade.take() else { return };
        let Some(hidden) = upgrade.hidden else { return };
        let prepared = Prepared { hidden, video: on_air.video().clone(), index: on_air.index, generation: on_air.generation };
        self.switch_to_prepared(&on_air, prepared, 0.0, Some((UPGRADE_CROSSFADE, Effect::Crossfade)), target, cx);
    }
}

fn transition_share(transition: &Transition) -> f64 {
    match transition.shown_at {
        Some(shown) => (shown.elapsed().as_secs_f64() / transition.seconds.max(0.05)).clamp(0.0, 1.0),
        None => 0.0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn black_goes_out_then_in() {
        let early = frame(Effect::Black, 0.25);
        assert!(early.outgoing > 0.4 && early.incoming == 0.0 && early.black == 1.0);
        let late = frame(Effect::Black, 0.75);
        assert!(late.outgoing == 0.0 && late.incoming > 0.4);
        assert_eq!(frame(Effect::Wipe, 1.0).wipe, Some(1.0));
        assert_eq!(frame(Effect::Slide, 1.0).incoming_x, 0.0);
    }
}
