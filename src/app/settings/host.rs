//! Window side of the settings page: opening, closing, and applying changes immediately.

use alptra_engine::catalog::settings_schema as schema;
use gpui::{div, prelude::*, AnyElement, Context, Entity, Subscription, Window};

use super::{SettingsEvent, SettingsView, Usage};
use crate::app::AlptraApp;
use crate::settings::ThemeMode;

/// The settings page while open; created on open, dropped on close.
#[derive(Default)]
pub struct SettingsHost {
    open: Option<Open>,
    /// The window's own keyboard handling resumes on the next draw.
    refocus: bool,
    /// The title bar's light/dark mode follows a newly chosen theme.
    restyle: bool,
    pub(super) search: super::search_host::SearchHold,
    pub(super) refresh: super::list_refresh::ListRefresh,
}

struct Open {
    view: Entity<SettingsView>,
    /// Created but not yet given a window to open in.
    pending: bool,
    group: Option<&'static str>,
    /// A setting is being previewed on the window itself, with the page pulled back.
    peek: bool,
    _events: Subscription,
}

impl AlptraApp {
    pub(in crate::app) fn open_settings(&mut self, cx: &mut Context<Self>) {
        self.open_settings_at(None, cx);
    }

    /// Opens the settings, at a given page if named.
    pub(in crate::app) fn open_settings_at(&mut self, group: Option<&'static str>, cx: &mut Context<Self>) {
        log::info!("settings opened");
        self.wake_receiver(cx);
        if let Some(open) = &mut self.settings_host.open {
            if group.is_some() {
                open.group = group;
                open.pending = true;
            }
            cx.notify();
            return;
        }
        let writes = self.tv.store_writes.clone();
        let mode = self.theme_mode;
        let host = cx.entity().downgrade();
        let view = cx.new(|cx| SettingsView::new(host, writes, mode, cx));
        let events = cx.subscribe(&view, |app, view, event, cx| app.settings_event(&view, event.clone(), cx));
        self.settings_host.open = Some(Open { view, pending: true, group, peek: false, _events: events });
        cx.notify();
    }

    /// The page, if it is open.
    pub(in crate::app) fn settings_view(&self) -> Option<Entity<SettingsView>> {
        self.settings_host.open.as_ref().map(|open| open.view.clone())
    }

    pub(in crate::app) fn settings_open(&self) -> bool {
        self.settings_host.open.is_some()
    }

    /// What the window shows now, for a page to snapshot; None before the picture is up.
    pub(in crate::app) fn picture_surface(&self) -> Option<alptra_player::SurfaceInfo> {
        let ready = self.tv.picture_ready && !self.multiview.on;
        self.tv.player.as_ref().filter(|_| ready).and_then(|p| p.player.surface())
    }

    /// Whether the page covers the window: not while a setting is previewed through it.
    pub(in crate::app) fn settings_cover(&self) -> bool {
        self.settings_host.open.as_ref().is_some_and(|open| !open.peek)
    }

    pub(in crate::app) fn close_settings(&mut self, cx: &mut Context<Self>) {
        if self.settings_host.open.take().is_some() {
            log::info!("settings closed");
            self.settings_host.refocus = true;
            cx.notify();
        }
    }

    /// The page over everything below the title bar.
    pub(in crate::app) fn settings_layer(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        if std::mem::take(&mut self.settings_host.restyle) {
            crate::app::glass::set_dark(window, crate::theme::is_dark(self.theme_mode, window.appearance()));
        }
        if std::mem::take(&mut self.settings_host.refocus) {
            let focus = self.tv.focus.clone();
            window.defer(cx, move |window, _| window.focus(&focus));
        }
        let open = self.settings_host.open.as_mut()?;
        if std::mem::take(&mut open.pending) {
            let view = open.view.clone();
            let group = open.group.take();
            window.defer(cx, move |window, cx| {
                view.update(cx, |view, cx| {
                    view.open(window, cx);
                    if let Some(group) = group {
                        view.show_group(group, window, cx);
                    }
                });
            });
        }
        // A window page: the whole content column under the title bar, with its list docked left.
        Some(div().absolute().inset_0().child(open.view.clone()).into_any_element())
    }

    fn settings_event(&mut self, view: &Entity<SettingsView>, event: SettingsEvent, cx: &mut Context<Self>) {
        match event {
            SettingsEvent::Closed => self.close_settings(cx),
            SettingsEvent::Changed(key) => {
                let value = view.read(cx).int(key);
                self.apply_setting(key, value, cx);
            }
            SettingsEvent::Preview(key, value) => self.preview_setting(key, value, cx),
            SettingsEvent::Peek(on) => {
                if let Some(open) = &mut self.settings_host.open {
                    open.peek = on;
                }
                if on {
                    self.show_controls(None, cx);
                }
                // The window's light shows behind the setting while it is previewed.
                cx.notify();
            }
            SettingsEvent::UsageChanged(usage) => self.usage_changed(usage, cx),
            SettingsEvent::SetupRequested => {
                self.close_settings(cx);
                self.open_setup(true, cx);
            }
            SettingsEvent::WhatsNewRequested => {
                self.close_settings(cx);
                self.show_release_article(cx);
            }
            SettingsEvent::TourRequested => {
                self.close_settings(cx);
                self.show_tour(crate::app::tour::deck(), None, None, cx);
            }
            SettingsEvent::RestartRequested => self.restart_for_maintenance(cx),
            SettingsEvent::VodMetadataStartRequested => self.start_vod_metadata_cache(true, cx),
            SettingsEvent::YoutubeSignInRequested => self.youtube_sign_in(cx),
        }
    }

