//! Control bar extras for playlist and film channels: previous/next video, open on YouTube, manual quality
//! (switched seamlessly), audio tracks, the seek ramp, and a real pause that also holds the channel clock.

use std::time::{Duration, Instant};

use alptra_engine::iptv::youtube::{self, YoutubeAudioTrack, YoutubeSubtitleTrack};
use gpui::{div, prelude::*, px, AnyElement, Context, FontWeight, MouseButton, MouseDownEvent, Window};

use super::super::menus::MenuAction;
use super::super::seek::SEEK_STEP;
use super::super::tv::MenuKind;
use super::super::glass;
use super::super::ui::{bar_button, icon, tabular, tip, MenuEntry, RADIUS_CHIP};
use super::media;
use super::AlptraApp;
use crate::i18n::{f, t};
use crate::theme::Palette;

/// A key event this soon after the previous one means the key is held.
const RAMP_HELD: Duration = Duration::from_millis(150);
/// Released this long, the jump is performed.
const RAMP_COMMIT: Duration = Duration::from_millis(450);

/// Selection in the quality and track menus.
#[derive(Clone, Debug)]
pub enum MenuChoice {
    Height(i32, Option<String>),
    Audio(YoutubeAudioTrack),
    Subtitles(YoutubeSubtitleTrack),
    SubtitlesOff,
    Settings(Box<super::super::rows::Row>),
}

#[derive(Default)]
pub struct Controls {
    /// When a playlist channel was paused, so its clock can wait as long.
    paused_at: Option<Instant>,
    ramp_direction: i32,
    ramp_seconds: f64,
    ramp_from: f64,
    ramp_last_key: Option<Instant>,
    ramp_held_since: Option<Instant>,
    ramp_tick_at: Option<Instant>,
    /// The ramp's jump indicator is shown until this moment.
    pub hint_until: Option<Instant>,
    pub hint: Option<(i32, i64)>,
}

impl Controls {
    pub fn ramping(&self) -> bool {
        self.ramp_direction != 0
    }
}

impl AlptraApp {
    pub(super) fn youtube_on_screen(&self) -> bool {
        self.youtube.on_air.as_ref().is_some_and(|o| o.generation == self.tv.generation())
    }

    fn movie_on_screen(&self) -> bool {
        self.youtube.movie.as_ref().is_some_and(|m| m.generation == self.tv.generation())
    }

    // --- pause ---

    /// K on a playlist or film channel: toggles pause. False when TV behaviour applies.
    pub(in crate::app) fn youtube_toggle_pause(&mut self, cx: &mut Context<Self>) -> bool {
        if !self.youtube_on_screen() && !self.movie_on_screen() {
            return false;
        }
        let Some(playing) = &self.tv.player else { return false };
        if self.tv.paused {
            playing.player.resume();
            self.tv.paused = false;
            let paused = self.youtube.controls.paused_at.take().map_or(0.0, |at| at.elapsed().as_secs_f64());
            if paused > 0.5 {
                if self.youtube_on_screen() {
                    self.move_clock(-paused, cx);
                } else {
                    self.move_movie_clock(-paused, cx);
                }
            }
            log::info!("youtube: resumed after {paused:.1} s paused");
        } else {
            playing.player.pause();
            self.tv.paused = true;
            self.youtube.controls.paused_at = Some(Instant::now());
            self.end_transition();
            log::info!("youtube: paused");
        }
        self.show_controls(None, cx);
        cx.notify();
        true
    }

    // --- seeking ---

    /// Seeks to a time; the channel clock moves by the same amount so a reopen lands there too.
    pub(super) fn seek_on_demand_to(&mut self, seconds: f64, cx: &mut Context<Self>) {
        let Some((at, length)) = self.seek_span_now() else { return };
        let target = seconds.clamp(0.0, (length - 1.0).max(0.0));
        if (target - at).abs() < 0.5 {
            return;
        }
        if self.movie_on_screen() {
            self.move_movie_clock(target - at, cx);
            log::info!("movie channel: from {at:.0} s to {target:.0} s");
        } else if let Some(on_air) = self.youtube.on_air.clone() {
            self.move_clock(target - at, cx);
            self.hide_sponsor_skip();
            self.youtube.seeked_at = Some(Instant::now());
            log::info!("youtube: {} from {at:.0} s to {target:.0} s", on_air.video_id);
        }
        if let Some(playing) = &self.tv.player {
            playing.player.seek(target);
        }
        cx.notify();
    }

