//! The now-playing dock: a glass bar under the picture, or floating over it with a separate channel card.
//! Also the full screen's corner buttons.

use std::cell::Cell;
use std::f32::consts::PI;
use std::rc::Rc;

use gpui::{
    canvas, div, point, prelude::*, px, relative, AnyElement, Bounds, Context, FontWeight, Hsla,
    MouseButton, MouseDownEvent, MouseMoveEvent, PathBuilder, Pixels, ScrollWheelEvent, Window,
};

use super::marquee::marquee;
use super::playback::{audio_layout, resolution_name};
use super::receiver::gauges;
use super::tv::{MenuKind, Severity};
use super::ui::{self, icon, icon_button, tip, IconSource};
use super::{glass, AlptraApp};
use crate::i18n::t;
use crate::theme::Palette;

/// The rate a full ring stands for, in Mb/s, and the seconds in hand a full buffer ring does.
const RATE_FULL: f32 = 15.;
const BUFFER_FULL: f32 = 10.;

/// A ring that fills clockwise from its lower left, as the signal readings are drawn.
fn arc_gauge(value: Option<f32>, colour: Option<Hsla>, track: Hsla) -> impl IntoElement {
    canvas(
        |_, _, _| {},
        move |bounds: Bounds<Pixels>, _, window, _| {
            let size = f32::from(bounds.size.width.min(bounds.size.height));
            let centre = bounds.center();
            let radius = size / 2. - 3.;
            let start = 0.75 * PI;
            let sweep = 1.5 * PI;
            let draw = |from: f32, to: f32, colour: Hsla, window: &mut Window| {
                let steps = ((to - from) / sweep * 48.).ceil().max(1.) as usize;
                let mut path = PathBuilder::stroke(px(3.));
                for step in 0..=steps {
                    let angle = from + (to - from) * step as f32 / steps as f32;
                    let at = point(centre.x + px(radius * angle.cos()), centre.y + px(radius * angle.sin()));
                    if step == 0 {
                        path.move_to(at);
                    } else {
                        path.line_to(at);
                    }
                }
                if let Ok(path) = path.build() {
                    window.paint_path(path, colour);
                }
            };
            draw(start, start + sweep, track, window);
            if let (Some(value), Some(colour)) = (value, colour) {
                let share = (value / 100.).clamp(0., 1.);
                if share > 0. {
                    draw(start, start + sweep * share, colour, window);
                }
            }
        },
    )
    .w(px(38.))
    .h(px(38.))
}

fn gauge_pair(value: Option<f32>, colour: Option<Hsla>, label: &str, figure: String, palette: &Palette) -> AnyElement {
    div()
        .flex()
        .flex_col()
        .items_center()
        .gap(px(1.))
        .child(
            div()
                .relative()
                .w(px(38.))
                .h(px(38.))
                .child(arc_gauge(value, colour, palette.track_strong))
                .child(
                    div()
                        .absolute()
                        .inset_0()
                        .flex()
                        .items_center()
                        .justify_center()
                        .text_size(px(10.))
                        .child(figure),
                ),
        )
        .child(div().text_size(px(11.)).text_color(palette.text_secondary).child(label.to_owned()))
        .into_any_element()
}

/// The banner's now line split into its start, its end and its title: "20:00-21:30  News". A line without
/// times is all title.
pub fn split_now(line: &str) -> (Option<&str>, Option<&str>, &str) {
    let parts = (line.get(0..5), line.get(5..6), line.get(6..11), line.get(11..13), line.get(13..));
    if let (Some(start), Some("-"), Some(end), Some("  "), Some(title)) = parts {
        if is_time(start) && is_time(end) {
            return (Some(start), Some(end), title.trim());
        }
    }
    (None, None, line.trim())
}

/// The banner's next line split into its start and its title: "Next  21:30  Weather".
pub fn split_next<'a>(line: &'a str, word: &str) -> (Option<&'a str>, &'a str) {
    let rest = line.strip_prefix(word).map_or(line, str::trim_start);
    if let (Some(start), Some("  "), Some(title)) = (rest.get(0..5), rest.get(5..7), rest.get(7..)) {
        if is_time(start) {
            return (Some(start), title.trim());
        }
    }
    (None, rest.trim())
}

fn is_time(text: &str) -> bool {
    text.len() == 5 && text.bytes().enumerate().all(|(i, b)| if i == 2 { b == b':' } else { b.is_ascii_digit() })
}

/// What the badges tell of the channel on screen.
#[derive(Default)]
struct Facts {
    picture: Option<&'static str>,
    sound: Option<&'static str>,
    teletext: bool,
    scrambled: bool,
    subtitles: bool,
    recording: bool,
}

/// The badges' row: the slots' widths and the gaps between them.
const DOCK_BADGES_W: f32 = 34. + 34. + 50. + 32. + 32. + 26. + 5. * 4.;

/// What the number, the logo and a readable title take beside the controls in one row, spaced out.
const DOCK_INFO_MIN: f32 = 320.;
/// The same closed up: less than this and the title and its timeline go to a row of their own.
const DOCK_INFO_TIGHT_MIN: f32 = 400.;
/// What closing up saves, until it is seen.
const DOCK_SAVING_GUESS: f32 = 60.;

