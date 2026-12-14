//! Modal dialogs for the manager and list editing, with a small single-line text field.

use alptra_engine::iptv::IptvChannel;
use gpui::{
    div, prelude::*, px, AnyElement, ClipboardItem, Context, CursorStyle, FocusHandle, FontWeight, KeyDownEvent,
    Window,
};

use super::table::fold;
use crate::app::rows::{group_name, Row};
use crate::app::ui::{self, icon, ButtonKind};
use crate::app::{glass, AlptraApp};
use crate::i18n::t;
use crate::theme::Palette;

pub struct Field {
    pub label: Option<&'static str>,
    pub placeholder: &'static str,
    pub text: String,
    pub focus: FocusHandle,
    /// Typing replaces the text, like a selected text box.
    pub selected: bool,
    pub digits_only: bool,
}

impl Field {
    pub fn new(cx: &mut gpui::App) -> Self {
        Self { label: None, placeholder: "", text: String::new(), focus: cx.focus_handle(), selected: false, digits_only: false }
    }

    pub fn labelled(label: &'static str, text: &str, cx: &mut gpui::App) -> Self {
        Self { label: Some(label), text: text.to_owned(), selected: !text.is_empty(), ..Self::new(cx) }
    }

    /// Handles a key typed into the field. Returns true if the text changed.
    pub fn key(&mut self, event: &KeyDownEvent, cx: &mut gpui::App) -> bool {
        let keystroke = &event.keystroke;
        let m = &keystroke.modifiers;
        match keystroke.key.as_str() {
            "backspace" => {
                if m.control || self.selected {
                    self.text.clear();
                } else {
                    self.text.pop();
                }
                self.selected = false;
                true
            }
            "a" if m.control => {
                self.selected = !self.text.is_empty();
                false
            }
            "c" if m.control => {
                cx.write_to_clipboard(ClipboardItem::new_string(self.text.clone()));
                false
            }
            "v" if m.control => {
                let pasted = cx.read_from_clipboard().and_then(|item| item.text()).unwrap_or_default();
                self.type_text(pasted.lines().next().unwrap_or_default());
                true
            }
            _ => match keystroke.key_char.as_ref().filter(|_| !m.control && !m.alt) {
                Some(typed) if typed.chars().all(|ch| !ch.is_control()) => {
                    self.type_text(typed);
                    true
                }
                _ => false,
            },
        }
    }

    fn type_text(&mut self, typed: &str) {
        let typed: String = if self.digits_only { typed.chars().filter(char::is_ascii_digit).collect() } else { typed.to_owned() };
        if self.selected {
            self.text.clear();
            self.selected = false;
        }
        self.text.push_str(&typed);
    }

    pub fn view(&self, id: impl Into<gpui::ElementId>, palette: &Palette, window: &Window) -> gpui::Stateful<gpui::Div> {
        let focused = self.focus.is_focused(window);
        ui::field_frame(focused, palette)
            .id(id)
            .track_focus(&self.focus)
            .h(px(34.))
            .cursor(CursorStyle::IBeam)
            .text_size(px(13.))
            .child(self.line(palette, focused))
    }

    /// The field as a rounded search box with a magnifier icon.
    pub fn search_view(&self, id: impl Into<gpui::ElementId>, palette: &Palette, window: &Window) -> gpui::Stateful<gpui::Div> {
        let focused = self.focus.is_focused(window);
        ui::search_frame(focused, palette)
            .id(id)
            .track_focus(&self.focus)
            .child(icon("search", 14.).text_color(palette.text_tertiary))
            .child(self.line(palette, focused))
    }

    /// Draws the text or placeholder, the selection and the caret.
    fn line(&self, palette: &Palette, focused: bool) -> gpui::Div {
        let empty = self.text.is_empty();
        let (accent, on_accent) = (palette.accent, palette.on_accent);
        div()
            .flex_1()
            .min_w_0()
            .flex()
            .items_center()
            .overflow_hidden()
            .when(empty, |s| s.text_color(palette.text_tertiary).child(t_or_empty(self.placeholder)))
            .when(!empty, |s| {
                s.child(
                    div()
                        .truncate()
                        .rounded(px(3.))
                        .when(self.selected && focused, move |s| s.bg(accent).text_color(on_accent))
                        .child(self.text.clone()),
                )
            })
            .when(focused && !self.selected, |s| s.child(div().flex_none().w(px(1.)).h(px(16.)).bg(palette.text)))
    }
}

