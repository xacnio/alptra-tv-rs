//! The window's title bar: the mark, the page tabs, the channel search, the receiver's state, the menu
//! behind the gear, the clock and the caption buttons.

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use gpui::{div, img, prelude::*, px, AnyElement, Context, FontWeight, Window, WindowControlArea};

use super::receiver::gauges;
use super::settings::{RECEIVER_GROUP, SHARING_GROUP, SYNC_GROUP};
use super::tv::MenuKind;
use super::ui::{self, icon, tip};
use super::{glass, AlptraApp};
use crate::i18n::t;
use crate::theme::Palette;

pub const TITLEBAR_H: f32 = 44.;
/// Room for the system's window buttons at the left of the title bar on macOS.
const MAC_BUTTONS_W: f32 = 84.;
/// The space round the picture's panel and between page columns.
pub const GUTTER: f32 = 12.;

/// Whether the clock's minute tick runs.
static CLOCK: AtomicBool = AtomicBool::new(false);

/// Where the tabs and the gear's menu lead.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Destination {
    Tv,
    Guide,
    Films,
    Recordings,
    Manager,
    Settings,
}

impl Destination {
    fn icon(self) -> &'static str {
        match self {
            Self::Tv => "tv",
            Self::Guide => "calendar",
            Self::Films => "film",
            Self::Recordings => "record-dot",
            Self::Manager => "list-ordered",
            Self::Settings => "gear",
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Tv => t("Live TV"),
            Self::Guide => t("Guide"),
            Self::Films => t("Films"),
            Self::Recordings => t("Recordings"),
            Self::Manager => t("Channel manager"),
            Self::Settings => t("Settings"),
        }
    }

    fn tooltip(self) -> &'static str {
        match self {
            Self::Tv => t("Live TV · Channel list (Ctrl+B)"),
            Self::Guide => t("Guide (G)"),
            Self::Films => t("Films and series"),
            Self::Recordings => t("Recordings"),
            Self::Manager => t("Channel manager"),
            Self::Settings => t("Settings (S)"),
        }
    }

    fn id(self) -> &'static str {
        match self {
            Self::Tv => "tab-tv",
            Self::Guide => "tab-guide",
            Self::Films => "tab-films",
            Self::Recordings => "tab-recordings",
            Self::Manager => "tab-manager",
            Self::Settings => "tab-settings",
        }
    }
}

/// Where the drag area means nothing to the system: the window manager is asked to move,
/// and a double click does what the system's title bar does.
fn drag_by_hand<E: InteractiveElement>(element: E) -> E {
    element.on_mouse_down(gpui::MouseButton::Left, |event, window, _| {
        if event.click_count == 2 {
            if cfg!(target_os = "macos") {
                window.titlebar_double_click();
            } else {
                window.zoom_window();
            }
        } else {
            window.start_window_move();
        }
    })
}

/// A window caption button: 46 wide, square, red under the pointer for close.
fn caption(id: &'static str, name: &'static str, area: WindowControlArea, palette: &Palette) -> impl IntoElement {
    let close = area == WindowControlArea::Close;
    let hover = if close { palette.close_hover } else { palette.caption_hover };
    let (rest, over) = (palette.text_secondary, if close { palette.on_accent } else { palette.text });
    div()
        .id(id)
        .group(id)
        .w(px(46.))
        .h_full()
        .flex()
        .items_center()
        .justify_center()
        .window_control_area(area)
        // Only Windows acts on the areas; elsewhere the window is asked directly.
        .when(cfg!(not(windows)), |s| {
            s.on_click(move |_, window, cx| match area {
                WindowControlArea::Min => window.minimize_window(),
                WindowControlArea::Max => window.zoom_window(),
                WindowControlArea::Close => super::shell::request_close(window, cx),
                _ => {}
            })
        })
        .hover(move |s| s.bg(hover))
        .child(icon(name, 10.).text_color(rest).group_hover(id, move |s| s.text_color(over)))
}