/// Half the volume knob: the track is inset by it.
const KNOB_RADIUS: f32 = 6.;

impl AlptraApp {
    /// The dock. `docked` is the docked bar's width; none when it floats over the picture.
    pub(super) fn control_bar(&mut self, docked: Option<f32>, palette: &Palette, cx: &mut Context<Self>) -> AnyElement {
        if let Some(width) = docked {
            return self.docked_bar(width, palette, cx);
        }
        let palette = &palette.on_picture();
        let pip = self.shape.pip;
        ui::floating_glass()
            .id("control-bar")
            .size_full()
            .rounded(px(ui::RADIUS_PANEL))
            .pt(px(if pip { 10. } else { 12. }))
            .px(px(14.))
            .pb(px(10.))
            .flex()
            .flex_col()
            .justify_end()
            .gap(px(10.))
            .on_hover(cx.listener(|app, hovered: &bool, _, _| app.tv.pointer_on_bar = *hovered))
            // Picture in picture has room for the controls alone.
            .when(!pip, |s| {
                let line = match self.notice_line(palette, cx) {
                    Some(line) => line,
                    None => self.timeline(palette, cx),
                };
                s.child(line)
            })
            .child(self.controls(true, false, palette, cx))
            .into_any_element()
    }

    /// The dock under the picture's panel, in one row when it is wide enough.
    fn docked_bar(&mut self, width: f32, palette: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let one_row = crate::app::stage::dock_one_row(width);
        // Controls that do not fit spaced out are drawn compact, judged by their last spaced-out width.
        let parts = self.tv.dock_parts.get();
        let drawn: f32 = parts.iter().sum();
        if drawn > 0. {
            if !self.tv.dock_tight {
                // The two rules between the groups, spaced out.
                self.tv.dock_wide_need = drawn + 2. * 13.;
            } else {
                // Compact: the spaced-out width is the current width plus what compacting saved.
                let wide = self.tv.dock_wide_need;
                let saving = *self.tv.dock_saving.get_or_insert((wide - (drawn + 2. * 7.)).max(0.));
                self.tv.dock_wide_need = drawn + 2. * 7. + saving;
            }
        }
        // One row needs the controls spaced out beside the title, or closed up beside a longer one.
        if self.tv.dock_wide_need > 0. {
            let wide = self.tv.dock_wide_need;
            let narrow = wide - self.tv.dock_saving.unwrap_or(DOCK_SAVING_GUESS) - 2. * 6.;
            let need = (wide + 32. + 18. + DOCK_INFO_MIN).min(narrow + 32. + 10. + DOCK_INFO_TIGHT_MIN);
            if crate::app::stage::set_dock_row_need(need) {
                cx.notify();
            }
        }
        let room = width - 32. - if one_row { 18. + DOCK_INFO_MIN } else { 0. };
        let tight = self.tv.dock_wide_need > room;
        if tight && !self.tv.dock_tight {
            self.tv.dock_saving = None;
        }
        self.tv.dock_tight = tight;
        let tight = self.tv.dock_tight;
        self.tv.dock_two_rows = !one_row;
        let info = self.now_playing(palette, cx);
        let controls = self.controls(!one_row, width < crate::app::stage::DOCK_ONE_LINE_MIN, palette, cx);
        // With the light up, a neutral ground the light shows through, as round the picture; not the navy glass.
        let lit = self.ambient_lit();
        ui::panel(palette)
            .bg(glass::dock_fill(palette))
            .when(lit, |s| s.bg(if palette.dark { glass::stage_ground(palette).opacity(0.4) } else { gpui::white().opacity(0.5) }))
            .id("control-bar")
            .size_full()
            .px(px(16.))
            .py(px(12.))
            .flex()
            .gap(px(if tight { 10. } else if one_row { 18. } else { 8. }))
            .when(one_row, |s| s.items_center())
            .when(!one_row, |s| s.flex_col().justify_center())
            .relative()
            .on_hover(cx.listener(|app, hovered: &bool, _, _| app.tv.pointer_on_bar = *hovered))
            .child(info)
            .child(controls)
            // In one row, the room over the controls on the right; in two, the end of the title's row.
            .child(div().absolute().top(px(if one_row { 6. } else { 14. })).right(px(16.)).child(self.dock_badges(palette)))
            .into_any_element()
    }