    /// Actual position and duration of playback, not the dragged ones.
    fn seek_span_now(&self) -> Option<(f64, f64)> {
        let (_, length) = self.seek_span()?;
        Some((self.picture_position().unwrap_or(0.0).clamp(0.0, length), length))
    }

    /// Arrow seek: a press jumps ten seconds and presses accumulate; holding speeds the jump up.
    /// The timeline previews the target, and a single seek is made on release.
    pub(super) fn nudge_seek(&mut self, direction: i32, held: bool, cx: &mut Context<Self>) {
        let Some((at, _)) = self.seek_span_now() else { return };
        let now = Instant::now();
        let c = &mut self.youtube.controls;
        if c.ramp_direction != direction {
            if c.ramp_direction != 0 {
                self.commit_ramp(cx);
            }
            let c = &mut self.youtube.controls;
            c.ramp_direction = direction;
            c.ramp_seconds = 0.0;
            c.ramp_from = at;
            c.ramp_last_key = None;
            c.ramp_tick_at = Some(now);
        }
        let c = &mut self.youtube.controls;
        if !held {
            c.ramp_seconds += SEEK_STEP;
            c.ramp_held_since = Some(now);
        }
        c.ramp_last_key = Some(now);
        self.ensure_youtube_ticking(cx);
        self.show_ramp(cx);
        self.show_controls(None, cx);
    }

    /// Target of the jump, clamped to the video.
    fn ramp_target(&mut self) -> Option<f64> {
        let (_, length) = self.seek_span()?;
        let c = &mut self.youtube.controls;
        let target = (c.ramp_from + f64::from(c.ramp_direction) * c.ramp_seconds).clamp(0.0, (length - 1.0).max(0.0));
        c.ramp_seconds = (target - c.ramp_from).abs();
        Some(target)
    }

    fn show_ramp(&mut self, cx: &mut Context<Self>) {
        let Some(target) = self.ramp_target() else { return };
        let c = &mut self.youtube.controls;
        c.hint = Some((c.ramp_direction, c.ramp_seconds.round() as i64));
        c.hint_until = None;
        self.seek.dragging = Some(target);
        cx.notify();
    }

    pub(super) fn step_ramp(&mut self, cx: &mut Context<Self>) {
        if !self.youtube.controls.ramping() {
            return;
        }
        if self.seek_span().is_none() {
            self.cancel_ramp();
            return;
        }
        let now = Instant::now();
        let c = &mut self.youtube.controls;
        let elapsed = c.ramp_tick_at.map_or(0.0, |at| now.duration_since(at).as_secs_f64());
        c.ramp_tick_at = Some(now);
        let last = c.ramp_last_key.unwrap_or(now);
        if now.duration_since(last) < RAMP_HELD {
            // Held: speeds up over time, from 20 to 90 seconds per second.
            let held_for = c.ramp_held_since.map_or(0.0, |at| now.duration_since(at).as_secs_f64());
            let speed = if held_for < 1.5 { 20.0 } else if held_for < 4.0 { 40.0 } else { 90.0 };
            c.ramp_seconds += speed * elapsed;
            self.show_ramp(cx);
            return;
        }
        if now.duration_since(last) >= RAMP_COMMIT {
            self.commit_ramp(cx);
        }
    }

    fn commit_ramp(&mut self, cx: &mut Context<Self>) {
        if !self.youtube.controls.ramping() {
            return;
        }
        let target = self.ramp_target();
        self.youtube.controls.ramp_direction = 0;
        self.youtube.controls.hint_until = Some(Instant::now() + Duration::from_millis(750));
        self.seek.dragging = None;
        if let Some(target) = target {
            self.seek_on_demand_to(target, cx);
        }
        cx.notify();
    }

    pub(super) fn cancel_ramp(&mut self) {
        let c = &mut self.youtube.controls;
        if c.ramp_direction != 0 {
            c.ramp_direction = 0;
            self.seek.dragging = None;
        }
        c.hint = None;
        c.hint_until = None;
    }

    // --- previous / next video ---

