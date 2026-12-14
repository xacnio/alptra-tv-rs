//! Film and episode playback on the window's single player as its own mode: the channel list and live-TV
//! controls step aside, a seek bar replaces the programme bar, and the title bar leads back to the catalogue (as
//! it was left) or to TV. Positions are saved for this computer's profile.

use std::time::Duration;

use alptra_engine::iptv::refresher::DEFAULT_USER_AGENT;
use alptra_engine::iptv::store::{IptvStore, VodProgressEntry};
use alptra_player::{Event, Options, State};
use gpui::{div, img, prelude::*, px, AnyElement, Context, FontWeight, ObjectFit};

use super::catalogue::{self, VodPlayable};
use super::load;
use super::posters::BANNER_WIDTH;
use crate::app::playback::Source;
use crate::app::seek::SeekOwner;
use crate::app::tv::{self, Severity};
use crate::app::glass;
use crate::app::ui::{self, icon};
use crate::app::AlptraApp;
use crate::i18n::t;
use crate::theme::Palette;

/// A position this close to the start plays from the start.
const RESUME_FROM: f64 = 5.0;

/// Kind of a recording played in this mode.
const RECORDING_KIND: &str = "recording";

pub struct VodPlaying {
    pub item: VodPlayable,
    /// Position to seek to once playback opens; a seek requested while still opening would be dropped.
    pub resume: Option<f64>,
}

impl AlptraApp {
    /// Whether a catalogue film or episode is playing.
    pub(crate) fn vod_on_screen(&self) -> bool {
        self.vod.playing.is_some()
    }

    /// The film's name while it opens.
    pub(crate) fn vod_stage_title(&self) -> Option<String> {
        self.vod.playing.as_ref().map(|p| p.item.name.clone())
    }

    /// Opens a catalogue film or episode; one synced from another device is resolved first.
    pub(super) fn vod_open_playable(&mut self, item: VodPlayable, cx: &mut Context<Self>) {
        self.vod_set_page_visible(false, false, cx);
        if self.vod.playing.is_some() {
            self.vod_leave_chrome(true, cx);
        }
        self.youtube_leave(cx);
        self.vod.open_generation += 1;
        if item.stream_url.is_empty() {
            let generation = self.vod.open_generation;
            let source = self.tv.lists.sources.iter().find(|s| s.id == item.source_id).cloned();
            let wanted = item.clone();
            tv::work(cx, move || load::resolve_stream(source, &wanted), move |app, url, cx| {
                if app.vod.open_generation != generation {
                    return;
                }
                if url.is_empty() {
                    log::info!("vod: no address found for {}", item.name);
                    return;
                }
                app.vod_start(VodPlayable { stream_url: url, ..item }, cx);
            });
            return;
        }
        self.vod_start(item, cx);
    }

    /// Plays a finished recording in the window's player with the film controls.
    pub(in crate::app) fn vod_play_recording(&mut self, path: String, channel: String, title: String, cx: &mut Context<Self>) {
        self.set_recordings_page_visible(false, cx);
        let (name, subtitle) = if title.is_empty() { (channel.clone(), String::new()) } else { (title, channel.clone()) };
        let item = VodPlayable {
            name: name.clone(),
            title: name,
            subtitle,
            stream_url: path,
            kind: RECORDING_KIND.into(),
            channel,
            ..Default::default()
        };
        self.vod_open_playable(item, cx);
    }

    /// Whether a recording is playing rather than a catalogue film.
    pub(in crate::app) fn vod_plays_recording(&self) -> bool {
        self.vod.playing.as_ref().is_some_and(|p| p.item.kind == RECORDING_KIND)
    }

    fn vod_start(&mut self, item: VodPlayable, cx: &mut Context<Self>) {
        let generation = self.tv.next_generation();
        self.drop_player();
        self.tv.paused = false;
        self.tv.opening = true;
        self.tv.picture_ready = false;
        self.tv.hold_panel = false;
        self.tv.stage_text.clear();
        self.tv.status_text.clear();
        self.tv.stage_percent = 0;
        self.tv.scrambled = None;
        self.tv.media = None;
        self.tv.audio_track = None;
        self.clear_staying_notice();
        let options = self.vod_player_options();
        let url = item.stream_url.clone();
        let resume = (item.resume_seconds > RESUME_FROM).then_some(item.resume_seconds);
        match resume {
            Some(at) => log::info!("vod: opening {}, resuming at {at:.0} s", item.name),
            None => log::info!("vod: opening {}", item.name),
        }
        self.vod_watching_follow(&item, cx);
        self.vod.playing = Some(VodPlaying { item, resume });
        self.start_player(Source::Url(url), options, generation, cx);
        self.vod_enter_mode(cx);
    }

