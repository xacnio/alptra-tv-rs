//! A single-line text box for the films page: takes input while focused, caret at the end.

use gpui::{div, prelude::*, px, App, Div, FocusHandle, KeyDownEvent, Window};

use crate::app::ui;
use crate::app::ui::icon;
use crate::theme::Palette;

pub struct TextField {
    pub text: String,
    pub focus: FocusHandle,
}

/// What a key did to the box.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Typed {
    Changed,
    Enter,
    Escape,
    /// Not a key the box handles; passed on to the page.
    Passed,
    /// Handled, nothing changed.
    Kept,
}

impl TextField {
    pub fn new(text: impl Into<String>, cx: &mut App) -> Self {
        Self { text: text.into(), focus: cx.focus_handle() }
    }

    pub fn key(&mut self, event: &KeyDownEvent) -> Typed {
        let keystroke = &event.keystroke;
        let m = &keystroke.modifiers;
        match keystroke.key.as_str() {
            "escape" => Typed::Escape,
            "enter" => Typed::Enter,
            "backspace" => {
                if self.text.is_empty() {
                    return Typed::Kept;
                }
                if m.control {
                    self.text.clear();
                } else {
                    self.text.pop();
                }
                Typed::Changed
            }
            "tab" => Typed::Passed,
            _ => match keystroke.key_char.as_ref().filter(|_| !m.control && !m.alt) {
                Some(typed) if typed.chars().all(|c| !c.is_control()) => {
                    self.text.push_str(typed);
                    Typed::Changed
                }
                _ if m.control || m.alt || keystroke.key.starts_with('f') && keystroke.key.len() > 1 => Typed::Passed,
                _ => Typed::Kept,
            },
        }
    }

    /// The box itself; the caller adds its id and key and click handlers.
    pub fn view(&self, placeholder: &str, glyph: Option<&'static str>, palette: &Palette, window: &Window) -> Div {
        let focused = self.focus.is_focused(window);
        let empty = self.text.is_empty();
        ui::search_frame(focused, palette)
            .track_focus(&self.focus)
            .h(px(32.))
            .pl(px(if glyph.is_some() { 12. } else { 14. }))
            .pr(px(12.))
            .children(glyph.map(|g| icon(g, 14.).text_color(if focused { palette.focus } else { palette.text_tertiary })))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .items_center()
                    .text_size(px(13.))
                    // Empty: the caret sits before the placeholder; otherwise after the text.
                    .when(empty && focused, |s| s.child(div().w(px(1.)).h(px(15.)).flex_none().bg(palette.text)))
                    .when(empty, |s| s.child(div().truncate().text_color(palette.text_tertiary).child(placeholder.to_owned())))
                    .when(!empty, |s| s.child(div().truncate().text_color(palette.text).child(self.text.clone())))
                    .when(!empty && focused, |s| s.child(div().w(px(1.)).h(px(15.)).flex_none().bg(palette.text))),
            )
    }
}