    /// Jumps to the start of the next or previous video; the clock moves with it, like a skip.
    pub(super) fn skip_video(&mut self, step: i32, cx: &mut Context<Self>) {
        if self.movie_on_screen() {
            self.skip_movie(step, cx);
            return;
        }
        let generation = self.tv.generation();
        let Some(on_air) = self.youtube.on_air.clone().filter(|o| o.generation == generation) else { return };
        let count = on_air.state.videos.len();
        if self.youtube.changing_video || self.youtube.opening_switch == Some(generation) || count < 2 {
            return;
        }
        let at = self.picture_position().unwrap_or(0.0).max(0.0);
        self.end_transition();
        self.forget_upgrade();
        self.hide_sponsor_skip();
        self.youtube.up_next_clear();
        self.show_controls(None, cx);
        if self.tv.paused {
            self.tv.paused = false;
            self.youtube.controls.paused_at = None;
        }
        if step > 0 {
            let spot = self.clock_spot(&on_air.state);
            let left = if spot.index == on_air.index {
                spot.left.max(0.0)
            } else {
                (f64::from(on_air.video().seconds) - at).max(0.0)
            };
            let ready = self.youtube.handover.prepared.as_ref().is_some_and(|p| {
                p.generation == generation && p.index == (on_air.index + 1) % count
            });
            if ready {
                log::info!("youtube: on to the next video, already open, {left:.0} s skipped");
                self.skip_to_prepared(&on_air, left, cx);
                return;
            }
            log::info!("youtube: on to the next video, {left:.0} s skipped");
            self.move_clock(left, cx);
        } else {
            let previous = (on_air.index + count - 1) % count;
            let back = at + f64::from(on_air.state.videos[previous].seconds);
            log::info!("youtube: back to the video before, {}", on_air.state.videos[previous].id);
            self.move_clock(-back, cx);
        }
        self.reopen_playlist(on_air, cx);
    }

    /// Opens the video on YouTube at the current position, in its playlist; pauses playback here.
    fn open_on_youtube(&mut self, cx: &mut Context<Self>) {
        let Some(on_air) = self.youtube.on_air.clone().filter(|o| o.generation == self.tv.generation()) else {
            return;
        };
        let at = self.picture_position().unwrap_or(0.0).max(0.0) as u64;
        let address = media::watch_address(&on_air.video_id, Some(&on_air.playlist_id), at);
        log::info!("youtube: {} opened on YouTube at {at} s", on_air.video_id);
        if !self.tv.paused {
            self.youtube_toggle_pause(cx);
        }
        cx.open_url(&address);
    }

    // --- quality ---

    /// "Auto 720p" or "720p" on the quality button.
    fn quality_height(&self) -> String {
        let height = self.youtube.on_air.as_ref().map_or(0, |o| o.height);
        if height > 0 { format!("{height}p") } else { "—".to_owned() }
    }

    fn quality_text(&self) -> String {
        let shown = self.quality_height();
        if self.youtube.height_choice > 0 { shown } else { f("Auto {0}", &[&shown]) }
    }

    /// Heights available for the current video, YouTube's auto choice first, the active one marked.
    pub(in crate::app) fn youtube_quality_entries(&self, entries: &mut Vec<MenuEntry<MenuAction>>) {
        let Some(on_air) = self.youtube.on_air.as_ref() else { return };
        let media = self.current_media();
        entries.push(MenuEntry::choice(
            t("Automatic"),
            self.youtube.height_choice <= 0,
            MenuAction::Youtube(MenuChoice::Height(0, None)),
        ));
        entries.push(MenuEntry::heading(t(if on_air.used_account { "Account session" } else { "Anonymous session" })));
        if let Some(playing) = &on_air.picture {
            entries.push(MenuEntry::heading(media::picture_description(playing)));
        }
        let choices = media.map(|m| if m.choices.is_empty() { m.pictures } else { m.choices }).unwrap_or_default();
        if choices.is_empty() {
            entries.push(MenuEntry::heading(t("This video has no other quality")));
            return;
        }
        entries.push(MenuEntry::separator());
        // One row per height; heights available in several codecs get a codec submenu.
        let mut heights: Vec<i32> = choices.iter().map(|p| p.height).collect();
        heights.sort_unstable_by(|a, b| b.cmp(a));
        heights.dedup();
        for height in heights {
            let pictures: Vec<_> = choices.iter().filter(|p| p.height == height).collect();
            if let [picture] = pictures[..] {
                entries.push(self.picture_entry(picture));
                continue;
            }
            let on = pictures.iter().any(|p| self.picture_chosen(p));
            entries.push(MenuEntry::opener(format!("{height}p"), on, MenuAction::QualityGroup(height)));
        }
    }

    /// Submenu of one height: its streams per codec.
    pub(in crate::app) fn youtube_quality_pictures(&self, height: i32) -> Vec<MenuEntry<MenuAction>> {
        let Some(media) = self.current_media() else { return Vec::new() };
        let choices = if media.choices.is_empty() { media.pictures } else { media.choices };
        choices.iter().filter(|p| p.height == height).map(|p| self.picture_entry(p)).collect()
    }

