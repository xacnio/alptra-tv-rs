//! The timeline of an on-demand picture (film, episode, YouTube video) on the control bar: time and length
//! beside it, click or drag to seek, the time under the pointer shown, marked stretches drawn in colour.

use std::cell::Cell;
use std::rc::Rc;

use alptra_player::{Event, State};
use gpui::{
    canvas, div, prelude::*, px, relative, AnyElement, Bounds, Context, FontWeight, MouseButton, MouseDownEvent,
    MouseMoveEvent, MouseUpEvent, Pixels,
};

use super::{glass, ui, AlptraApp};
use crate::theme::{c, Palette};

/// How far the seek keys go when the owner has no step of its own.
pub const SEEK_STEP: f64 = 10.0;

/// Which part of the window plays the seekable picture.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SeekOwner {
    Vod,
    Youtube,
    MovieChannel,
}

/// A stretch of the timeline drawn in its own colour, such as a sponsor segment.
#[derive(Clone, Debug, PartialEq)]
pub struct SeekMark {
    pub start: f64,
    pub end: f64,
    pub colour: u32,
    pub label: String,
}

#[derive(Default)]
pub struct SeekState {
    pub owner: Option<SeekOwner>,
    /// The length when the player does not know it.
    pub length: Option<f64>,
    pub marks: Vec<SeekMark>,
    /// The time the pointer holds the timeline at while dragging.
    pub dragging: Option<f64>,
    /// The time under the pointer.
    pub hover: Option<f64>,
}

/// "1:02:03" or "2:03".
pub fn clock_text(seconds: f64) -> String {
    let total = seconds.max(0.0) as u64;
    let (h, m, s) = (total / 3600, total / 60 % 60, total % 60);
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m}:{s:02}")
    }
}

/// The time at `x` on a timeline within `bounds`.
fn time_at(bounds: Option<Bounds<Pixels>>, x: Pixels, length: f64) -> Option<f64> {
    let b = bounds?;
    let width = f32::from(b.size.width).max(1.);
    let share = (f32::from(x - b.origin.x) / width).clamp(0., 1.) as f64;
    Some(share * length)
}

/// The width of "00:00:00" in the timeline's figures.
pub(super) const TIME_W: f32 = 58.;

/// A time beside a timeline: in a fixed-width face and as wide as 00:00:00, so nothing moves as it counts.
/// Left of the bar it is set right, against it.
pub(super) fn clock_label(text: impl Into<gpui::SharedString>) -> gpui::Div {
    div().flex_none().min_w(px(TIME_W)).flex().font_family("Cascadia Mono").child(text.into())
}

impl AlptraApp {
    /// The picture's place and length, when an on-demand picture plays.
    pub(super) fn seek_span(&self) -> Option<(f64, f64)> {
        self.seek.owner?;
        let playing = self.tv.player.as_ref()?;
        if !matches!(playing.player.state(), State::Playing | State::Paused | State::Buffering) {
            return None;
        }
        let length = playing.player.duration().or(self.seek.length).filter(|l| *l > 1.0)?;
        let position = self.seek.dragging.or(playing.player.position()).unwrap_or(0.0).clamp(0.0, length);
        Some((position, length))
    }

    /// The owner takes the timeline; `length` stands in while the player does not know it.
    pub(super) fn take_timeline(&mut self, owner: SeekOwner, length: Option<f64>) {
        self.seek = SeekState { owner: Some(owner), length, ..Default::default() };
    }

    /// The owner lets the timeline go.
    pub(super) fn release_timeline(&mut self, owner: SeekOwner) {
        if self.seek.owner == Some(owner) {
            self.seek = SeekState::default();
        }
    }

    /// Goes to `seconds` through the owner, which may need more than a seek of the player.
    pub(super) fn seek_media_to(&mut self, seconds: f64, cx: &mut Context<Self>) {
        match self.seek.owner {
            Some(SeekOwner::Vod) => self.vod_seek(seconds, cx),
            Some(SeekOwner::Youtube | SeekOwner::MovieChannel) => self.youtube_seek(seconds, cx),
            None => {}
        }
        cx.notify();
    }

    /// The seek keys: back (-1) or forward (1), `held` while the key repeats.
    pub(super) fn seek_key(&mut self, direction: i32, held: bool, cx: &mut Context<Self>) {
        match self.seek.owner {
            Some(SeekOwner::Vod) => self.vod_seek_key(direction, held, cx),
            Some(SeekOwner::Youtube | SeekOwner::MovieChannel) => self.youtube_seek_key(direction, held, cx),
            None if !held => self.timeshift_seek_key(direction, cx),
            None => {}
        }
    }

    /// Moves by `seconds` from where the picture is.
    pub(super) fn seek_step(&mut self, seconds: f64, cx: &mut Context<Self>) {
        let Some((position, length)) = self.seek_span() else { return };
        self.seek_media_to((position + seconds).clamp(0.0, (length - 1.0).max(0.0)), cx);
        self.show_controls(None, cx);
    }

    /// The player's news for the part that plays an on-demand picture; true when it was dealt with there.
    pub(super) fn owned_player_event(&mut self, event: &Event, cx: &mut Context<Self>) -> bool {
        self.vod_player_event(event, cx) || self.youtube_player_event(event, cx)
    }

    /// Another channel opens: what played on demand is left, its place kept.
    pub(super) fn leave_owned_media(&mut self, cx: &mut Context<Self>) {
        self.vod_leave(cx);
        self.youtube_leave(cx);
    }

