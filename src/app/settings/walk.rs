//! Arrow-key and remote navigation of settings. Every control and page in the list records where it is drawn;
//! arrows move a focus ring to the nearest one in that direction and Enter clicks it. Number fields get a
//! keypad navigable with the arrows, since remotes have no digits.

use std::cell::{Cell, RefCell};

use gpui::{
    canvas, div, outline, point, prelude::*, px, BorderStyle, Bounds, Context, Corners, Edges, Entity, FontWeight, Hsla,
    Modifiers, MouseButton, MouseDownEvent, MouseUpEvent, Pixels, PlatformInput, SharedString, Window,
};

use super::SettingsView;
use crate::app::glass;
use crate::app::text_input::{TextInput, TextInputEvent};
use crate::app::ui;
use crate::i18n::t;
use crate::theme::Palette;

/// What Enter does on a spot.
#[derive(Clone)]
pub enum Kind {
    Press,
    /// A page in the left list; up/down arrows open it as they reach it.
    Nav(&'static str),
    Text(Entity<TextInput>),
    Number(Entity<TextInput>, i64, i64),
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Area {
    Page,
    Nav,
    Over,
}

#[derive(Clone)]
struct Spot {
    id: SharedString,
    bounds: Bounds<Pixels>,
    kind: Kind,
    layer: u8,
    area: Area,
}

thread_local! {
    static SPOTS: RefCell<Vec<Spot>> = const { RefCell::new(Vec::new()) };
    static LAYER: Cell<(u8, Area)> = const { Cell::new((0, Area::Page)) };
    static CURSOR: RefCell<Option<SharedString>> = const { RefCell::new(None) };
    static RING: Cell<Option<Hsla>> = const { Cell::new(None) };
    static PRESSING: Cell<bool> = const { Cell::new(false) };
}

/// Called as the view is drawn: forgets the previous frame's spots.
pub fn begin_frame(palette: &Palette) {
    SPOTS.with(|spots| spots.borrow_mut().clear());
    LAYER.set((0, Area::Page));
    RING.set(Some(palette.focus));
}

/// What is drawn from here on: its layer (a list or dialog over the page is above it) and its area.
pub fn set_layer(layer: u8, area: Area) {
    LAYER.set((layer, area));
}

/// A real pointer press (not one synthesized for Enter): the ring disappears.
pub fn pointer_pressed() {
    if !PRESSING.get() {
        CURSOR.with(|c| *c.borrow_mut() = None);
    }
}

pub fn forget() {
    CURSOR.with(|c| *c.borrow_mut() = None);
}

/// Records a control's layout position and draws the ring while focused; the control must be `relative`.
pub fn probe(id: impl Into<SharedString>, kind: Kind) -> impl IntoElement {
    let id = id.into();
    let (layer, area) = LAYER.get();
    let ringed = id.clone();
    canvas(
        move |bounds, _, _| {
            SPOTS.with(|spots| {
                let mut spots = spots.borrow_mut();
                if !spots.iter().any(|s| s.id == id) {
                    spots.push(Spot { id: id.clone(), bounds, kind: kind.clone(), layer, area });
                }
            });
        },
        move |bounds, _, window, _| {
            let on = CURSOR.with(|c| c.borrow().as_ref() == Some(&ringed));
            if let (true, Some(colour)) = (on, RING.get()) {
                let mut ring = outline(bounds, colour, BorderStyle::Solid);
                ring.border_widths = Edges::all(px(2.));
                ring.corner_radii = Corners::all(px(6.));
                window.paint_quad(ring);
            }
        },
    )
    .absolute()
    .top_0()
    .left_0()
    .size_full()
}

/// Spots of the top layer: a list or dialog over the page captures the arrows.
fn top_spots() -> Vec<Spot> {
    let spots = SPOTS.with(|spots| spots.borrow().clone());
    let top = spots.iter().map(|s| s.layer).max().unwrap_or(0);
    spots.into_iter().filter(|s| s.layer == top).collect()
}

/// Nearest spot from `from` in the arrow's direction, weighting sideways distance more.
fn nearest(spots: &[Spot], from: usize, key: &str) -> Option<usize> {
    let here = spots[from].bounds;
    let c = here.center();
    spots
        .iter()
        .enumerate()
        .filter(|(i, _)| *i != from)
        .filter_map(|(i, s)| {
            let b = s.bounds;
            let o = b.center();
            let (ahead, aside) = match key {
                "down" => (f32::from(b.top() - here.bottom()).max(0.), f32::from(o.x - c.x).abs()),
                "up" => (f32::from(here.top() - b.bottom()).max(0.), f32::from(o.x - c.x).abs()),
                "right" => (f32::from(b.left() - here.right()).max(0.), f32::from(o.y - c.y).abs()),
                _ => (f32::from(here.left() - b.right()).max(0.), f32::from(o.y - c.y).abs()),
            };
            let beyond = match key {
                "down" => o.y > c.y + px(2.) && b.top() >= here.top() + px(2.),
                "up" => o.y < c.y - px(2.) && b.bottom() <= here.bottom() - px(2.),
                "right" => o.x > c.x + px(2.) && b.left() >= here.left() + px(2.),
                _ => o.x < c.x - px(2.) && b.right() <= here.right() - px(2.),
            };
            beyond.then_some((i, ahead + aside * 2.))
        })
        .min_by(|a, b| a.1.total_cmp(&b.1))
        .map(|(i, _)| i)
}

/// Number keypad: typed text, whether the first digit replaces the old value, and the key under the ring.
pub struct Keypad {
    input: Entity<TextInput>,
    minimum: i64,
    maximum: i64,
    text: String,
    replace: bool,
    at: (usize, usize),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Pad {
    Digit(char),
    Clear,
    Back,
    Cancel,
    Done,
}

const PAD: [&[Pad]; 5] = [
    &[Pad::Digit('1'), Pad::Digit('2'), Pad::Digit('3')],
    &[Pad::Digit('4'), Pad::Digit('5'), Pad::Digit('6')],
    &[Pad::Digit('7'), Pad::Digit('8'), Pad::Digit('9')],
    &[Pad::Clear, Pad::Digit('0'), Pad::Back],
    &[Pad::Cancel, Pad::Done],
];

impl SettingsView {
    /// Arrows, Enter and keypad keys while nothing else has keyboard focus. True when handled here.
    pub(super) fn walk_key(&mut self, key: &str, plain: bool, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.keypad.is_some() {
            return self.keypad_key(key, window, cx);
        }
        if !plain {
            return false;
        }
        if window.focused(cx).is_some_and(|f| f != self.focus && f != self.nav_focus) {
            return false;
        }
        let spots = top_spots();
        let current = CURSOR.with(|c| c.borrow().clone()).and_then(|id| spots.iter().position(|s| s.id == id));
        match key {
            "up" | "down" | "left" | "right" => {
                let vertical = matches!(key, "up" | "down");
                let Some(at) = current else {
                    // The page list keeps its own up/down handling until the arrows walk.
                    if vertical && self.nav_focus.is_focused(window) && self.popup.is_none() && self.dialog.is_none() {
                        return false;
                    }
                    let group = self.group;
                    let start = spots
                        .iter()
                        .position(|s| matches!(s.kind, Kind::Nav(k) if k == group))
                        .or_else(|| spots.iter().position(|s| s.area != Area::Nav));
                    let Some(start) = start.or((!spots.is_empty()).then_some(0)) else { return false };
                    self.walk_to(&spots[start], cx);
                    return true;
                };
                match nearest(&spots, at, key) {
                    Some(mut to) => {
                        // Sideways into the page list: onto the currently open page.
                        if !vertical && spots[to].area == Area::Nav && spots[at].area != Area::Nav {
                            let group = self.group;
                            if let Some(open) = spots.iter().position(|s| matches!(s.kind, Kind::Nav(k) if k == group)) {
                                to = open;
                            }
                        }
                        let spot = spots[to].clone();
                        self.walk_to(&spot, cx);
                        if let (true, Area::Nav, Kind::Nav(group)) = (vertical, spots[at].area, &spot.kind) {
                            self.switch_to(group, window, cx);
                        }
                    }
                    None if vertical && spots[at].area == Area::Page => {
                        // Rows further on may not be drawn yet: the page scrolls to them.
                        let offset = self.scroll.offset();
                        let by = if key == "down" { px(-240.) } else { px(240.) };
                        let lowest = -self.scroll.max_offset().height;
                        self.scroll.set_offset(point(offset.x, (offset.y + by).clamp(lowest, px(0.))));
                    }
                    None => {}
                }
                cx.notify();
                true
            }
            "enter" => {
                let Some(at) = current else { return false };
                let spot = spots[at].clone();
                self.press_spot(spot, window, cx);
                true
            }
            _ => false,
        }
    }

    fn walk_to(&mut self, spot: &Spot, cx: &mut Context<Self>) {
        CURSOR.with(|c| *c.borrow_mut() = Some(spot.id.clone()));
        let scroll = match spot.area {
            Area::Page => &self.scroll,
            Area::Nav => &self.nav_scroll,
            Area::Over => return cx.notify(),
        };
        let view = scroll.bounds();
        let offset = scroll.offset();
        let margin = px(16.);
        let lowest = -scroll.max_offset().height;
        let y = if spot.bounds.bottom() > view.bottom() {
            offset.y - (spot.bounds.bottom() - view.bottom() + margin)
        } else if spot.bounds.top() < view.top() {
            offset.y + (view.top() - spot.bounds.top() + margin)
        } else {
            offset.y
        };
        scroll.set_offset(point(offset.x, y.clamp(lowest, px(0.))));
        cx.notify();
    }

    fn press_spot(&mut self, spot: Spot, window: &mut Window, cx: &mut Context<Self>) {
        match spot.kind {
            Kind::Text(input) => input.read(cx).focus(window),
            Kind::Number(input, minimum, maximum) => {
                let text = input.read(cx).text().trim().to_owned();
                self.keypad = Some(Keypad { input, minimum, maximum, text, replace: true, at: (0, 0) });
                cx.notify();
            }
            Kind::Press | Kind::Nav(_) => {
                let at = spot.bounds.center();
                // After this update: the control's own handler updates the view.
                window.defer(cx, move |window, cx| {
                    PRESSING.set(true);
                    let down = MouseDownEvent {
                        button: MouseButton::Left,
                        position: at,
                        modifiers: Modifiers::default(),
                        click_count: 1,
                        first_mouse: false,
                    };
                    window.dispatch_event(PlatformInput::MouseDown(down), cx);
                    let up = MouseUpEvent { button: MouseButton::Left, position: at, modifiers: Modifiers::default(), click_count: 1 };
                    window.dispatch_event(PlatformInput::MouseUp(up), cx);
                    PRESSING.set(false);
                });
            }
        }
    }

    /// Enter in a field returns the arrows to the page when the ring brought them there.
    pub(super) fn field_submitted(&mut self, window: &mut Window) {
        if CURSOR.with(|c| c.borrow().is_some()) {
            window.focus(&self.focus);
        }
    }

    // --- keypad ---

    fn keypad_key(&mut self, key: &str, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some(pad) = self.keypad.as_mut() else { return false };
        let (row, column) = pad.at;
        match key {
            "up" if row > 0 => pad.at = (row - 1, map_column(column, row, row - 1)),
            "down" if row + 1 < PAD.len() => pad.at = (row + 1, map_column(column, row, row + 1)),
            "left" if column > 0 => pad.at.1 -= 1,
            "right" if column + 1 < PAD[row].len() => pad.at.1 += 1,
            "up" | "down" | "left" | "right" => {}
            "enter" => {
                let press = PAD[row][column];
                self.keypad_press(press, window, cx);
            }
            "backspace" => self.keypad_press(Pad::Back, window, cx),
            "escape" => self.keypad_press(Pad::Cancel, window, cx),
            digit if digit.len() == 1 && digit.chars().all(|c| c.is_ascii_digit()) => {
                self.keypad_press(Pad::Digit(digit.chars().next().unwrap_or('0')), window, cx)
            }
            _ => {}
        }
        cx.notify();
        true
    }

    fn keypad_press(&mut self, press: Pad, window: &mut Window, cx: &mut Context<Self>) {
        let Some(pad) = self.keypad.as_mut() else { return };
        match press {
            Pad::Digit(digit) => {
                if pad.replace {
                    pad.text.clear();
                    pad.replace = false;
                }
                if pad.text.len() < 9 {
                    pad.text.push(digit);
                }
            }
            Pad::Clear => {
                pad.text.clear();
                pad.replace = false;
            }
            Pad::Back => {
                pad.replace = false;
                pad.text.pop();
            }
            Pad::Cancel => self.keypad = None,
            Pad::Done => {
                let Some(pad) = self.keypad.take() else { return };
                if let Ok(number) = pad.text.parse::<i64>() {
                    let shown = number.clamp(pad.minimum, pad.maximum).to_string();
                    // The field commits as on its own Enter.
                    pad.input.update(cx, |input, cx| {
                        input.set_text(shown, cx);
                        cx.emit(TextInputEvent::Submitted);
                    });
                }
                window.focus(&self.focus);
            }
        }
        cx.notify();
    }

    /// The keypad over the page, while a number is entered with it.
    pub(super) fn keypad_layer(&mut self, palette: &Palette, cx: &mut Context<Self>) -> Option<gpui::AnyElement> {
        let pad = self.keypad.as_ref()?;
        let shown = if pad.text.is_empty() { "—".to_owned() } else { pad.text.clone() };
        let mut grid = div().flex().flex_col().gap(px(6.));
        for (row, keys) in PAD.iter().enumerate() {
            let mut line = div().flex().gap(px(6.));
            for (column, press) in keys.iter().enumerate() {
                let press = *press;
                let on = pad.at == (row, column);
                let text: SharedString = match press {
                    Pad::Digit(d) => d.to_string().into(),
                    Pad::Clear => t("Clear").into(),
                    Pad::Back => "⌫".into(),
                    Pad::Cancel => t("Cancel").into(),
                    Pad::Done => t("Done").into(),
                };
                let (fill, edge) = if on {
                    (glass::lit(palette), palette.focus)
                } else {
                    (glass::control(palette).into(), glass::hairline(palette))
                };
                line = line.child(
                    div()
                        .id(SharedString::from(format!("keypad-{row}-{column}")))
                        .flex_1()
                        .h(px(44.))
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded(px(ui::RADIUS_CONTROL))
                        .bg(fill)
                        .border_2()
                        .border_color(edge)
                        .cursor_pointer()
                        .text_size(px(if matches!(press, Pad::Digit(_)) { 18. } else { 13. }))
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(text)
                        .on_click(cx.listener(move |view, _, window, cx| {
                            cx.stop_propagation();
                            if let Some(pad) = view.keypad.as_mut() {
                                pad.at = (row, column);
                            }
                            view.keypad_press(press, window, cx);
                        })),
                );
            }
            grid = grid.child(line);
        }
        let card = div()
            .w(px(280.))
            .p(px(16.))
            .flex()
            .flex_col()
            .gap(px(12.))
            .rounded(px(ui::RADIUS_MENU))
            .bg(glass::sheet(palette))
            .border_1()
            .border_color(glass::edge_strong(palette))
            .shadow_xl()
            .child(
                ui::field_frame(true, palette)
                    .h(px(40.))
                    .justify_end()
                    .text_size(px(20.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(shown),
            )
            .child(grid);
        Some(
            div()
                .id("settings-keypad")
                .absolute()
                .inset_0()
                .flex()
                .items_center()
                .justify_center()
                .bg(gpui::black().opacity(0.35))
                .occlude()
                .on_click(cx.listener(|view, _, _, cx| {
                    view.keypad = None;
                    cx.notify();
                }))
                .child(div().id("settings-keypad-card").on_click(|_, _, cx| cx.stop_propagation()).child(card))
                .into_any_element(),
        )
    }
}

/// Column a key lands on when rows have different lengths.
fn map_column(column: usize, from: usize, to: usize) -> usize {
    let (from_len, to_len) = (PAD[from].len(), PAD[to].len());
    if from_len == to_len {
        column
    } else if to_len < from_len {
        if column == 0 { 0 } else { to_len - 1 }
    } else if column == 0 {
        0
    } else {
        to_len - 1
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spot(id: &str, x: f32, y: f32) -> Spot {
        Spot {
            id: id.to_owned().into(),
            bounds: Bounds::new(point(px(x), px(y)), gpui::size(px(80.), px(30.))),
            kind: Kind::Press,
            layer: 0,
            area: Area::Page,
        }
    }

    #[test]
    fn the_nearest_one_that_way_is_found() {
        let spots = vec![spot("a", 0., 0.), spot("b", 200., 0.), spot("c", 0., 100.), spot("d", 200., 60.)];
        assert_eq!(nearest(&spots, 0, "right"), Some(1));
        assert_eq!(nearest(&spots, 0, "down"), Some(2));
        assert_eq!(nearest(&spots, 1, "down"), Some(3));
        assert_eq!(nearest(&spots, 0, "up"), None);
        assert_eq!(nearest(&spots, 3, "left"), Some(2));
    }
}