    /// A film is a regular file, not a live stream: no forced format, plus reconnects for requests that briefly stall.
    fn vod_player_options(&self) -> Options {
        let base = self.player_options(None, false);
        let mut options = Options {
            force_format: None,
            format_options: Vec::new(),
            min_buffer: Duration::from_millis(1_500),
            ..base
        };
        for (key, value) in [
            ("probesize", "5000000"),
            ("analyzeduration", "3000000"),
            ("user_agent", DEFAULT_USER_AGENT),
            ("reconnect", "1"),
            ("reconnect_streamed", "1"),
            ("reconnect_delay_max", "5"),
            ("rw_timeout", "15000000"),
        ] {
            options.format_options.push((key.into(), value.into()));
        }
        options
    }

    /// The film takes the stage; the channel list steps aside and the seek bar replaces the programme bar.
    fn vod_enter_mode(&mut self, cx: &mut Context<Self>) {
        self.take_timeline(SeekOwner::Vod, None);
        self.tv.sidebar_visible = true;
        self.tv.overlay_list = false;
        self.close_menu(cx);
        self.show_controls(None, cx);
        cx.notify();
    }

    /// Leaves the mode and stops playback without deciding what comes next. `stop` releases the player; a channel
    /// opening in its place handles it itself.
    pub(super) fn vod_leave_chrome(&mut self, stop: bool, cx: &mut Context<Self>) {
        self.vod_save_progress();
        self.vod_ramp_cancel();
        self.vod.playing = None;
        self.vod.open_generation += 1;
        self.release_timeline(SeekOwner::Vod);
        if stop {
            self.tv.next_generation();
            self.drop_player();
            self.tv.picture_ready = false;
            self.tv.opening = false;
            self.tv.paused = false;
            self.tv.stage_text.clear();
            self.tv.media = None;
        }
        cx.notify();
    }

    /// The TV button: leaves films entirely, dropping the kept catalogue page.
    pub(in crate::app) fn vod_exit_to_tv(&mut self, cx: &mut Context<Self>) {
        if self.vod.playing.is_none() {
            return;
        }
        self.vod_leave_chrome(true, cx);
        self.vod.watching = None;
        self.tv.sidebar_visible = true;
        self.vod_drop_page(cx);
        self.vod.return_channel = None;
        let channel = self.tv.current.clone();
        self.vod_return_to_television(channel, "vod back", cx);
    }

    /// The catalogue button: back to browsing exactly where it was left, in the same visit.
    pub(in crate::app) fn vod_back_to_catalogue(&mut self, cx: &mut Context<Self>) {
        if self.vod.playing.is_none() {
            return;
        }
        if self.vod_plays_recording() {
            self.vod_leave_chrome(true, cx);
            self.vod.watching = None;
            self.set_recordings_page_visible(true, cx);
            return;
        }
        self.vod_leave_chrome(true, cx);
        self.vod.opened_from_playback = true;
        self.vod_set_page_visible(true, true, cx);
        self.vod_progress_changed(cx);
    }

    /// Player events while a film plays; all are handled here.
    pub(super) fn vod_playback_event(&mut self, event: &Event, cx: &mut Context<Self>) -> bool {
        if self.vod.playing.is_none() {
            return false;
        }
        match event {
            Event::Opened(info) => {
                self.tv.media = Some(info.clone());
                let resume = self.vod.playing.as_mut().and_then(|p| p.resume.take());
                if let (Some(at), Some(playing)) = (resume, &self.tv.player) {
                    if !playing.player.seek(at) {
                        log::info!("vod: the picture cannot be sought; played from the start");
                    }
                }
            }
            Event::AudioTrack(track) => self.tv.audio_track = *track,
            Event::Subtitle(_) | Event::SubtitleTrack(_) | Event::FirstPicture => {}
            Event::State(state) => match state {
                State::Playing => {
                    if !self.tv.picture_ready {
                        self.tv.picture_ready = true;
                        self.push_volume();
                        self.end_state(cx);
                    }
                }
                State::Error(message) => {
                    log::info!("vod: player failed: {message}");
                    self.tv.opening = false;
                    self.tv.stage_text = t("The stream could not be opened").into();
                    self.notify_user(t("The stream could not be opened").into(), Severity::Error, false, cx);
                }
                // Played to the end: saved as finished.
                State::Ended => self.vod_save_progress(),
                _ => {}
            },
        }
        cx.notify();
        true
    }

    /// K on a film: pause and resume in place, saving the position on pause.
    pub(crate) fn vod_toggle_pause(&mut self, cx: &mut Context<Self>) -> bool {
        if self.vod.playing.is_none() {
            return false;
        }
        if let Some(playing) = &self.tv.player {
            if self.tv.paused {
                playing.player.resume();
            } else {
                playing.player.pause();
                self.vod_save_progress();
            }
            self.tv.paused = !self.tv.paused;
        }
        self.show_controls(None, cx);
        cx.notify();
        true
    }

