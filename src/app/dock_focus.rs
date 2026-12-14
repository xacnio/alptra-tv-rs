//! Keyboard and remote navigation of the control bar and the list's header. A key press is dispatched as the
//! button's own click at its position, so buttons behave the same as with the pointer.

use std::cell::RefCell;
use std::time::Duration;

use gpui::{
    canvas, point, prelude::*, Bounds, Context, Div, Modifiers, MouseButton, MouseDownEvent, MouseUpEvent, Pixels,
    PlatformInput, SharedString, Stateful, Window,
};

use super::AlptraApp;
use crate::theme::Palette;

/// Where a walkable button lives.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Zone {
    Dock,
    Header,
}

/// While the bar holds the highlight it stays up this long after the last key.
const DOCK_STAY: Duration = Duration::from_secs(8);

thread_local! {
    /// The walkable buttons as last drawn, with where they were.
    static SPOTS: RefCell<Vec<(Zone, SharedString, Bounds<Pixels>)>> = const { RefCell::new(Vec::new()) };
}

/// Called as the bar is drawn: the places of the frame before are forgotten.
pub(super) fn begin_dock_frame() {
    begin_frame(Zone::Dock);
}

/// Called as a zone is drawn: its places of the frame before are forgotten.
pub(super) fn begin_frame(zone: Zone) {
    SPOTS.with(|spots| spots.borrow_mut().retain(|(z, _, _)| *z != zone));
}

/// Notes a button where it is laid out; the button must be `relative`.
fn probe(zone: Zone, id: SharedString) -> impl IntoElement {
    canvas(
        move |bounds, _, _| {
            SPOTS.with(|spots| {
                let mut spots = spots.borrow_mut();
                spots.retain(|(z, known, _)| !(*z == zone && *known == id));
                spots.push((zone, id.clone(), bounds));
            });
        },
        |_, _, _, _| {},
    )
    .absolute()
    .top_0()
    .left_0()
    .size_full()
}

/// The buttons of a zone by row, then left to right; rows are told apart by their middles.
fn rows(zone: Zone) -> Vec<Vec<(SharedString, Bounds<Pixels>)>> {
    let mut spots: Vec<_> = SPOTS.with(|spots| {
        spots.borrow().iter().filter(|(z, _, _)| *z == zone).map(|(_, id, b)| (id.clone(), *b)).collect()
    });
    let middle = |b: &Bounds<Pixels>| f32::from(b.origin.y + b.size.height / 2.);
    spots.sort_by(|a, b| middle(&a.1).total_cmp(&middle(&b.1)));
    let mut rows: Vec<Vec<(SharedString, Bounds<Pixels>)>> = Vec::new();
    for spot in spots {
        match rows.last_mut() {
            Some(row) if (middle(&row[0].1) - middle(&spot.1)).abs() < 12. => row.push(spot),
            _ => rows.push(vec![spot]),
        }
    }
    for row in &mut rows {
        row.sort_by(|a, b| f32::from(a.1.origin.x).total_cmp(&f32::from(b.1.origin.x)));
    }
    rows
}

/// The buttons in the order the keys walk them: by row, then left to right.
fn ordered(zone: Zone) -> Vec<(SharedString, Bounds<Pixels>)> {
    rows(zone).into_iter().flatten().collect()
}

/// A button of the bar, walkable from the keys and ringed while `cursor` names it.
pub(super) fn walkable(cursor: &Option<SharedString>, id: &str, button: Stateful<Div>, palette: &Palette) -> Stateful<Div> {
    walkable_in(Zone::Dock, cursor, id, button, palette)
}

/// A button of a zone, walkable from the keys and ringed while `cursor` names it.
pub(super) fn walkable_in(
    zone: Zone,
    cursor: &Option<SharedString>,
    id: &str,
    button: Stateful<Div>,
    palette: &Palette,
) -> Stateful<Div> {
    let id = SharedString::from(id.to_owned());
    let focused = cursor.as_ref() == Some(&id);
    let ring = palette.focus;
    button.relative().child(probe(zone, id)).when(focused, |s| s.border_2().border_color(ring))
}

/// The button's own click, at its middle, after this update.
fn press(bounds: Bounds<Pixels>, window: &mut Window, cx: &mut Context<AlptraApp>) {
    let at = point(bounds.origin.x + bounds.size.width / 2., bounds.origin.y + bounds.size.height / 2.);
    window.defer(cx, move |window, cx| {
        let down =
            MouseDownEvent { button: MouseButton::Left, position: at, modifiers: Modifiers::default(), click_count: 1, first_mouse: false };
        window.dispatch_event(PlatformInput::MouseDown(down), cx);
        let up = MouseUpEvent { button: MouseButton::Left, position: at, modifiers: Modifiers::default(), click_count: 1 };
        window.dispatch_event(PlatformInput::MouseUp(up), cx);
    });
}