    fn picture_chosen(&self, picture: &youtube::YoutubeStartPicture) -> bool {
        let Some(on_air) = self.youtube.on_air.as_ref() else { return false };
        self.youtube.height_choice > 0
            && match &on_air.picture {
                Some(shown) => shown.video_url == picture.video_url,
                None => picture.height == on_air.height,
            }
    }

    fn picture_entry(&self, picture: &youtube::YoutubeStartPicture) -> MenuEntry<MenuAction> {
        let family = youtube::codec_family(&picture.codec);
        MenuEntry::choice(
            media::picture_description(picture),
            self.picture_chosen(picture),
            MenuAction::Youtube(MenuChoice::Height(picture.height, Some(family))),
        )
    }

    /// A height was chosen: the current video switches seamlessly; following videos open in it.
    fn choose_height(&mut self, height: i32, codec: Option<String>, cx: &mut Context<Self>) {
        self.youtube.height_choice = height;
        self.youtube.codec_choice = if height > 0 { codec } else { None };
        self.forget_preparation();
        log::info!(
            "youtube: quality chosen {}{}",
            if height > 0 { format!("{height}p") } else { "automatic".into() },
            self.youtube.codec_choice.as_deref().map(|c| format!(" {c}")).unwrap_or_default()
        );
        let generation = self.tv.generation();
        let Some(on_air) = self.youtube.on_air.clone().filter(|o| o.generation == generation) else { return };
        let Some(current) = self.current_media() else { return };
        let wanted = media::picture_for(&current, height, self.youtube.codec_choice.as_deref());
        let same = match &on_air.picture {
            Some(playing) => wanted.video_url == playing.video_url,
            None => wanted.height == on_air.height,
        };
        if same {
            self.forget_upgrade();
            return;
        }
        self.notify_user(f("Changing to {0}p", &[&wanted.height]), super::super::tv::Severity::Informational, false, cx);
        self.begin_upgrade(&on_air.channel, on_air.video_id.clone(), generation, wanted, cx);
    }

    // --- audio ---

    /// Track menu for a YouTube video: audio languages and subtitles. False when none is on screen.
    pub(in crate::app) fn youtube_track_entries(&self, entries: &mut Vec<MenuEntry<MenuAction>>) -> bool {
        if !self.youtube_on_screen() {
            return false;
        }
        let Some(media) = self.current_media() else { return false };
        let chosen = media::audio_track_for(&media, self.youtube.audio_choice.as_deref(), &self.youtube.preferred_audio);
        let playing = chosen.map(|t| t.language.clone()).or(media.audio_language.clone()).unwrap_or_default();
        if !media.audio_tracks.is_empty() {
            entries.push(MenuEntry::heading(t("Audio")));
        }
        for track in &media.audio_tracks {
            let label = if track.original { format!("{}  ·  {}", track.name, t("original")) } else { track.name.clone() };
            entries.push(MenuEntry::choice(
                label,
                track.language.eq_ignore_ascii_case(&playing),
                MenuAction::Youtube(MenuChoice::Audio(track.clone())),
            ));
        }
        self.youtube_subtitle_entries(entries);
        !entries.is_empty()
    }

    /// Another audio language: switched the same way as a quality upgrade.
    fn choose_audio_track(&mut self, track: YoutubeAudioTrack, cx: &mut Context<Self>) {
        let generation = self.tv.generation();
        let Some(on_air) = self.youtube.on_air.clone().filter(|o| o.generation == generation) else { return };
        let Some(current) = self.current_media() else { return };
        self.youtube.audio_choice = Some(track.language.clone());
        self.forget_preparation();
        log::info!("youtube: sound in {} for {}", track.language, on_air.video_id);
        let wanted = match &on_air.picture {
            Some(picture) if picture.video_url != current.video_url => current.with_picture(picture),
            _ => current,
        };
        self.begin_upgrade(&on_air.channel, on_air.video_id.clone(), generation, wanted, cx);
    }

    pub(in crate::app) fn youtube_menu_chosen(&mut self, choice: MenuChoice, cx: &mut Context<Self>) {
        match choice {
            MenuChoice::Height(height, codec) => self.choose_height(height, codec, cx),
            MenuChoice::Audio(track) => self.choose_audio_track(track, cx),
            MenuChoice::Subtitles(track) => self.choose_youtube_subtitles(Some(track), cx),
            MenuChoice::SubtitlesOff => self.choose_youtube_subtitles(None, cx),
            MenuChoice::Settings(row) => self.open_channel_settings(*row, cx),
        }
    }

    // --- bar ---