impl AlptraApp {
    /// The page the window shows now, as the tabs light it.
    pub(super) fn destination(&self) -> Destination {
        if self.settings_open() {
            Destination::Settings
        } else if self.manager_open() {
            Destination::Manager
        } else if self.guide_open() {
            Destination::Guide
        } else if self.recordings_page_open() {
            Destination::Recordings
        } else if self.vod.open {
            Destination::Films
        } else {
            Destination::Tv
        }
    }

    /// Back to television from whatever page or film is up.
    pub(super) fn leave_for_tv(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.close_settings(cx);
        if self.manager_open() {
            self.toggle_manager(window, cx);
        }
        self.set_guide_visible(false, cx);
        self.set_recordings_page_visible(false, cx);
        if self.vod.open {
            self.vod_return_to_tv_from_page(cx);
        } else if self.vod_title_mode() {
            self.vod_exit_to_tv(cx);
        }
    }

    /// A tab's click: to its page, or for the page already up, what it toggles.
    pub(super) fn go_to(&mut self, to: Destination, window: &mut Window, cx: &mut Context<Self>) {
        let here = self.destination();
        match to {
            Destination::Tv if here == Destination::Tv && !self.vod_title_mode() => self.toggle_sidebar(cx),
            Destination::Tv => self.leave_for_tv(window, cx),
            Destination::Settings if here == Destination::Settings => self.close_settings(cx),
            Destination::Settings => self.open_settings(cx),
            Destination::Films => {
                self.close_settings(cx);
                if self.manager_open() {
                    self.toggle_manager(window, cx);
                }
                if !self.vod.open {
                    if self.vod_title_mode() {
                        self.vod_back_to_catalogue(cx);
                    } else {
                        self.open_films(cx);
                    }
                }
            }
            _ if here == to => {}
            Destination::Guide | Destination::Recordings | Destination::Manager => {
                self.close_settings(cx);
                if self.vod_title_mode() {
                    self.leave_for_tv(window, cx);
                }
                match to {
                    Destination::Guide => self.set_guide_visible(true, cx),
                    Destination::Recordings => self.set_recordings_page_visible(true, cx),
                    _ => self.open_manager(window, cx),
                }
            }
        }
        cx.notify();
    }