fn t_or_empty(key: &'static str) -> String {
    if key.is_empty() { String::new() } else { t(key).to_owned() }
}

/// What a dialog's buttons do.
#[derive(Clone)]
pub enum Purpose {
    // Main window list.
    RenameListChannel(Row),
    RemoveListChannel(Row),
    // Channel manager.
    RemoveSatellite(Vec<String>),
    ResetOrder(bool),
    NewList(Vec<String>),
    MoveToNumber(Vec<String>),
    RenameOne(String),
    Replace(Vec<String>),
    SaveFilter,
    Categories(Vec<String>),
    BackupSearch(Vec<String>),
    /// A teletext page to go to.
    TeletextPage,
    /// The window's list: a satellite channel watched over an internet channel found by name.
    WatchSearch(Row),
    RenameCustomList(i64),
    DeleteCustomList(i64, String),
    NewCategory(Option<Row>),
    DeleteCategory(i32, String),
    /// Text to read, closed with OK.
    Report,
}

impl Purpose {
    /// Whether this is an internet-list search with its matches listed under the field.
    pub fn searches(&self) -> bool {
        matches!(self, Self::BackupSearch(_) | Self::WatchSearch(_))
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Button {
    Primary,
    Secondary,
    Close,
}

pub struct Dialog {
    pub title: String,
    pub body: Option<String>,
    pub note: Option<String>,
    pub fields: Vec<Field>,
    pub primary: Option<String>,
    pub secondary: Option<String>,
    pub close: String,
    /// Enter presses the primary button; otherwise it closes the dialog, like a Cancel default.
    pub enter_is_primary: bool,
    pub purpose: Purpose,
    /// Checkboxes: a name and how many of the `chosen` channels have it.
    pub ticks: Vec<(String, usize)>,
    pub chosen: usize,
    /// Channels found by a search, with the home country first.
    pub found: Vec<IptvChannel>,
}

impl Dialog {
    pub fn new(title: String, purpose: Purpose) -> Self {
        Self {
            title,
            body: None,
            note: None,
            fields: Vec::new(),
            primary: None,
            secondary: None,
            close: t("Cancel").to_owned(),
            enter_is_primary: true,
            purpose,
            ticks: Vec::new(),
            chosen: 0,
            found: Vec::new(),
        }
    }

    pub fn confirm(title: String, body: &str, action: &str, purpose: Purpose) -> Self {
        Self { body: Some(body.to_owned()), primary: Some(action.to_owned()), enter_is_primary: false, ..Self::new(title, purpose) }
    }

    pub fn text(&self, index: usize) -> &str {
        self.fields.get(index).map_or("", |f| f.text.as_str())
    }
}

/// Internet channels whose name or group contains every typed word, home country first.
pub fn find_internet<'a>(channels: impl Iterator<Item = &'a IptvChannel>, text: &str, home: &str, limit: usize) -> Vec<IptvChannel> {
    let words: Vec<String> = text.split_whitespace().map(fold).collect();
    if words.is_empty() {
        return Vec::new();
    }
    let has = |field: &str, word: &str| !field.is_empty() && fold(field).contains(word);
    let mut found: Vec<(bool, String, &IptvChannel)> = channels
        .filter(|channel| {
            let display = channel.display_name();
            let group = group_name(Some(&channel.group));
            words.iter().all(|w| has(&display, w) || has(&channel.name, w) || has(&channel.group, w) || has(&group, w))
        })
        .map(|channel| (!channel_country(channel).eq_ignore_ascii_case(home), channel.display_name().to_lowercase(), channel))
        .collect();
    found.sort_by(|x, y| x.0.cmp(&y.0).then_with(|| x.1.cmp(&y.1)));
    found.into_iter().take(limit).map(|(_, _, channel)| channel.clone()).collect()
}

fn channel_country(channel: &IptvChannel) -> String {
    channel.country().unwrap_or_default()
}

impl AlptraApp {
    pub(super) fn dialog_of(&mut self, in_manager: bool) -> Option<&mut Dialog> {
        if in_manager { self.manager.as_mut().and_then(|m| m.dialog.as_mut()) } else { self.list_dialog.as_mut() }
    }