    /// What plays: the big number, the logo, the title, the channel and times, and the timeline under them.
    fn now_playing(&mut self, palette: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let timeline = match self.notice_line(palette, cx) {
            Some(line) => line,
            None => self.timeline(palette, cx),
        };
        if let Some(banner) = self.vod_banner(palette, cx) {
            return div()
                .flex_1()
                .min_w_0()
                .flex()
                .items_center()
                .gap(px(16.))
                .child(div().w(relative(0.42)).flex_none().child(banner))
                .child(div().flex_1().min_w_0().child(timeline))
                .into_any_element();
        }
        let row = self.multiview.banner_row().cloned().or_else(|| self.tv.current.clone());
        let logo = row.as_ref().and_then(|r| {
            let url = r.iptv.as_ref().or(r.backup.as_ref()).map(|c| c.logo_url.clone()).filter(|u| !u.is_empty());
            self.tv.logos.get(&r.key, &r.name, url.as_deref())
        });
        let tight = self.tv.dock_tight;
        let (logo_w, logo_h) = if tight { (48., 38.) } else { (60., 46.) };
        let logo_box = match &row {
            Some(row) => ui::logo_plate(logo, row.initials(), logo_w, logo_h, palette).into_any_element(),
            None => div()
                .w(px(60.))
                .h(px(46.))
                .flex_none()
                .rounded(px(ui::RADIUS_CARD))
                .bg(ui::alt_fill(palette))
                .flex()
                .items_center()
                .justify_center()
                .child(gpui::img(self.logo.clone()).size(px(28.)))
                .into_any_element(),
        };
        let number = row.as_ref().map(|r| format!("{:03}", r.number.max(0)));
        let (title, meta) = match &row {
            // The programme as the title with the channel under it; without a programme, the channel's name.
            Some(row) => match split_now(&self.tv.banner.now) {
                (_, _, "") => (row.name.clone(), String::new()),
                (Some(start), Some(end), programme) => (programme.to_owned(), format!("{} · {start} – {end}", row.name)),
                (_, _, programme) => (programme.to_owned(), row.name.clone()),
            },
            None => (t("No channel").to_owned(), t("Choose a channel from the list").to_owned()),
        };
        // Two rows: the badges stand at the end of this one, over the title's room.
        let badges_room = if self.tv.dock_two_rows { DOCK_BADGES_W + 12. } else { 0. };
        let texts = div()
            .flex_1()
            .min_w_0()
            .pr(px(badges_room))
            .flex()
            .flex_col()
            .gap(px(1.))
            .child(marquee("dock-title", title, cx).text_size(px(16.)).font_weight(FontWeight::EXTRA_BOLD))
            .child(marquee("dock-meta", meta, cx).min_h(px(17.)).text_size(px(12.)).text_color(palette.text_secondary))
            .child(div().mt(px(5.)).child(timeline));
        div()
            .flex_1()
            .min_w_0()
            .flex()
            .items_center()
            .gap(px(if tight { 10. } else { 14. }))
            .when(tight, |s| s.min_w(px(220.)))
            .children(number.map(|number| ui::big_number(number, if tight { 22. } else { 30. }, palette)))
            .child(logo_box)
            .child(texts)
            .into_any_element()
    }

    /// Under what plays: the film's or the held broadcast's timeline, the opening state, or the programme's
    /// progress with its times and what is next.
    fn timeline(&mut self, palette: &Palette, cx: &mut Context<Self>) -> AnyElement {
        if let Some(line) = self.seek_timeline(palette, cx).or_else(|| self.timeshift_timeline(palette, cx)) {
            return line;
        }
        let stating = (self.tv.hold_panel || self.tv.opening) && self.tv.current.is_some();
        if stating {
            return self.opening_state(palette);
        }
        self.programme_progress(palette)
    }