    /// The timeline in place of the programme bar, when an on-demand picture plays.
    pub(super) fn seek_timeline(&mut self, palette: &Palette, cx: &mut Context<Self>) -> Option<AnyElement> {
        let (position, length) = self.seek_span()?;
        let share = (position / length) as f32;
        let bounds: Rc<Cell<Option<Bounds<Pixels>>>> = Rc::new(Cell::new(None));
        let (down_bounds, move_bounds, paint_bounds) = (bounds.clone(), bounds.clone(), bounds);
        let marks = self.seek.marks.iter().filter(|m| m.end > m.start).map(|mark| {
            let left = (mark.start / length).clamp(0.0, 1.0) as f32;
            let width = ((mark.end.min(length) - mark.start) / length).clamp(0.0, 1.0) as f32;
            div().absolute().top_0().bottom_0().left(relative(left)).w(relative(width)).bg(c(mark.colour))
        });
        let dragging = self.seek.dragging.is_some();
        let hover_at = self.seek.hover.filter(|_| !dragging);
        // Where the pointer is, a faint line on the track.
        let hover_line = hover_at.map(|at| {
            div().absolute().top_0().bottom_0().left(relative((at / length) as f32)).w(px(2.)).ml(px(-1.)).bg(glass::track_marker(palette))
        });
        let tip_at = self.seek.dragging.or(self.seek.hover);
        let hover = tip_at.map(|at| {
            let label = self
                .seek
                .marks
                .iter()
                .find(|m| at >= m.start && at < m.end)
                .map_or_else(|| clock_text(at), |m| format!("{} · {}", clock_text(at), m.label));
            div()
                .absolute()
                .bottom(px(20.))
                .left(relative((at / length) as f32))
                .ml(px(-90.))
                .w(px(180.))
                .flex()
                .justify_center()
                .child(
                    ui::tabular(ui::floating_glass())
                        .px(px(8.))
                        .py(px(3.))
                        .rounded(px(ui::RADIUS_CHIP))
                        .border_color(glass::lit_edge(palette))
                        .text_size(px(11.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .whitespace_nowrap()
                        .child(label),
                )
        });
        let track_rest = palette.track_strong;
        let fill = glass::angled(90., palette.accent, palette.sky);
        let track = div()
            .id("seek-timeline")
            .group("seek-timeline")
            .relative()
            .flex_1()
            .h(px(18.))
            .my(px(-7.))
            .flex()
            .items_center()
            .cursor_pointer()
            .child(canvas(move |b, _, _| paint_bounds.set(Some(b)), |_, _, _, _| {}).absolute().inset_0())
            .child(
                div()
                    .relative()
                    .w_full()
                    .h(px(if dragging { 6. } else { 4. }))
                    .rounded_full()
                    .bg(track_rest)
                    .overflow_hidden()
                    .group_hover("seek-timeline", |s| s.h(px(6.)))
                    .child(div().absolute().left_0().top_0().bottom_0().rounded_full().w(relative(share)).bg(fill))
                    .children(marks)
                    .children(hover_line),
            )
            .child(
                ui::knob(12., palette)
                    .absolute()
                    .top(px(3.))
                    .left(relative(share))
                    .ml(px(-6.))
                    .shadow(glass::glow(palette.sky.opacity(0.8), 8.))
                    .when(!dragging, |s| s.opacity(0.75).group_hover("seek-timeline", |s| s.opacity(1.))),
            )
            .children(hover)
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |app, event: &MouseDownEvent, _, cx| {
                    if let Some(at) = time_at(down_bounds.get(), event.position.x, length) {
                        app.seek.dragging = Some(at);
                        cx.notify();
                    }
                    cx.stop_propagation();
                }),
            )
            .on_mouse_move(cx.listener(move |app, event: &MouseMoveEvent, _, cx| {
                let at = time_at(move_bounds.get(), event.position.x, length);
                let inside = move_bounds.get().is_some_and(|b| b.contains(&event.position));
                if app.seek.dragging.is_some() && event.pressed_button == Some(MouseButton::Left) {
                    app.seek.dragging = at;
                } else if app.seek.dragging.is_some() {
                    // Let go outside the window: the drag ends where it was.
                    if let Some(at) = app.seek.dragging.take() {
                        app.seek_media_to(at, cx);
                    }
                }
                app.seek.hover = at.filter(|_| inside);
                cx.notify();
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|app, _: &MouseUpEvent, _, cx| {
                    if let Some(at) = app.seek.dragging.take() {
                        app.seek_media_to(at, cx);
                    }
                }),
            )
            .on_hover(cx.listener(|app, hovered: &bool, _, cx| {
                if !*hovered {
                    app.seek.hover = None;
                    cx.notify();
                }
            }));
        // Time left, length right, both as wide as 00:00:00 so the bar between them keeps still.
        let time = |text: String, colour| clock_label(text).text_color(colour);
        Some(
            ui::tabular(div())
                .h(px(18.))
                .flex()
                .items_center()
                .gap(px(10.))
                .text_size(px(11.5))
                .child(time(clock_text(position), palette.text).justify_end())
                .child(track)
                .child(time(clock_text(length), palette.text_secondary))
                .into_any_element(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clock_texts() {
        assert_eq!(clock_text(0.0), "0:00");
        assert_eq!(clock_text(65.4), "1:05");
        assert_eq!(clock_text(3723.0), "1:02:03");
        assert_eq!(clock_text(-3.0), "0:00");
    }

    #[test]
    fn times_along_the_line() {
        let bounds = Bounds::new(gpui::point(px(100.), px(0.)), gpui::size(px(200.), px(18.)));
        assert_eq!(time_at(Some(bounds), px(200.), 60.0), Some(30.0));
        assert_eq!(time_at(Some(bounds), px(0.), 60.0), Some(0.0));
        assert_eq!(time_at(Some(bounds), px(900.), 60.0), Some(60.0));
        assert_eq!(time_at(None, px(10.), 60.0), None);
    }
}