    /// Applies a just-saved setting immediately where the window is affected.
    pub(in crate::app) fn apply_setting(&mut self, key: &'static str, value: i32, cx: &mut Context<Self>) {
        match key {
            "language" => {
                self.update_tray();
                cx.notify();
            }
            "app_theme" => {
                self.theme_mode = ThemeMode::from_setting(value);
                self.settings_host.restyle = true;
                if let Some(open) = &self.settings_host.open {
                    let mode = self.theme_mode;
                    let view = open.view.clone();
                    cx.defer(move |cx| view.update(cx, |view, cx| view.set_theme(mode, cx)));
                }
                cx.notify();
            }
            "volume" => {
                self.tv.settings.volume = value.clamp(0, 100);
                self.push_volume();
                cx.notify();
            }
            "muted" => {
                self.tv.settings.muted = value != 0;
                self.push_volume();
                cx.notify();
            }
            "video_aspect" => {
                self.tv.settings.aspect = value.clamp(0, 5);
                log::info!("aspect {}", self.tv.settings.aspect);
                cx.notify();
            }
            "panel_width" => {
                self.tv.panel_width = value.clamp(15, 50) as f32;
                self.tv.settings.panel_width = self.tv.panel_width;
                cx.notify();
            }
            "timezone_offset_minutes" => {
                self.tv.settings.clock_offset_minutes = value;
                self.refresh_guide(cx);
                cx.notify();
            }
            "open_last_channel" => self.tv.settings.open_last_channel = value != 0,
            "fallback_no_receiver" => self.tv.settings.fallback_no_receiver = value != 0,
            "fallback_on_failure" => self.tv.settings.fallback_on_failure = value != 0,
            "font_scale" => self.set_interface_size(value, cx),
            "transparency" => self.set_transparency(value, cx),
            // Read back from the store once the page's write has landed.
            key if key.starts_with("discord_") => {
                crate::app::tv::after(cx, std::time::Duration::from_millis(400), |app, cx| app.configure_discord(cx))
            }
            "blank_on_switch" => {
                self.tv.settings.blank_on_switch = value != 0;
                self.end_channel_transition();
            }
            "channel_transition" => self.tv.settings.channel_transition = value.clamp(0, 5),
            "channel_transition_speed" => self.tv.settings.channel_transition_speed = value.clamp(0, 2),
            "hwdec_mode" => self.tv.settings.hardware_decoding = value != 3,
            super::IPTV_CHANGED_KEY => {
                self.reload_lists(None, cx);
                self.vod_lists_refreshed(cx);
            }
            super::SATELLITE_CHANGED_KEY | "satellite" => self.reload_lists(None, cx),
            super::RECEIVER_READY_KEY => {
                if self.tv.ownership.is_some() {
                    self.warm_up_receiver(cx);
                } else {
                    log::info!("receiver ready, but this window does not hold it");
                }
            }
            super::PROFILE_CHANGED_KEY => self.vod_continue_watching_changed(cx),
            key if key.starts_with("discord_") => stub("Discord presence (MainWindow.ConfigureDiscordPresence)"),
            "tmdb_api_key" | "omdb_api_key" | "tmdb_enabled" | "omdb_enabled" => {
                stub("the film metadata cache (MainWindow.StartVodMetadataCache)")
            }
            "ambient_dim" => {
                self.tv.settings.ambient_dim = value.clamp(0, 90);
                self.set_ambient_dim(value, cx);
            }
            "ambient_light" => {
                self.tv.settings.ambient_light = value != 0;
                self.set_ambient_on(value != 0, cx);
            }
            "copyright_mode" => {
                self.tv.settings.copyright_mode = value != 0;
                self.set_copyright_stored(value != 0, cx);
            }
            "window_follows_picture" => {
                self.tv.settings.window_follows_picture = value != 0;
                self.refit_window(cx);
            }
            "animate_window_shape" => self.tv.settings.animate_window_shape = value != 0,
            "full_screen_controls" => self.tv.settings.controls_on_pointer_move = value == 0,
            key if crate::app::subtitle_style::owns(key) => {
                let style = self.subtitles.style.with(key, value);
                self.set_subtitle_style(style, cx);
            }
            "default_audio_language_code" | "audio_language_2" | "default_subtitle_language_code" | "subtitle_language_2" => {
                self.reread_track_languages(cx)
            }
            key if schema::find(key).is_some() => log::debug!("setting {key} saved; read when next used"),
            key => log::debug!("settings signal {key}"),
        }
    }

    /// A slider value shown before it is saved.
    fn preview_setting(&mut self, key: &'static str, value: i32, cx: &mut Context<Self>) {
        match key {
            "panel_width" => {
                self.tv.panel_width = value.clamp(15, 50) as f32;
                cx.notify();
            }
            "volume" => {
                self.tv.settings.volume = value.clamp(0, 100);
                self.push_volume();
            }
            "transparency" => self.set_transparency(value, cx),
            "ambient_dim" => self.set_ambient_dim(value, cx),
            key if crate::app::subtitle_style::owns(key) => {
                let style = self.subtitles.style.with(key, value);
                self.set_subtitle_style(style, cx);
            }
            _ => {}
        }
    }

    fn usage_changed(&mut self, usage: Usage, cx: &mut Context<Self>) {
        self.change_usage(crate::app::setup::Usage(usage.0.clamp(0, 3) as u8), cx);
    }
}

/// Requests to parts of the window that are not built yet.
fn stub(what: &str) {
    log::info!("settings: not built yet: {what}");
}
