//! The on-screen keyboard for the channel search when only a remote is at hand: a grid of keys the arrows
//! walk, with Enter typing the highlighted one.

use gpui::{div, prelude::*, px, rgba, AnyElement, Context, FontWeight};

use super::glass;
use super::ui::{self, icon};
use super::AlptraApp;
use crate::i18n::t;
use crate::theme::Palette;

const COLUMNS: usize = 10;
const KEY: f32 = 46.;
const GAP: f32 = 6.;

/// Ten keys wide: digits first, since channels are searched by number as often as by name, then Turkish in
/// its own order with the four letters it does not have.
const LETTERS: [&str; 5] = ["0123456789", "ABCÇDEFGĞH", "IİJKLMNOÖP", "QRSŞTUÜVWX", "YZ"];

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Press {
    Type(char),
    Space,
    Backspace,
    Clear,
    Close,
}

/// A key: what it does, its first column and how many it spans.
#[derive(Clone, Copy, Debug)]
struct Key {
    press: Press,
    column: usize,
    span: usize,
}

fn rows() -> Vec<Vec<Key>> {
    let mut rows: Vec<Vec<Key>> = LETTERS
        .iter()
        .map(|letters| letters.chars().enumerate().map(|(column, c)| Key { press: Press::Type(c), column, span: 1 }).collect())
        .collect();
    // What is not a letter shares the last row with the two that are left.
    let last = rows.last_mut().expect("rows");
    for (column, press) in [(2, Press::Space), (4, Press::Backspace), (6, Press::Clear), (8, Press::Close)] {
        last.push(Key { press, column, span: 2 });
    }
    rows
}

/// The key of a row that covers a column, or the nearest before it.
fn key_at(row: &[Key], column: usize) -> usize {
    row.iter().rposition(|key| key.column <= column).unwrap_or(0)
}

impl AlptraApp {
    pub(super) fn open_search_keyboard(&mut self, cx: &mut Context<Self>) {
        self.tv.keyboard = Some((1, 0));
        cx.notify();
    }

    fn close_search_keyboard(&mut self, cx: &mut Context<Self>) {
        self.tv.keyboard = None;
        cx.notify();
    }

    fn keyboard_press(&mut self, press: Press, cx: &mut Context<Self>) {
        let mut text = self.tv.view.search.clone();
        match press {
            Press::Type(c) => text.push(c),
            Press::Space => text.push(' '),
            Press::Backspace => {
                text.pop();
            }
            Press::Clear => text.clear(),
            Press::Close => return self.close_search_keyboard(cx),
        }
        self.set_search(text, cx);
    }

    /// The keys while the keyboard is up; true when it took the key.
    pub(super) fn search_keyboard_key(&mut self, key: &str, cx: &mut Context<Self>) -> bool {
        let Some((row, column)) = self.tv.keyboard else { return false };
        let rows = rows();
        let here = key_at(&rows[row], column);
        let cursor = match key {
            "left" => {
                let at = here.saturating_sub(1);
                (row, rows[row][at].column)
            }
            "right" => {
                let at = (here + 1).min(rows[row].len() - 1);
                (row, rows[row][at].column)
            }
            "up" => (row.saturating_sub(1), column),
            "down" => ((row + 1).min(rows.len() - 1), column),
            "enter" | "space" => {
                self.keyboard_press(rows[row][here].press, cx);
                return true;
            }
            "backspace" => {
                self.keyboard_press(Press::Backspace, cx);
                return true;
            }
            "escape" => {
                self.close_search_keyboard(cx);
                return true;
            }
            _ => return false,
        };
        // Where a row is shorter, the highlight goes to its key nearest the column.
        let (row, column) = cursor;
        self.tv.keyboard = Some((row, rows[row][key_at(&rows[row], column)].column));
        cx.notify();
        true
    }

    pub(super) fn search_keyboard_layer(&self, palette: &Palette, cx: &mut Context<Self>) -> Option<AnyElement> {
        let (cursor_row, cursor_column) = self.tv.keyboard?;
        let rows = rows();
        let query = if self.tv.view.search.is_empty() { t("Search channels").to_owned() } else { self.tv.view.search.clone() };
        let mut grid = div().flex().flex_col().gap(px(GAP));
        for (r, row) in rows.iter().enumerate() {
            let mut line = div().flex().gap(px(GAP));
            for key in row {
                let lit = r == cursor_row && key.column <= cursor_column && cursor_column < key.column + key.span;
                let width = KEY * key.span as f32 + GAP * (key.span - 1) as f32;
                let press = key.press;
                let (label, glyph, tip): (Option<String>, Option<&str>, Option<&str>) = match press {
                    Press::Type(c) => (Some(c.to_string()), None, None),
                    Press::Space => (Some(t("Space").to_owned()), None, None),
                    Press::Backspace => (None, Some("delete-left"), Some(t("Backspace"))),
                    Press::Clear => (None, Some("x"), Some(t("Clear"))),
                    Press::Close => (None, Some("keyboard"), Some(t("Close the keyboard"))),
                };
                let mut cell = div()
                    .id(("keyboard-key", r * COLUMNS + key.column))
                    .w(px(width))
                    .h(px(KEY))
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(px(ui::RADIUS_CHIP))
                    .bg(ui::alt_fill(palette))
                    .border_2()
                    .border_color(if lit { palette.focus } else { gpui::transparent_black() })
                    .cursor_pointer()
                    .hover(|s| s.bg(glass::pane_hover(palette)))
                    .on_click(cx.listener(move |app, _, _, cx| {
                        app.tv.keyboard = Some((r, key_column(press)));
                        app.keyboard_press(press, cx);
                    }));
                if let Some(label) = label {
                    let size = if matches!(press, Press::Type(_)) { 17. } else { 13. };
                    cell = cell.child(div().text_size(px(size)).font_weight(FontWeight::SEMIBOLD).child(label));
                }
                if let Some(glyph) = glyph {
                    cell = cell.child(icon(glyph, 15.));
                }
                if let Some(tip) = tip {
                    cell = cell.tooltip(ui::tip(tip, *palette));
                }
                line = line.child(cell);
            }
            grid = grid.child(line);
        }
        Some(
            div()
                .absolute()
                .inset_0()
                .flex()
                .items_center()
                .justify_center()
                .bg(rgba(0x000000cc))
                .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .child(
                    div()
                        .p(px(16.))
                        .flex()
                        .flex_col()
                        .gap(px(12.))
                        .rounded(px(12.))
                        .bg(glass::sheet(palette))
                        .border_1()
                        .border_color(glass::edge(palette))
                        .child(div().max_w(px(520.)).truncate().text_size(px(20.)).font_weight(FontWeight::SEMIBOLD).child(query))
                        .child(grid),
                )
                .into_any_element(),
        )
    }
}

/// The column the highlight is left on after a key is clicked.
fn key_column(press: Press) -> usize {
    rows().iter().flatten().find(|key| key.press == press).map_or(0, |key| key.column)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_last_row_holds_every_key_once() {
        let rows = rows();
        assert_eq!(rows[4].len(), 6);
        assert_eq!(key_at(&rows[4], 5), 3);
        assert_eq!(key_at(&rows[4], 9), 5);
        assert!(rows[..4].iter().all(|row| row.len() == COLUMNS));
    }
}