    /// Ctrl+K: the title bar's search; without a title bar, the channel list's own, with the list shown.
    pub(super) fn focus_channel_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.setup.is_some() || self.tour.is_some() || self.locked() {
            return;
        }
        if !window.is_fullscreen() && !self.shape.bare() {
            self.focus_quick_search(window, cx);
            return;
        }
        if self.destination() != Destination::Tv {
            self.leave_for_tv(window, cx);
        }
        if !self.tv.was_fullscreen && !self.shape.pip && !self.tv.sidebar_visible {
            self.toggle_sidebar(cx);
        }
        if self.tv.search_open {
            window.focus(&self.tv.search_focus);
        } else {
            self.toggle_search(window, cx);
        }
        cx.notify();
    }

    /// Repaints on each minute for the clock; started once.
    pub(super) fn start_title_clock(&mut self, cx: &mut Context<Self>) {
        if CLOCK.swap(true, Ordering::Relaxed) {
            return;
        }
        cx.spawn(async move |this, cx| loop {
            let second = chrono::Local::now().timestamp() % 60;
            cx.background_executor().timer(Duration::from_secs((60 - second).max(1) as u64)).await;
            if this.update(cx, |_, cx| cx.notify()).is_err() {
                CLOCK.store(false, Ordering::Relaxed);
                return;
            }
        })
        .detach();
    }

    pub(super) fn titlebar(&mut self, palette: &Palette, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let maximized = window.is_maximized();
        let width = f32::from(window.viewport_size().width);
        let quiet = self.setup.is_some() || self.locked();
        let guided = quiet || self.tour.is_some();

        let brand = div()
            .id("titlebar-brand")
            .h_full()
            .flex()
            .flex_none()
            .items_center()
            .gap(px(9.))
            // On macOS the system's window buttons sit at the left, before the brand.
            .pl(px(if cfg!(target_os = "macos") { MAC_BUTTONS_W } else { 14. }))
            .pr(px(10.))
            .window_control_area(WindowControlArea::Drag)
            .when(cfg!(not(windows)), drag_by_hand)
            .child(img(self.logo.clone()).size(px(24.)))
            .when(width >= 820., |s| {
                s.child(ui::spaced_caps("ALPTRA TV", 1.6).text_size(px(12.)).font_weight(FontWeight::EXTRA_BOLD).text_color(palette.text))
            });

        div()
            .h(px(TITLEBAR_H))
            .flex_none()
            .flex()
            .items_center()
            .border_b_1()
            .border_color(glass::hairline(palette))
            .child(brand)
            .when(!guided, |s| s.child(self.title_tabs(width >= 1100., palette, cx)))
            .child(
                div()
                    .id("titlebar-drag")
                    .flex_1()
                    .min_w(px(8.))
                    .h_full()
                    .window_control_area(WindowControlArea::Drag)
                    .when(cfg!(not(windows)), drag_by_hand),
            )
            .when(!guided, |s| s.child(self.title_search(width, palette, window, cx)))
            .when(!quiet, |s| s.child(self.title_status(width >= 1360., palette, cx)))
            .child(
                ui::tabular(div())
                    .flex_none()
                    .px(px(12.))
                    .text_size(px(13.))
                    .font_weight(FontWeight::EXTRA_BOLD)
                    .text_color(palette.text)
                    .child(chrono::Local::now().format("%H:%M").to_string()),
            )
            // macOS draws its own window buttons.
            .when(cfg!(target_os = "macos"), |s| s.pr(px(6.)))
            .when(!cfg!(target_os = "macos"), |s| {
                s.child(
                div()
                    .h_full()
                    .flex()
                    .flex_none()
                    .child(caption("caption-min", "win-min", WindowControlArea::Min, palette))
                    .child(caption(
                        "caption-max",
                        if maximized { "win-restore" } else { "win-max" },
                        WindowControlArea::Max,
                        palette,
                    ))
                    .child(caption("caption-close", "win-close", WindowControlArea::Close, palette)),
                )
            })
            .into_any_element()
    }

    /// The page tabs.
    fn title_tabs(&self, labelled: bool, palette: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let here = self.destination();
        let films = self.vod_title_mode() && here == Destination::Tv;
        let weak = cx.entity().downgrade();
        let tabs = [Destination::Tv, Destination::Guide, Destination::Films, Destination::Recordings];
        div()
            .h_full()
            .flex()
            .flex_none()
            .gap(px(2.))
            .children(tabs.into_iter().map(|to| {
                let weak = weak.clone();
                let active = if to == Destination::Tv { here == to && !films } else { here == to || (to == Destination::Films && films) };
                let label = if labelled { to.label() } else { "" };
                ui::nav_tab(to.id(), to.icon(), label, active, palette)
                    .when(!labelled, |s| s.px(px(10.)))
                    .tooltip(tip(to.tooltip().to_owned(), *palette))
                    .on_click(move |_, window, cx| {
                        let _ = weak.update(cx, |app, cx| app.go_to(to, window, cx));
                    })
            }))
            .into_any_element()
    }

    /// The search for channels, films and series: what it finds is listed under it; the channel list stays.
    fn title_search(&mut self, width: f32, palette: &Palette, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let input = self.quick_input(window, cx);
        let focused = self.quick_focused(window, cx);
        let text = &self.tv.quick_text;
        let box_w = if width >= 1360. { 280. } else if width >= 1100. { 210. } else { 170. };
        // Narrow and idle, the search is its icon alone.
        if width < 820. && !focused && text.is_empty() {
            return ui::bar_button("title-search", "search", 15., false, palette)
                .mr(px(4.))
                .tooltip(tip(format!("{} (Ctrl+K)", t("Search channels")), *palette))
                .on_click(cx.listener(|app, _, window, cx| app.focus_channel_search(window, cx)))
                .into_any_element();
        }
        let empty = text.is_empty();
        ui::search_frame(focused, palette)
            .id("search")
            .w(px(box_w))
            .flex_none()
            .mr(px(8.))
            .relative()
            .child(ui::spot_probe(&self.tv.quick_spot))
            .on_click(cx.listener(|app, _, window, cx| app.focus_quick_search(window, cx)))
            .on_key_down(cx.listener(Self::quick_key))
            .child(icon("search", 14.).text_color(palette.text_tertiary))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .items_center()
                    .text_size(px(12.5))
                    .text_color(palette.text)
                    .child(input),
            )
            .when(!empty, |s| {
                s.child(
                    ui::icon_button("search-toggle", "x", 11., 20., 20., Some(t("Clear").into()), palette, {
                        let weak = cx.entity().downgrade();
                        move |_, window, cx| {
                            let _ = weak.update(cx, |app, cx| {
                                app.clear_quick_search(cx);
                                app.focus_quick_search(window, cx);
                            });
                            cx.stop_propagation();
                        }
                    })
                    .text_color(palette.text_tertiary),
                )
            })
            .when(empty, |s| s.child(ui::kbd("Ctrl K", palette)))
            .into_any_element()
    }

    /// The receiver's state, what runs in the background, and the gear.
    fn title_status(&mut self, named: bool, palette: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let weak = cx.entity().downgrade();
        let internet = self.tv.current_is_iptv();
        let (signal, _) = if internet { (None, None) } else { gauges(self.signal_status().as_ref()) };
        let dot = if self.tv.receiver_busy {
            ui::caution(palette)
        } else if self.tv.daemon.is_some() {
            palette.sky
        } else {
            palette.text_tertiary
        };
        let place = if internet {
            self.tv.current_internet().and_then(|channel| {
                self.tv.lists.sources.iter().find(|s| s.id == channel.source_id).map(|s| crate::i18n::t_owned(&s.name))
            })
        } else {
            let satellite = self.tv.current.as_ref().and_then(|r| r.satellite.as_ref()).map(|c| c.satellite_id);
            satellite.map(|id| self.satellite_name(id)).filter(|name| !name.is_empty())
        };
        // The receiver's state is the ring's colour; while a satellite channel looks for its signal, it turns.
        let searching = !internet && self.tv.opening && self.tv.current.is_some() && signal.is_none();
        let mark = if internet {
            icon("globe", 15.).text_color(palette.text_secondary).into_any_element()
        } else if searching {
            ui::spinner("title-signal-search", 16., 2.5, dot, palette.track_strong).into_any_element()
        } else {
            ui::signal_ring(signal.map(|v| v / 100.), 16., 2.5, dot, palette.track_strong).into_any_element()
        };
        let receiver = div()
            .id("title-receiver")
            .h(px(30.))
            .px(px(8.))
            .flex()
            .flex_none()
            .items_center()
            .gap(px(8.))
            .rounded(px(ui::RADIUS_CONTROL))
            .cursor_pointer()
            .hover({
                let fill = palette.caption_hover;
                move |s| s.bg(fill)
            })
            .tooltip(tip(self.status_details(), *palette))
            .on_click(cx.listener(|app, _, _, cx| app.open_settings_at(Some(RECEIVER_GROUP), cx)))
            .child(
                div()
                    .relative()
                    .size(px(18.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(mark),
            )
            .when_some(place.filter(|_| named), |s, place| {
                s.child(div().max_w(px(150.)).truncate().text_size(px(12.)).font_weight(FontWeight::SEMIBOLD).text_color(palette.text_secondary).child(place))
            });

        let recording = self.recording_lamp().map(|lamp| {
            div()
                .id("title-rec")
                .flex_none()
                .tooltip(tip(lamp, *palette))
                .child(ui::live_chip("REC", palette))
                .into_any_element()
        });
        let sharing = self.sharing.then(|| {
            let weak = weak.clone();
            let share_tip = self.sharing_tip().unwrap_or_else(|| t("Receiver sharing").to_owned());
            ui::bar_button("title-sharing", "radio-tower", 15., true, palette)
                .tooltip(tip(share_tip, *palette))
                .on_click(move |_, _, cx| {
                    let _ = weak.update(cx, |app, cx| app.open_settings_at(Some(SHARING_GROUP), cx));
                })
                .into_any_element()
        });
        let syncing = self.sync_running().then(|| {
            let weak = weak.clone();
            ui::bar_button("title-sync", "cloud", 15., true, palette)
                .tooltip(tip(t("Sync").to_owned(), *palette))
                .on_click(move |_, _, cx| {
                    let _ = weak.update(cx, |app, cx| app.open_settings_at(Some(SYNC_GROUP), cx));
                })
                .into_any_element()
        });
        let here = self.destination();
        let menu_open = self.tv.menu.is_some_and(|m| m.kind == MenuKind::App);
        let spot = ui::Spot::default();
        let gear = ui::bar_button("title-gear", "gear", 16., menu_open || matches!(here, Destination::Settings | Destination::Manager), palette)
            .relative()
            .child(ui::spot_probe(&spot))
            .tooltip(tip(t("Settings and more").to_owned(), *palette))
            .on_mouse_down(gpui::MouseButton::Left, move |event: &gpui::MouseDownEvent, _, cx| {
                let at = crate::app::menus::menu_point(MenuKind::App, &spot, event.position);
                let _ = weak.update(cx, |app, cx| app.open_menu(MenuKind::App, at, cx));
                cx.stop_propagation();
            });
        div()
            .flex()
            .flex_none()
            .items_center()
            .gap(px(4.))
            .child(receiver)
            .children(recording)
            .children(sharing)
            .children(syncing)
            .child(gear)
            .into_any_element()
    }

    /// Everything known of the receiver and the picture, for the status's tool tip.
    pub(super) fn status_details(&mut self) -> String {
        let mut lines = vec![crate::i18n::t_owned(&self.tv.receiver_text)];
        let satellite_row = self.tv.current.as_ref().filter(|_| !self.tv.current_is_iptv()).and_then(|r| r.satellite.clone());
        if let Some(channel) = satellite_row {
            let name = self.satellite_name(channel.satellite_id);
            let tp = &channel.transponder;
            let mut line = format!("{} MHz {} · {} ksps", tp.frequency_mhz, tp.polarisation, tp.symbol_rate_ksps);
            if !name.is_empty() {
                line = format!("{name} · {line}");
            }
            lines.push(line);
            if let Some(status) = &self.signal_status() {
                let (signal, quality) = gauges(Some(status));
                let figure = |v: Option<f32>| v.map_or_else(String::new, |v| format!("{v:.0}%"));
                lines.push(format!(
                    "{} {} · {} {} · {}",
                    t("Signal"),
                    figure(signal),
                    t("Quality"),
                    figure(quality),
                    super::receiver::signal_line(status)
                ));
            }
        } else if let Some(channel) = self.tv.current_internet() {
            if let Some(source) = self.tv.lists.sources.iter().find(|s| s.id == channel.source_id) {
                lines.push(crate::i18n::t_owned(&source.name));
            }
        }
        lines.extend(self.media_lines());
        lines.retain(|line| !line.is_empty());
        lines.join("\n")
    }

    /// The stream's picture and sound with what each carries, and what arrives from the network:
    /// "Picture: 1920×1080 · H.264 · 50 fps · 8.4 Mb/s", "Sound: AAC · 2.0 · 48 kHz · 192 kb/s".
    pub(super) fn media_lines(&self) -> Vec<String> {
        use super::playback::{audio_layout, codec_name};
        let Some(media) = &self.tv.media else { return Vec::new() };
        let join = |label: &str, mut parts: Vec<String>| {
            parts.retain(|p| !p.is_empty());
            (!parts.is_empty()).then(|| format!("{label}: {}", parts.join(" · ")))
        };
        let mut lines = Vec::new();
        if let Some(video) = &media.video {
            let mut parts = vec![format!("{}×{}", video.width, video.height), codec_name(&video.codec)];
            if let Some(rate) = video.frame_rate.filter(|r| *r > 0.) {
                parts.push(format!("{} fps", trim_figure(rate)));
            }
            parts.push(rate_text(self.tv.video_kbps));
            lines.extend(join(t("Picture"), parts));
        }
        if let Some(audio) = media.audio.iter().find(|t| Some(t.index) == self.tv.audio_track).or(media.audio.first()) {
            let mut parts = vec![codec_name(&audio.codec)];
            if let Some(layout) = audio_layout(audio.channels) {
                parts.push(layout.to_owned());
            }
            if audio.sample_rate > 0 {
                parts.push(format!("{} kHz", trim_figure(audio.sample_rate as f64 / 1000.)));
            }
            parts.push(rate_text(self.tv.audio_kbps));
            lines.extend(join(t("Sound"), parts));
        }
        if self.tv.received_kbps > 0. {
            lines.extend(join(t("Received"), vec![rate_text(self.tv.received_kbps.round() as u32)]));
        }
        // How the player is doing: the decoder, the frames shown and dropped, and what it holds.
        if let Some(stats) = self.tv.player.as_ref().map(|p| p.player.stats()) {
            if media.video.is_some() {
                lines.push(t(if stats.hardware { "Hardware decoding" } else { "Software decoding" }).to_owned());
                let shown = shown_rate(stats.frames);
                lines.push(crate::i18n::f("{0} fps shown, {1} frames dropped", &[&format!("{shown:.1}"), &stats.dropped]));
            }
            let buffered = if media.video.is_some() { stats.video_buffered } else { stats.audio_buffered };
            lines.push(crate::i18n::f("Buffered: {0} ms", &[&((buffered * 1000.).round() as i64)]));
        }
        lines
    }
}

thread_local! {
    /// The frames shown at a moment, to tell the rate they are shown at a second or more later.
    static SHOWN: std::cell::Cell<Option<(std::time::Instant, u64, f64)>> = const { std::cell::Cell::new(None) };
}

/// The frames shown a second, from the count now and the one taken last.
fn shown_rate(frames: u64) -> f64 {
    SHOWN.with(|sample| match sample.get() {
        Some((at, before, rate)) if at.elapsed().as_secs_f64() < 1.0 && frames >= before => rate,
        Some((at, before, _)) if frames >= before => {
            let rate = (frames - before) as f64 / at.elapsed().as_secs_f64();
            sample.set(Some((std::time::Instant::now(), frames, rate)));
            rate
        }
        _ => {
            sample.set(Some((std::time::Instant::now(), frames, 0.)));
            0.
        }
    })
}

/// A rate as Mb/s from a megabit up, as kb/s under it; nothing while unknown.
fn rate_text(kbps: u32) -> String {
    match kbps {
        0 => String::new(),
        1..1000 => format!("{kbps} kb/s"),
        _ => format!("{:.1} Mb/s", kbps as f64 / 1000.),
    }
}

/// 25 as "25", 29.97 as "29.97", 44.1 as "44.1".
fn trim_figure(value: f64) -> String {
    let text = format!("{value:.2}");
    text.trim_end_matches('0').trim_end_matches('.').to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rates_and_figures_read_short() {
        assert_eq!(rate_text(0), "");
        assert_eq!(rate_text(192), "192 kb/s");
        assert_eq!(rate_text(8420), "8.4 Mb/s");
        assert_eq!(trim_figure(25.0), "25");
        assert_eq!(trim_figure(29.97), "29.97");
        assert_eq!(trim_figure(44.1), "44.1");
    }

    #[test]
    fn every_destination_has_a_label_and_an_icon() {
        use Destination::*;
        for to in [Tv, Guide, Films, Recordings, Manager, Settings] {
            assert!(!to.label().is_empty());
            assert!(crate::app::icons::NAMES.contains(&to.icon()));
        }
    }
}