impl AlptraApp {
    /// Keys while the bar holds the highlight, or Tab onto it. True where the key was the bar's.
    pub(super) fn dock_key(&mut self, key: &str, shift: bool, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if !self.tv.controls_visible && key != "tab" {
            self.tv.dock_cursor = None;
            return false;
        }
        let spots = ordered(Zone::Dock);
        if spots.is_empty() && key != "tab" {
            self.tv.dock_cursor = None;
            return false;
        }
        let at = self.tv.dock_cursor.as_ref().and_then(|id| spots.iter().position(|(known, _)| known == id));
        let step = |by: i32, at: Option<usize>| {
            let count = spots.len().max(1) as i32;
            let from = at.map_or(if by > 0 { -1 } else { count }, |i| i as i32);
            spots[(from + by).rem_euclid(count) as usize].0.clone()
        };
        match (key, at) {
            ("tab", None) if !self.tv.controls_visible => {
                // The bar comes up first, its main button highlighted once it is drawn.
                self.tv.dock_cursor = Some("play-pause".into());
            }
            ("tab", None) if spots.is_empty() => return false,
            ("tab", None) => {
                // Onto the bar at its main button.
                let first = spots.iter().find(|(id, _)| id.as_ref() == "play-pause").map(|(id, _)| id.clone());
                self.tv.dock_cursor = Some(first.unwrap_or_else(|| spots[0].0.clone()));
            }
            ("tab", Some(_)) => self.tv.dock_cursor = Some(step(if shift { -1 } else { 1 }, at)),
            // Left off the bar's first button goes back to the list beside it.
            ("left", Some(0)) if self.list_shown() => {
                self.tv.dock_cursor = None;
                cx.notify();
                return true;
            }
            ("left", Some(_)) => self.tv.dock_cursor = Some(step(-1, at)),
            ("down", Some(_)) => {}
            ("right", Some(_)) => self.tv.dock_cursor = Some(step(1, at)),
            ("escape" | "up", Some(_)) => {
                self.tv.dock_cursor = None;
                cx.notify();
                return true;
            }
            ("enter" | "space", Some(index)) => press(spots[index].1, window, cx),
            _ => return false,
        }
        self.show_controls(Some(DOCK_STAY), cx);
        cx.notify();
        true
    }

    /// Onto the list's header from its first row: the bottom row of the header, its first button.
    pub(super) fn enter_header(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(row) = rows(Zone::Header).pop() else { return false };
        self.tv.header_cursor = Some(row[0].0.clone());
        cx.notify();
        true
    }

    /// Keys while the list's header holds the highlight. True where the key was the header's.
    pub(super) fn header_key(&mut self, key: &str, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let rows = rows(Zone::Header);
        let found = self.tv.header_cursor.as_ref().and_then(|id| {
            rows.iter().enumerate().find_map(|(r, row)| row.iter().position(|(known, _)| known == id).map(|c| (r, c)))
        });
        let Some((r, c)) = found else {
            self.tv.header_cursor = None;
            return false;
        };
        let nearest = |row: &Vec<(SharedString, Bounds<Pixels>)>, from: Bounds<Pixels>| {
            let x = f32::from(from.origin.x + from.size.width / 2.);
            row.iter()
                .min_by(|a, b| {
                    let d = |s: &Bounds<Pixels>| (f32::from(s.origin.x + s.size.width / 2.) - x).abs();
                    d(&a.1).total_cmp(&d(&b.1))
                })
                .map(|(id, _)| id.clone())
        };
        let here = rows[r][c].1;
        match key {
            "left" if c > 0 => self.tv.header_cursor = Some(rows[r][c - 1].0.clone()),
            "right" if c + 1 < rows[r].len() => self.tv.header_cursor = Some(rows[r][c + 1].0.clone()),
            "left" | "right" => {}
            "up" if r > 0 => self.tv.header_cursor = nearest(&rows[r - 1], here),
            "up" => {}
            "down" if r + 1 < rows.len() => self.tv.header_cursor = nearest(&rows[r + 1], here),
            "down" | "escape" => {
                // Back to the rows.
                self.tv.header_cursor = None;
                if self.selected_index().is_none() {
                    self.move_selection(0, cx);
                }
            }
            "enter" | "space" => press(here, window, cx),
            _ => return false,
        }
        cx.notify();
        true
    }
}