    /// A note in the timeline's place while it lasts: its mark and words in its colour, its button, and a close.
    fn notice_line(&self, palette: &Palette, cx: &mut Context<Self>) -> Option<AnyElement> {
        let notice = self.tv.notice.as_ref()?;
        let (name, colour) = match notice.severity {
            Severity::Informational => ("info-circle", palette.focus),
            Severity::Warning => ("warning", ui::caution(palette)),
            Severity::Error => ("circle-alert", ui::critical(palette)),
        };
        let text = notice.text.clone();
        Some(
            div()
                .id("notice-line")
                .h(px(18.))
                .flex()
                .items_center()
                .gap(px(8.))
                .text_size(px(12.))
                .child(icon(name, 14.).text_color(colour))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(colour)
                        .child(text.clone()),
                )
                .tooltip(tip(text, *palette))
                .children(notice.action.clone().map(|(label, action)| {
                    div()
                        .id("notice-action")
                        .flex_none()
                        .px(px(8.))
                        .h(px(20.))
                        .flex()
                        .items_center()
                        .rounded(px(ui::RADIUS_CHIP))
                        .bg(palette.accent)
                        .text_color(palette.on_accent)
                        .font_weight(FontWeight::SEMIBOLD)
                        .cursor_pointer()
                        .child(label)
                        .on_click(cx.listener(move |app, _, _, cx| {
                            app.tv.notice = None;
                            app.notice_action(action, cx);
                            cx.notify();
                        }))
                }))
                .child(
                    ui::round_button("notice-close", "x", false, 20., 10., palette).flex_none().on_click(cx.listener(|app, _, _, cx| {
                        app.tv.notice = None;
                        cx.notify();
                    })),
                )
                .into_any_element(),
        )
    }

    /// While a channel opens or when it failed: a mark and what is happening.
    fn opening_state(&self, palette: &Palette) -> AnyElement {
        let failed = !self.tv.opening;
        let mark = if failed {
            icon("info-circle", 14.).text_color(palette.text_secondary).into_any_element()
        } else {
            ui::spinner("stage-ring", 14., 2., palette.sky, palette.track_strong).into_any_element()
        };
        let (stage_text, status_text) = (self.tv.stage_text.clone(), self.tv.status_text.clone());
        let line = if status_text.is_empty() { stage_text.clone() } else { format!("{stage_text} · {status_text}") };
        div()
            .id("state-row")
            .h(px(18.))
            .flex()
            .items_center()
            .gap(px(8.))
            .text_size(px(12.))
            .text_color(palette.text_secondary)
            .child(mark)
            .child(div().flex_1().min_w_0().truncate().child(line))
            .tooltip(tip(if status_text.is_empty() { stage_text } else { format!("{stage_text}\n{status_text}") }, *palette))
            .into_any_element()
    }

    /// The channel's card floating over the picture while the dock floats.
    pub(super) fn info_card(&mut self, palette: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let palette = &palette.on_picture();
        ui::floating_glass()
            .id("info-card")
            .rounded(px(ui::RADIUS_PANEL))
            .p(px(12.))
            .occlude()
            .on_hover(cx.listener(|app, hovered: &bool, _, _| app.tv.pointer_on_bar = *hovered))
            .child(self.banner(palette, cx))
            .into_any_element()
    }

    fn banner(&mut self, palette: &Palette, cx: &mut Context<Self>) -> AnyElement {
        if let Some(banner) = self.vod_banner(palette, cx) {
            return banner;
        }
        let row = self.multiview.banner_row().cloned().or_else(|| self.tv.current.clone());
        let (number, name) = match &row {
            Some(row) => (format!("{:03}", row.number.max(0)), row.name.clone()),
            None => (String::new(), t("No channel").to_owned()),
        };
        let logo = row.as_ref().and_then(|r| {
            let url = r.iptv.as_ref().or(r.backup.as_ref()).map(|c| c.logo_url.clone()).filter(|u| !u.is_empty());
            self.tv.logos.get(&r.key, &r.name, url.as_deref())
        });
        let initials = row.as_ref().map(|r| r.initials()).unwrap_or_default();
        let logo_box = if row.is_none() && logo.is_none() {
            div()
                .w(px(60.))
                .h(px(46.))
                .flex_none()
                .rounded(px(ui::RADIUS_CARD))
                .bg(ui::alt_fill(palette))
                .flex()
                .items_center()
                .justify_center()
                .child(gpui::img(self.logo.clone()).w(px(28.)).h(px(28.)))
        } else {
            ui::logo_plate(logo, initials, 60., 46., palette)
        };

        let (now, next) = if row.is_some() {
            (self.tv.banner.now.clone(), self.tv.banner.next.clone())
        } else {
            (t("Choose a channel from the list").to_owned(), String::new())
        };
        let name_line = marquee("banner-name", name, cx).text_size(px(17.)).font_weight(FontWeight::EXTRA_BOLD);
        let texts = div()
            .flex_1()
            .min_w_0()
            .flex()
            .flex_col()
            .gap(px(2.))
            .child(name_line)
            .child(marquee("banner-now", now, cx).min_h(px(18.)).text_size(px(13.)))
            .child(marquee("banner-next", next, cx).min_h(px(16.)).text_size(px(12.)).text_color(palette.text_secondary))
            // A line of their own: beside the name they were cut off.
            .child(div().mt(px(4.)).child(self.dock_badges(palette)));
        div()
            .flex()
            .items_center()
            .gap(px(14.))
            .when(!number.is_empty(), |s| s.child(ui::big_number(number, 28., palette)))
            .child(logo_box)
            .child(texts)
            .child(self.signal_corner(palette, cx))
            .into_any_element()
    }

    /// What the badges say of the window's own channel.
    fn facts(&self) -> Facts {
        let video = self.tv.media.as_ref().and_then(|m| m.video.as_ref());
        let audio = self.tv.media.as_ref().and_then(|m| {
            m.audio.iter().find(|t| Some(t.index) == self.tv.audio_track).or(m.audio.first())
        });
        Facts {
            // A live platform stream moves to a better picture after opening; the player told its first.
            picture: if self.platform_quality_on_screen() && self.platform_quality.current > 0 {
                resolution_name(1, self.platform_quality.current as u32)
            } else {
                video.and_then(|v| resolution_name(v.width, v.height))
            },
            sound: audio.and_then(|a| audio_layout(a.channels)),
            teletext: self.tv.live_teletext
                || self.tv.current.as_ref().and_then(|r| r.satellite.as_ref()).is_some_and(|c| c.teletext_pid != 0)
                    && !self.tv.current_is_iptv(),
            scrambled: self.tv.current.as_ref().is_some_and(|r| r.scrambled()) && !self.tv.current_is_iptv(),
            subtitles: self.has_subtitles(),
            recording: self.record_button_state().2,
        }
    }

    /// The dock's badges: every one always in its place, faint until it applies, then lit.
    fn dock_badges(&self, palette: &Palette) -> AnyElement {
        // A chosen tile's channel is not what the window's player says.
        let facts = if self.multiview.banner_row().is_some() { Facts::default() } else { self.facts() };
        let slot = |text: &str, width: f32, on: bool, alarm: bool| {
            let mut slot = div()
                .flex_none()
                .w(px(width))
                .h(px(16.))
                .flex()
                .items_center()
                .justify_center()
                .rounded(px(4.))
                .border_1()
                .text_size(px(9.5))
                .font_weight(FontWeight::EXTRA_BOLD)
                .child(text.to_uppercase());
            slot = match (on, alarm) {
                (true, true) => slot.bg(palette.live).border_color(palette.live).text_color(gpui::white()),
                // Lit: the sky, filled; off: only a faint outline and faint letters.
                (true, false) => slot.bg(palette.sky.opacity(0.2)).border_color(palette.sky.opacity(0.75)).text_color(palette.sky),
                (false, _) => slot.border_color(glass::hairline(palette)).text_color(palette.text_tertiary).opacity(0.3),
            };
            slot
        };
        div()
            .flex()
            .flex_none()
            .items_center()
            .gap(px(4.))
            .child(slot("REC", 34., facts.recording, true))
            .child(slot(facts.picture.unwrap_or("HD"), 34., facts.picture.is_some(), false))
            .child(slot(facts.sound.unwrap_or("Stereo"), 50., facts.sound.is_some(), false))
            .child(slot("TTX", 32., facts.teletext, false))
            .child(slot("SUB", 32., facts.subtitles, false))
            .child(slot("CA", 26., facts.scrambled, false))
            .into_any_element()
    }

    /// The readings once the channel is on; while it opens, or when something is wrong, its state.
    fn signal_corner(&self, palette: &Palette, _: &mut Context<Self>) -> AnyElement {
        let corner = div().flex_none().w(px(150.)).h(px(58.)).flex().items_center().justify_center();
        let stating = self.tv.hold_panel || self.tv.opening;
        if stating && self.tv.current.is_some() {
            return corner.child(self.opening_state(palette)).into_any_element();
        }
        // The gauges are the window's own channel's, not a chosen tile's.
        if self.tv.current.is_none() || self.multiview.banner_row().is_some() {
            return corner.into_any_element();
        }
        let pairs = if self.tv.current_is_iptv() {
            let rate = self.tv.received_kbps as f32 / 1000.;
            let held = self.tv.buffered_ms as f32 / 1000.;
            let rate_value = (rate > 0.).then(|| (rate / RATE_FULL * 100.).min(100.));
            let buffer_colour = if held >= 2. {
                ui::success(palette)
            } else if held >= 0.8 {
                ui::caution(palette)
            } else {
                ui::critical(palette)
            };
            vec![
                gauge_pair(rate_value, Some(palette.sky), "Mb/s", if rate > 0. { format!("{rate:.1}") } else { String::new() }, palette),
                gauge_pair(
                    Some((held / BUFFER_FULL * 100.).min(100.)),
                    Some(buffer_colour),
                    t("Buffer"),
                    format!("{held:.1}"),
                    palette,
                ),
            ]
        } else {
            let (signal, quality) = gauges(self.signal_status().as_ref());
            vec![
                gauge_pair(signal, ui::level(palette, signal), t("Signal"), signal.map_or(String::new(), |v| format!("{v:.0}")), palette),
                gauge_pair(quality, ui::level(palette, quality), t("Quality"), quality.map_or(String::new(), |v| format!("{v:.0}")), palette),
            ]
        };
        corner.child(div().flex().gap(px(10.)).children(pairs)).into_any_element()
    }

    /// The programme's progress: its start, the line, its end, and what comes next.
    fn programme_progress(&self, palette: &Palette) -> AnyElement {
        let on = self.tv.current.is_some() || self.multiview.banner_row().is_some();
        let share = self.tv.banner.progress.filter(|_| on);
        let (start, end, _) = split_now(&self.tv.banner.now);
        let (next_at, next) = split_next(&self.tv.banner.next, t("Next"));
        let (start, end) = if share.is_some() { (start, end) } else { (None, None) };
        // Always hh:mm: a fixed-width face is all they need to keep still.
        let time = |text: &str| div().flex_none().font_family("Cascadia Mono").child(text.to_owned());
        ui::tabular(div())
            .h(px(18.))
            .flex()
            .items_center()
            .gap(px(10.))
            .text_size(px(11.5))
            .text_color(palette.text_secondary)
            .children(start.map(time))
            .child(ui::progress_bar(share, 4., palette).flex_1().min_w(px(40.)))
            .children(end.map(time))
            .when(on && !next.is_empty(), |s| {
                s.child(
                    div()
                        .flex_none()
                        .max_w(relative(0.45))
                        .flex()
                        .gap(px(5.))
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .child(div().flex_none().text_color(palette.text_tertiary).child(match next_at {
                            Some(at) => format!("{} {at}", t("Next")),
                            None => t("Next").to_owned(),
                        }))
                        .child(div().truncate().font_weight(FontWeight::SEMIBOLD).child(next.to_owned())),
                )
            })
            .into_any_element()
    }

    /// The controls in three groups (transport, features, sound and full screen). `spread` spaces the groups
    /// across the width, `wrap` lets them wrap.
    fn controls(&mut self, spread: bool, wrap: bool, palette: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let paused = self.tv.paused;
        let pip = self.shape.pip;
        let vod = self.vod_on_screen();
        let muted = self.tv.settings.muted || self.tv.settings.volume == 0;
        let volume_icon = if muted {
            "volume-off"
        } else if self.tv.settings.volume < 50 {
            "volume-down"
        } else {
            "volume-up"
        };
        let weak = cx.entity().downgrade();
        super::dock_focus::begin_dock_frame();
        let cursor = self.tv.dock_cursor.clone();
        let button = |id: &'static str, name: &'static str, size: f32, tooltip: &str, on: bool, act: fn(&mut AlptraApp, &mut Window, &mut Context<AlptraApp>)| {
            let weak = weak.clone();
            let button = ui::bar_button(id, name, size, on, palette).tooltip(tip(tooltip.to_owned(), *palette)).on_click(move |_, window, cx| {
                let _ = weak.update(cx, |app, cx| act(app, window, cx));
            });
            super::dock_focus::walkable(&cursor, id, button, palette)
        };
        let play = {
            let weak = weak.clone();
            let round = ui::accent_round_button("play-pause", if paused { "play" } else { "pause" }, 40., 17., palette);
            super::dock_focus::walkable(&cursor, "play-pause", round, palette)
                .mx(px(4.))
                .tooltip(tip(
                    match (paused, vod) {
                        (true, true) => t("Resume (K)"),
                        (true, false) => t("Back to the live broadcast"),
                        _ => t("Pause (K)"),
                    },
                    *palette,
                ))
                .on_click(move |_, _, cx| {
                    let _ = weak.update(cx, |app, cx| app.toggle_pause(cx));
                })
        };
        let tight = self.tv.dock_tight;
        let gap = if tight { 0. } else { 2. };
        // Each group's width as drawn, for the dock to judge whether they fit spaced out.
        let dock_parts = self.tv.dock_parts.clone();
        let measure = |part: usize| {
            let parts = dock_parts.clone();
            canvas(
                move |b, _, _| {
                    let mut all = parts.get();
                    all[part] = f32::from(b.size.width);
                    parts.set(all);
                },
                |_, _, _, _| {},
            )
            .absolute()
            .size_full()
        };
        let transport = div()
            .relative()
            .child(measure(0))
            .flex()
            .flex_none()
            .items_center()
            .gap(px(gap))
            .when(!vod, |s| {
                s.child(button("previous-channel", "chevron-left", 17., t("Previous channel (PgDn)"), false, |app, _, cx| app.step_channel(-1, cx)))
            })
            .child(play)
            .when(!vod, |s| {
                s.child(button("next-channel", "chevron-right", 17., t("Next channel (PgUp)"), false, |app, _, cx| app.step_channel(1, cx)))
            })
            // Always there, so nothing beside them moves; faint when there is nothing to step through.
            .children(self.ten_seconds(palette, cx))
            .children(if vod { Vec::new() } else { self.timeshift_buttons(palette, cx) })
            .children(self.youtube_transport_buttons(palette, cx));

        let teletext = !vod && !pip && self.tv.current.is_some() && !self.tv.current_is_iptv();
        let tools = div()
            .relative()
            .child(measure(1))
            .flex()
            .flex_none()
            .items_center()
            .gap(px(gap))
            .when(!vod && !pip, |s| {
                let (glyph, tooltip, on) = self.record_button_state();
                let live = palette.live;
                s.child(
                    button("record", glyph, 15., tooltip, false, |app, _, cx| app.toggle_recording(cx))
                        .text_color(live)
                        .when(on, |b| b.bg(live.opacity(0.18))),
                )
            })
            .when(teletext, |s| {
                s.child(button("teletext", "teletext", 16., t("Teletext (T)"), self.teletext.open, |app, _, cx| app.toggle_teletext(cx)))
            })
            .when(!vod, |s| s.child(self.multiview_button(palette, cx)))
            .child(button(
                "pip",
                if pip { "app-window" } else { "pip" },
                16.,
                if pip { t("Back to window (P)") } else { t("Picture in picture (P)") },
                false,
                |app, window, cx| app.toggle_pip(window, cx),
            ))
            .when(!vod, |s| {
                s.child(self.menu_button("number-pad", "hash", 15., t("Channel number (N)"), MenuKind::NumberPad, palette, cx))
            })
            .when(!pip, |s| {
                s.child(self.menu_button("tracks", "captions", 16., t("Audio and subtitles (A)"), MenuKind::Tracks, palette, cx))
            })
            .children(self.youtube_bar_buttons(palette, cx))
            .children(self.platform_bar_buttons(palette, cx))
            .child(self.menu_button("more", "more-horizontal", 16., t("More options"), MenuKind::More, palette, cx));

        let sound = div()
            .relative()
            .child(measure(2))
            .flex()
            .flex_none()
            .items_center()
            .gap(px(gap))
            .child(button("mute", volume_icon, 16., t("Mute (M)"), false, |app, _, cx| app.toggle_mute(cx)))
            // Nothing but the picture and its transport fits in picture in picture.
            .when(!pip, |s| {
                s.child(self.volume_slider(palette, cx)).child(
                    ui::tabular(div())
                        .min_w(px(34.))
                        .ml(px(6.))
                        .text_size(px(11.))
                        .text_color(palette.text_tertiary)
                        .child(if muted { t("Muted").to_owned() } else { format!("{}%", self.tv.settings.volume) }),
                )
            })
            .child(button(
                "fullscreen",
                if self.tv.was_fullscreen { "minimize" } else { "maximize" },
                15.,
                t("Full screen (F11)"),
                false,
                |app, window, cx| app.toggle_fullscreen(window, cx),
            ));
        // Too narrow for one line, the groups wrap and lose their rules.
        let rule = || ui::vertical_rule(22., palette).mx(px(if tight { 3. } else { 6. }));
        div()
            .flex()
            .items_center()
            .when(spread, |s| s.w_full().justify_between())
            .when(!spread, |s| s.flex_none())
            .when(wrap, |s| s.flex_wrap().gap_y(px(4.)))
            .child(transport)
            .when(!wrap, |s| s.child(rule()))
            .child(tools)
            .when(!wrap, |s| s.child(rule()))
            .child(sound)
            .into_any_element()
    }

    /// Ten seconds back and forward: in a film or a video, or in the held broadcast.
    fn ten_seconds(&self, palette: &Palette, cx: &mut Context<Self>) -> [AnyElement; 2] {
        #[derive(Clone, Copy)]
        enum Step {
            Seek,
            Held,
            None,
        }
        let (kind, back_on, forward_on) = if self.seek_span().is_some() {
            (Step::Seek, true, true)
        } else if let Some((back, forward)) = self.timeshift_steps() {
            (Step::Held, back, forward)
        } else {
            (Step::None, false, false)
        };
        let weak = cx.entity().downgrade();
        let ten = |id: &'static str, name: &'static str, tooltip: &str, on: bool, back: bool| {
            let weak = weak.clone();
            super::dock_focus::walkable(&self.tv.dock_cursor, id, ui::bar_button(id, name, 18., false, palette), palette)
                .tooltip(tip(tooltip.to_owned(), *palette))
                .when(!on, |s| s.opacity(ui::DISABLED).cursor_default())
                .when(on, |s| {
                    s.on_click(move |_, _, cx| {
                        let _ = weak.update(cx, |app, cx| match kind {
                            Step::Seek => app.seek_step(if back { -crate::app::seek::SEEK_STEP } else { crate::app::seek::SEEK_STEP }, cx),
                            Step::Held => app.step_timeshift_ten(back, cx),
                            Step::None => {}
                        });
                    })
                })
                .into_any_element()
        };
        [
            ten("ten-back", "replay-10", t("Back ten seconds"), back_on, true),
            ten("ten-forward", "forward-10", t("Forward ten seconds"), forward_on, false),
        ]
    }

    /// A dock button that opens one of the window's menus above itself.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn menu_button(
        &self,
        id: &'static str,
        name: impl IconSource,
        size: f32,
        tooltip: &str,
        kind: MenuKind,
        palette: &Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let weak = cx.entity().downgrade();
        let open = self.tv.menu.is_some_and(|m| m.kind == kind);
        let spot = ui::Spot::default();
        super::dock_focus::walkable(&self.tv.dock_cursor, id, ui::bar_button(id, name, size, open, palette), palette)
            .relative()
            .child(ui::spot_probe(&spot))
            .tooltip(tip(tooltip.to_owned(), *palette))
            .on_mouse_down(MouseButton::Left, move |event: &MouseDownEvent, _, cx| {
                let at = crate::app::menus::menu_point(kind, &spot, event.position);
                let _ = weak.update(cx, |app, cx| app.open_menu(kind, at, cx));
                cx.stop_propagation();
            })
            .into_any_element()
    }

    /// The tiles' button: how many channels are up while they are, the icon otherwise; its menu on a click.
    fn multiview_button(&self, palette: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let showing = self.multiview.showing();
        let on = self.multiview.on && showing > 0;
        let weak = cx.entity().downgrade();
        let (hover, pressed) = (glass::pane_hover(palette), palette.caption_pressed);
        let spot = ui::Spot::default();
        let tile = div().id("multiview");
        super::dock_focus::walkable(&self.tv.dock_cursor, "multiview", tile, palette)
            .relative()
            .child(ui::spot_probe(&spot))
            .flex_none()
            .size(px(34.))
            .flex()
            .items_center()
            .justify_center()
            .rounded(px(ui::RADIUS_CONTROL))
            .cursor_pointer()
            .text_color(palette.text_secondary)
            .when(on, |s| s.bg(glass::tint(palette)).text_color(palette.focus))
            .hover(move |s| s.bg(hover))
            .active(move |s| s.bg(pressed))
            .tooltip(tip(t("Several channels at once"), *palette))
            .on_mouse_down(MouseButton::Left, move |event: &MouseDownEvent, _, cx| {
                let at = crate::app::menus::menu_point(MenuKind::MultiView, &spot, event.position);
                let _ = weak.update(cx, |app, cx| app.open_menu(MenuKind::MultiView, at, cx));
                cx.stop_propagation();
            })
            .child(if on {
                div().text_size(px(14.)).font_weight(FontWeight::BOLD).child(showing.to_string()).into_any_element()
            } else {
                icon("layout-grid", 16.).into_any_element()
            })
            .into_any_element()
    }

    /// The volume as a slider: a click or a drag sets it, the wheel steps it.
    fn volume_slider(&self, palette: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let bounds: Rc<Cell<Option<Bounds<Pixels>>>> = Rc::new(Cell::new(None));
        let share = self.tv.settings.volume as f32 / 100.;
        // The track is inset by the knob's radius, so the knob stays inside and either end is easy to reach.
        let level = |bounds: &Rc<Cell<Option<Bounds<Pixels>>>>, x: Pixels| -> Option<i32> {
            let b = bounds.get()?;
            let width = (f32::from(b.size.width) - 2. * KNOB_RADIUS).max(1.);
            Some(((f32::from(x - b.origin.x) - KNOB_RADIUS) / width * 100.).round().clamp(0., 100.) as i32)
        };
        let (down_bounds, move_bounds, paint_bounds) = (bounds.clone(), bounds.clone(), bounds);
        div()
            .id("volume")
            .relative()
            .w(px(if self.tv.dock_tight { 64. } else { 84. }) + px(2. * KNOB_RADIUS))
            .h(px(36.))
            .px(px(KNOB_RADIUS))
            .flex()
            .items_center()
            .cursor_pointer()
            .child(
                canvas(move |b, _, _| paint_bounds.set(Some(b)), |_, _, _, _| {})
                    .absolute()
                    .inset_0(),
            )
            .child(ui::slider(share, palette))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |app, event: &MouseDownEvent, _, cx| {
                    if let Some(value) = level(&down_bounds, event.position.x) {
                        app.set_volume(value, cx);
                    }
                    cx.stop_propagation();
                }),
            )
            .on_mouse_move(cx.listener(move |app, event: &MouseMoveEvent, _, cx| {
                if event.pressed_button == Some(MouseButton::Left) {
                    if let Some(value) = level(&move_bounds, event.position.x) {
                        if value != app.tv.settings.volume {
                            app.set_volume(value, cx);
                        }
                    }
                }
            }))
            .on_scroll_wheel(cx.listener(|app, event: &ScrollWheelEvent, _, cx| {
                let dy = f32::from(event.delta.pixel_delta(px(20.)).y);
                if dy != 0. {
                    let step = if dy > 0. { 2 } else { -2 };
                    app.set_volume(app.tv.settings.volume + step, cx);
                }
            }))
            .into_any_element()
    }

    /// On a full screen, the window's own buttons in a corner while the dock is up.
    pub(super) fn fullscreen_bar(&self, on_left: bool, palette: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let palette = &palette.on_picture();
        let weak = cx.entity().downgrade();
        let (w1, w2, w3) = (weak.clone(), weak.clone(), weak);
        ui::floating_glass()
            .absolute()
            .top(px(16.))
            // Without a frame the window's own buttons take the right corner.
            .when(on_left, |s| s.left(px(16.)))
            .when(!on_left, |s| s.right(px(16.)))
            .p(px(3.))
            .rounded_full()
            .flex()
            .gap(px(2.))
            .child(icon_button("fs-list", "list", 16., 36., 36., Some(t("Channel list (Ctrl+B)").into()), palette, move |_, _, cx| {
                let _ = w1.update(cx, |app, cx| app.toggle_sidebar(cx));
            }))
            .child(icon_button("fs-guide", "calendar", 16., 36., 36., Some(t("Guide (G)").into()), palette, move |_, _, cx| {
                let _ = w2.update(cx, |app, cx| app.toggle_guide(cx));
            }))
            .child(icon_button("fs-settings", "gear", 16., 36., 36., Some(t("Settings (S)").into()), palette, move |_, _, cx| {
                let _ = w3.update(cx, |app, cx| app.open_settings(cx));
            }))
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn now_lines_split_into_times_and_title() {
        assert_eq!(split_now("20:00-21:30  Evening news"), (Some("20:00"), Some("21:30"), "Evening news"));
        assert_eq!(split_now("Show Ana Haber"), (None, None, "Show Ana Haber"));
        assert_eq!(split_now(""), (None, None, ""));
        // Not a time: kept whole, and never cut inside a character.
        assert_eq!(split_now("Çağrı-Gürüş  Ü"), (None, None, "Çağrı-Gürüş  Ü"));
    }

    #[test]
    fn next_lines_split_into_time_and_title() {
        assert_eq!(split_next("Next  21:30  Weather", "Next"), (Some("21:30"), "Weather"));
        assert_eq!(split_next("Sonra  06:05  Kızılcık Şerbeti", "Sonra"), (Some("06:05"), "Kızılcık Şerbeti"));
        assert_eq!(split_next("", "Next"), (None, ""));
        assert_eq!(split_next("Weather", "Next"), (None, "Weather"));
    }
}