    pub(in crate::app) fn show_dialog(&mut self, dialog: Dialog, in_manager: bool, window: &mut Window, cx: &mut Context<Self>) {
        let focus = dialog.fields.first().map(|f| f.focus.clone());
        if in_manager {
            if let Some(manager) = self.manager.as_mut() {
                manager.popup = None;
                manager.dialog = Some(dialog);
            }
        } else {
            self.list_dialog = Some(dialog);
        }
        if let Some(focus) = focus {
            window.focus(&focus);
        }
        cx.notify();
    }

    pub(super) fn close_dialog(&mut self, in_manager: bool, window: &mut Window, cx: &mut Context<Self>) {
        if in_manager {
            if let Some(manager) = self.manager.as_mut() {
                manager.dialog = None;
            }
        } else {
            self.list_dialog = None;
        }
        window.focus(&self.tv.focus);
        cx.notify();
    }

    fn dialog_key(&mut self, in_manager: bool, index: usize, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        cx.stop_propagation();
        let key = event.keystroke.key.clone();
        let Some(dialog) = self.dialog_of(in_manager) else { return };
        match key.as_str() {
            "escape" => return self.close_dialog(in_manager, window, cx),
            "enter" => {
                let button = if dialog.enter_is_primary { Button::Primary } else { Button::Close };
                return self.dialog_button(in_manager, button, window, cx);
            }
            "tab" => {
                let next = (index + 1) % dialog.fields.len().max(1);
                if let Some(field) = dialog.fields.get(next) {
                    window.focus(&field.focus);
                }
                return;
            }
            _ => {}
        }
        let Some(field) = dialog.fields.get_mut(index) else { return };
        if field.key(event, cx) {
            if dialog.purpose.searches() {
                self.search_internet(in_manager, cx);
            }
            cx.notify();
        }
    }