    /// Seeks to `seconds` in the film.
    pub(super) fn vod_seek_to(&mut self, seconds: f64, cx: &mut Context<Self>) {
        let Some((at, length)) = self.seek_span() else { return };
        let target = seconds.clamp(0.0, (length - 1.0).max(0.0));
        if (target - at).abs() < 0.5 {
            return;
        }
        log::info!("vod: seek from {at:.0} s to {target:.0} s");
        if let Some(playing) = &self.tv.player {
            playing.player.seek(target);
        }
        cx.notify();
    }

    /// Saves the film's progress for this computer's profile and every synced device. Nearly finished is saved as
    /// finished; barely started changes nothing.
    pub(super) fn vod_save_progress(&mut self) {
        let Some(entry) = self.vod_progress_entry() else { return };
        let sync = self.sync_running();
        self.tv.write(
            move || {
                let store = IptvStore::open(None)?;
                let profile = store.active_profile()?;
                store.save_vod_progress(&VodProgressEntry { profile, ..entry })?;
                // A film or episode position matters to other devices immediately.
                if sync {
                    crate::app::settings::sync_service().notify_vod_change();
                }
                Ok(())
            },
            "saving where a film was left",
        );
    }

    fn vod_progress_entry(&self) -> Option<VodProgressEntry> {
        let item = &self.vod.playing.as_ref()?.item;
        if item.item_id.is_empty() {
            return None;
        }
        let player = &self.tv.player.as_ref()?.player;
        let duration = player.duration()?;
        let position = player.position()?;
        let (kept, finished) = catalogue::progress_to_save(position, duration)?;
        Some(VodProgressEntry {
            kind: item.kind.clone(),
            source_id: item.source_id,
            item_id: item.item_id.clone(),
            episode_id: item.episode_id.clone(),
            stream_url: item.stream_url.clone(),
            title: if item.title.is_empty() { item.name.clone() } else { item.title.clone() },
            subtitle: item.subtitle.clone(),
            poster_url: item.poster_url.clone(),
            position_seconds: kept,
            duration_seconds: duration,
            updated_ms: chrono::Utc::now().timestamp_millis(),
            profile: String::new(),
            season: item.season,
            episode_number: item.episode_number,
            finished,
        })
    }

    /// On window close during a film: saves its position, written by whichever side releases the player.
    pub(crate) fn vod_quit_job(&self, sync: bool) -> impl FnOnce() + Send + 'static {
        let entry = self.vod_progress_entry();
        move || {
            if let Some(entry) = entry {
                let save = || -> anyhow::Result<()> {
                    let store = IptvStore::open(None)?;
                    let profile = store.active_profile()?;
                    store.save_vod_progress(&VodProgressEntry { profile, ..entry })
                };
                match save() {
                    Ok(()) if sync => crate::app::settings::sync_service().notify_vod_change(),
                    Ok(()) => {}
                    Err(e) => log::info!("vod: progress not saved: {e}"),
                }
            }
        }
    }

    // --- window chrome in this mode ---

    /// The banner while a film plays: its poster in a portrait box and its name, no channel info.
    pub(crate) fn vod_banner(&mut self, palette: &Palette, _: &mut Context<Self>) -> Option<AnyElement> {
        let item = &self.vod.playing.as_ref()?.item;
        let (name, poster_url, channel) = (item.name.clone(), item.poster_url.clone(), item.channel.clone());
        let subtitle = Some(item.subtitle.clone()).filter(|s| !s.is_empty() && *s != name);
        let poster_box = if item.kind == RECORDING_KIND {
            let logo = self.tv.logos.get(&format!("recording:{channel}"), &channel, None);
            ui::logo_plate(logo, crate::app::rows::initials(&channel), 60., 46., palette)
        } else {
            let poster = self.vod.posters.get(&poster_url, BANNER_WIDTH);
            div()
            .flex_none()
            .w(px(42.))
            .h(px(60.))
            .rounded(px(ui::RADIUS_CONTROL))
            .bg(ui::alt_fill(palette))
            .border_1()
            .border_color(glass::hairline(palette))
            .shadow(glass::panel_depth(palette))
            .flex()
            .items_center()
            .justify_center()
            .map(|s| match poster {
                // Images are not clipped by the parent's rounded corners, so they round their own.
                Some(image) => s.child(img(image).size_full().rounded(px(ui::RADIUS_CONTROL - 1.)).object_fit(ObjectFit::Cover)),
                None => s.child(icon("film", 18.).text_color(palette.text_tertiary)),
            })
        };
        Some(
            div()
                .flex()
                .items_center()
                .gap(px(14.))
                .child(poster_box)
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .justify_center()
                        .gap(px(2.))
                        .child(div().truncate().text_size(px(16.)).font_weight(FontWeight::EXTRA_BOLD).child(name))
                        .when_some(subtitle, |s, subtitle| {
                            s.child(div().truncate().text_size(px(12.)).text_color(palette.text_secondary).child(subtitle))
                        }),
                )
                .into_any_element(),
        )
    }
}