    /// Bar buttons next to the transport, for an on-screen playlist or film channel.
    pub(in crate::app) fn youtube_transport_buttons(&mut self, palette: &Palette, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let youtube = self.youtube_on_screen();
        let movie = self.movie_on_screen();
        if !youtube && !movie {
            return Vec::new();
        }
        let weak = cx.entity().downgrade();
        let button = |id: &'static str, name: &'static str, size: f32, tooltip: &str, act: fn(&mut AlptraApp, &mut Context<AlptraApp>)| {
            let weak = weak.clone();
            crate::app::dock_focus::walkable(&self.tv.dock_cursor, id, bar_button(id, name, size, false, palette), palette)
                .tooltip(tip(tooltip.to_owned(), *palette))
                .on_click(move |_, _, cx| {
                    let _ = weak.update(cx, act);
                })
                .into_any_element()
        };
        vec![
            button("youtube-previous", "skip-back", 15., t("Previous video"), |app, cx| app.skip_video(-1, cx)),
            button("youtube-next", "skip-forward", 15., t("Next video"), |app, cx| app.skip_video(1, cx)),
        ]
    }

    /// Quality button and Open on YouTube button, for an on-screen playlist channel.
    pub(in crate::app) fn youtube_bar_buttons(&mut self, palette: &Palette, cx: &mut Context<Self>) -> Vec<AnyElement> {
        if !self.youtube_on_screen() {
            return Vec::new();
        }
        // Little room: only the height; the menu shows whether it was chosen manually.
        let quality_text = if self.tv.dock_tight { self.quality_height() } else { self.quality_text() };
        let quality = self.quality_chip(quality_text, palette, cx);
        let weak = cx.entity().downgrade();
        let open = crate::app::dock_focus::walkable(&self.tv.dock_cursor, "youtube-open", bar_button("youtube-open", "external", 16., false, palette), palette)
            .tooltip(tip(t("Open on YouTube"), *palette))
            .on_click(move |_, _, cx| {
                let _ = weak.update(cx, |app, cx| app.open_on_youtube(cx));
            })
            .into_any_element();
        vec![quality, open]
    }

    /// Quality button showing the height in use; opens the quality menu.
    pub(in crate::app) fn quality_chip(&self, text: String, palette: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let weak = cx.entity().downgrade();
        let open_menu = self.tv.menu.is_some_and(|m| m.kind == MenuKind::Quality);
        let (hover, over) = (glass::pane_hover(palette), palette.text);
        let quality_spot = crate::app::ui::Spot::default();
        let tight = self.tv.dock_tight;
        // Wide enough for the longest label, so a height change does not shift neighbouring buttons.
        let longest = if tight { "2160p".to_owned() } else { f("Auto {0}", &[&"2160p"]) };
        let width = 7.2 * longest.chars().count() as f32 + if tight { 34. } else { 54. };
        let chip = div()
            .id("youtube-quality")
            .relative()
            .child(crate::app::ui::spot_probe(&quality_spot))
            .flex_none()
            .w(px(width))
            .h(px(28.))
            .pl(px(9.))
            .pr(px(7.))
            .mx(px(2.))
            .flex()
            .items_center()
            .gap(px(6.))
            .rounded(px(RADIUS_CHIP))
            .border_1()
            .cursor_pointer()
            .when(open_menu, |s| s.bg(glass::tint(palette)).border_color(glass::lit_edge(palette)).text_color(palette.focus))
            .when(!open_menu, |s| {
                s.bg(palette.layer).border_color(glass::hairline(palette)).text_color(palette.text_secondary).hover(move |s| s.bg(hover).text_color(over))
            })
            .tooltip(tip(t("Quality"), *palette))
            .on_mouse_down(MouseButton::Left, {
                let weak = weak.clone();
                move |event: &MouseDownEvent, _: &mut Window, cx: &mut gpui::App| {
                    let at = crate::app::menus::menu_point(MenuKind::Quality, &quality_spot, event.position);
                    let _ = weak.update(cx, |app, cx| app.open_menu(MenuKind::Quality, at, cx));
                    cx.stop_propagation();
                }
            })
            .when(!tight, |s| s.child(icon("sliders", 14.)))
            .child(tabular(div()).flex_1().min_w_0().text_center().text_size(px(12.)).font_weight(FontWeight::SEMIBOLD).whitespace_nowrap().child(text))
            .child(icon("chevron-up", 11.).opacity(0.7));
        // Focus ring drawn after the border, which would otherwise hide it.
        crate::app::dock_focus::walkable(&self.tv.dock_cursor, "youtube-quality", chip, palette)
            .into_any_element()
    }
}