    /// A dialog over the page or window, with the rest dimmed and blocked.
    pub(in crate::app) fn dialog_layer(&mut self, in_manager: bool, palette: &Palette, window: &mut Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        let weak = cx.entity().downgrade();
        let dialog = if in_manager { self.manager.as_ref()?.dialog.as_ref()? } else { self.list_dialog.as_ref()? };
        let mut body = div().flex().flex_col().gap(px(12.));
        if let Some(text) = &dialog.body {
            body = body.child(div().text_size(px(14.)).line_height(px(20.)).text_color(palette.text_secondary).child(text.clone()));
        }
        for (index, field) in dialog.fields.iter().enumerate() {
            let key_weak = weak.clone();
            let focus = field.focus.clone();
            let input = field
                .view(("dialog-field", index), palette, window)
                .on_click(move |_, window, _| window.focus(&focus))
                .on_key_down(move |event, window, cx| {
                    let _ = key_weak.update(cx, |app, cx| app.dialog_key(in_manager, index, event, window, cx));
                });
            body = body.child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(6.))
                    .when_some(field.label, |s, label| {
                        s.child(div().text_size(px(12.)).font_weight(FontWeight::MEDIUM).text_color(palette.text_secondary).child(t(label)))
                    })
                    .child(input),
            );
        }
        if let Some(note) = &dialog.note {
            body = body.child(div().text_size(px(12.)).text_color(palette.text_secondary).child(note.clone()));
        }
        if !dialog.ticks.is_empty() {
            let ticks_scroll = ui::kept_scroll("dialog-ticks-scroll", window, cx);
            let mut ticks = ui::scroll_column("dialog-ticks", &ticks_scroll);
            for (index, (name, holding)) in dialog.ticks.iter().enumerate() {
                let all = *holding == dialog.chosen && *holding > 0;
                let some = *holding > 0 && !all;
                let tick_weak = weak.clone();
                ticks = ticks.child(tick_row(("dialog-tick", index), name, all, some, palette).on_click(move |_, _, cx| {
                    let _ = tick_weak.update(cx, |app, cx| app.dialog_tick(in_manager, index, !all, cx));
                }));
            }
            body = body.child(ui::scroll_row(ticks, ui::scrollbar("dialog-ticks-bar", &ticks_scroll, palette)).max_h(px(320.)));
        }
        if dialog.purpose.searches() {
            let found_scroll = ui::kept_scroll("dialog-found-scroll", window, cx);
            let mut list = ui::scroll_column("dialog-found", &found_scroll);
            let hover = palette.caption_hover;
            for (index, channel) in dialog.found.iter().enumerate() {
                let pick_weak = weak.clone();
                list = list.child(
                    div()
                        .id(("dialog-found-row", index))
                        .min_h(px(32.))
                        .px(px(8.))
                        .flex()
                        .items_center()
                        .gap(px(10.))
                        .rounded(px(ui::RADIUS_ROW))
                        .cursor_pointer()
                        .hover(move |s| s.bg(hover))
                        .text_size(px(13.))
                        .child(icon("globe", 13.).text_color(palette.text_tertiary))
                        .child(div().flex_1().min_w_0().truncate().child(channel.name.clone()))
                        .child(
                            div()
                                .flex_none()
                                .max_w(px(180.))
                                .truncate()
                                .text_size(px(12.))
                                .text_color(palette.text_secondary)
                                .child(group_name(Some(&channel.group))),
                        )
                        .on_click(move |_, window, cx| {
                            let _ = pick_weak.update(cx, |app, cx| app.backup_picked(in_manager, index, window, cx));
                        }),
                );
            }
            body = body.child(ui::scroll_row(list, ui::scrollbar("dialog-found-bar", &found_scroll, palette)).max_h(px(300.)));
        }
        let mut buttons = div().flex().justify_end().gap(px(8.)).mt(px(4.)).pt(px(14.)).border_t_1().border_color(glass::hairline(palette));
        for (button, label, kind) in [
            (Button::Close, Some(dialog.close.clone()), ButtonKind::Ghost),
            (Button::Secondary, dialog.secondary.clone(), ButtonKind::Secondary),
            (Button::Primary, dialog.primary.clone(), ButtonKind::Primary),
        ] {
            let Some(label) = label else { continue };
            let button_weak = weak.clone();
            let id = match button {
                Button::Primary => "dialog-primary",
                Button::Secondary => "dialog-secondary",
                Button::Close => "dialog-close",
            };
            buttons = buttons.child(ui::button(id, label, kind, None, palette).min_w(px(96.)).on_click(move |_, window, cx| {
                let _ = button_weak.update(cx, |app, cx| app.dialog_button(in_manager, button, window, cx));
            }));
        }
        let card = ui::modal_frame("dialog-card", 480., None, palette)
            .gap(px(16.))
            .on_key_down(|_, _, cx| cx.stop_propagation())
            .child(div().text_size(px(17.)).font_weight(FontWeight::EXTRA_BOLD).child(dialog.title.clone()))
            .child(body)
            .child(buttons);
        Some(ui::scrim(if in_manager { "manager-dialog" } else { "list-dialog" }, palette).child(card).into_any_element())
    }
}

pub fn tick_row(id: impl Into<gpui::ElementId>, name: &str, all: bool, some: bool, palette: &Palette) -> gpui::Stateful<gpui::Div> {
    let hover = palette.caption_hover;
    div()
        .id(id)
        .min_h(px(32.))
        .px(px(8.))
        .flex()
        .items_center()
        .gap(px(10.))
        .rounded(px(ui::RADIUS_ROW))
        .cursor_pointer()
        .hover(move |s| s.bg(hover))
        .child(ui::tick_box(all, some, palette))
        .child(div().flex_1().min_w_0().truncate().text_size(px(13.)).child(name.to_owned()))
}

pub fn dialog_button(id: &'static str, label: &str, accent: bool, palette: &Palette) -> gpui::Stateful<gpui::Div> {
    let kind = if accent { ButtonKind::Primary } else { ButtonKind::Secondary };
    ui::button(id, label.to_owned(), kind, None, palette).min_w(px(96.))
}
