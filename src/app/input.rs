//! Keyboard input: shortcuts, list navigation, Back, and channel numbers typed on the keys or the pad.

use gpui::{Context, KeyDownEvent, Window};

use super::keys::{self, Shortcut};
use super::menus::PadKey;
use super::number_entry::{self, Typed};
use super::tv::{self, EntryCard, MenuKind};
use super::AlptraApp;
use crate::i18n::t;

impl AlptraApp {
    pub(super) fn key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if self.list_dialog_key(event, window, cx) {
            return;
        }
        if self.teletext_key(event, cx) {
            return;
        }
        let keystroke = &event.keystroke;
        let m = &keystroke.modifiers;
        let plain = !m.control && !m.alt && !m.shift;
        if plain && self.search_keyboard_key(keystroke.key.as_str(), cx) {
            return;
        }
        let key = keystroke.key.as_str();
        // An open menu walks with the arrows.
        if plain && self.tv.menu.is_some() && self.menu_key(key, window, cx) {
            return;
        }
        // The list's header while it holds the highlight.
        if plain && self.tv.header_cursor.is_some() {
            if self.list_shown() && self.header_key(key, window, cx) {
                return;
            }
            self.tv.header_cursor = None;
        }
        // The control bar from the keys: Tab onto it, the arrows and Enter while it holds the highlight.
        let walking = self.tv.dock_cursor.is_some() && matches!(key, "left" | "right" | "enter" | "space" | "escape" | "up" | "down");
        if (walking || key == "tab") && !m.control && !m.alt && self.dock_key(key, m.shift, window, cx) {
            return;
        }
        // List navigation, not in the binding store; designed for a remote's few buttons.
        match key {
            "up" | "down" if m.control => {
                self.move_list_channel(if key == "up" { -1 } else { 1 }, cx);
                return;
            }
            "up" | "down" if plain => {
                let delta = if key == "up" { -1 } else { 1 };
                if self.list_shown() {
                    if delta < 0 && self.selected_index() == Some(0) && self.enter_header(cx) {
                        return;
                    }
                    self.move_selection(delta, cx);
                } else {
                    self.step_channel(-delta, cx);
                }
                return;
            }
            "left" if plain => {
                if self.list_shown() {
                    self.hide_list(cx);
                } else if !self.shape.pip {
                    self.show_list(cx);
                }
                return;
            }
            "right" if plain => {
                self.dock_key("tab", false, window, cx);
                return;
            }
            "enter" if plain => {
                if self.tv.entry.active() {
                    self.commit_number(cx);
                } else if !self.list_shown() {
                    if !self.shape.pip {
                        self.show_list(cx);
                    }
                } else if let Some(row) = self.selected_row() {
                    let on_screen = self.tv.current.as_ref().is_some_and(|current| current.key == row.key);
                    if on_screen && !self.vod_on_screen() {
                        self.hide_list(cx);
                    } else {
                        self.invoke_row(row, cx);
                    }
                }
                return;
            }
            "backspace" if plain && self.tv.entry.active() => {
                if self.tv.entry.backspace() {
                    self.tv.entry_card = None;
                } else {
                    self.show_number_card();
                }
                cx.notify();
                return;
            }
            // Ctrl+K is the window's own: the search in the title bar.
            "k" if m.control && !m.alt && !m.shift => return,
            "f" if m.control => {
                if !self.tv.search_open {
                    self.toggle_search(window, cx);
                } else {
                    window.focus(&self.tv.search_focus);
                }
                return;
            }
            _ => {}
        }
        let Some(action) = self.tv.shortcuts.for_keystroke(keystroke) else { return };
        if event.is_held && !keys::repeats(action) {
            return;
        }
        if let Shortcut::SeekBack | Shortcut::SeekForward = action {
            self.seek_key(if action == Shortcut::SeekBack { -1 } else { 1 }, event.is_held, cx);
            return;
        }
        self.run_shortcut(action, window, cx);
    }

    /// The list stands beside the picture.
    fn list_beside(&self) -> bool {
        self.tv.sidebar_visible && !self.tv.was_fullscreen && !self.shape.pip && !self.vod_on_screen()
    }

    /// The list is on screen, beside the picture or over it.
    pub(super) fn list_shown(&self) -> bool {
        self.list_beside() || (self.tv.was_fullscreen && self.tv.overlay_list)
    }

    /// The list comes up with the channel on screen highlighted.
    fn show_list(&mut self, cx: &mut Context<Self>) {
        if !self.list_shown() {
            if !self.tv.was_fullscreen && self.vod_on_screen() {
                return;
            }
            self.toggle_sidebar(cx);
            if let Some(current) = self.tv.current.clone() {
                self.select_key(&current.key, true);
            }
        }
    }

    fn hide_list(&mut self, cx: &mut Context<Self>) {
        self.tv.header_cursor = None;
        if self.list_shown() {
            self.toggle_sidebar(cx);
        }
    }

    /// A remote button's action: arrows, OK and Back are sent as keys to whatever has focus; the rest run as
    /// shortcuts.
    pub(super) fn run_remote(&mut self, action: Shortcut, repeat: bool, window: &mut Window, cx: &mut Context<Self>) {
        let escape_backs = (0..2).any(|slot| self.tv.shortcuts.key_at(Shortcut::Back, slot) == 0x1B);
        let key = match action {
            Shortcut::Up => "up",
            Shortcut::Down => "down",
            Shortcut::Left => "left",
            Shortcut::Right => "right",
            Shortcut::Ok => "enter",
            Shortcut::Back if escape_backs || self.settings_open() => "escape",
            _ if self.settings_open() => return,
            Shortcut::SeekBack | Shortcut::SeekForward => {
                self.seek_key(if action == Shortcut::SeekBack { -1 } else { 1 }, repeat, cx);
                return;
            }
            _ => {
                self.run_shortcut(action, window, cx);
                return;
            }
        };
        let keystroke = gpui::Keystroke { modifiers: gpui::Modifiers::default(), key: key.into(), key_char: None };
        // After this update: the key goes through the window as a pressed one does.
        window.defer(cx, move |window, cx| {
            window.dispatch_event(gpui::PlatformInput::KeyDown(KeyDownEvent { keystroke, is_held: repeat }), cx);
        });
    }

    fn run_shortcut(&mut self, action: Shortcut, window: &mut Window, cx: &mut Context<Self>) {
        match action {
            Shortcut::Back => {
                self.go_back(window, cx);
            }
            Shortcut::ChannelUp => self.step_channel(1, cx),
            Shortcut::ChannelDown => self.step_channel(-1, cx),
            Shortcut::ChannelList => self.toggle_sidebar(cx),
            Shortcut::Info => self.show_banner(cx),
            Shortcut::QuickMenu => self.open_menu_at_bar(MenuKind::Tracks, window, cx),
            Shortcut::VolumeUp => self.set_volume(self.tv.settings.volume + 1, cx),
            Shortcut::VolumeDown => self.set_volume(self.tv.settings.volume - 1, cx),
            Shortcut::Mute => self.toggle_mute(cx),
            Shortcut::Pause => self.toggle_pause(cx),
            Shortcut::Favourite => self.toggle_favourite(cx),
            Shortcut::FullScreen => self.toggle_fullscreen(window, cx),
            Shortcut::NumberPad => self.open_menu_at_bar(MenuKind::NumberPad, window, cx),
            Shortcut::EditMenu => {
                if let Some(row) = self.selected_row() {
                    self.tv.menu_row = Some(row);
                    let at = gpui::point(gpui::px(48.), gpui::px(160.));
                    self.open_menu(MenuKind::Channel, at, cx);
                }
            }
            Shortcut::Digit(digit) => self.type_digit(digit as u32, cx),
            Shortcut::Guide => self.toggle_guide(cx),
            Shortcut::Settings => self.open_settings(cx),
            Shortcut::ChannelManager => self.toggle_manager(window, cx),
            Shortcut::Record => self.toggle_recording(cx),
            Shortcut::Teletext => self.toggle_teletext(cx),
            Shortcut::Frameless => self.toggle_frameless(window, cx),
            Shortcut::Pip => self.toggle_pip(window, cx),
            Shortcut::Rename | Shortcut::Remove => {
                if let Some(row) = self.selected_row() {
                    if action == Shortcut::Rename {
                        self.rename_list_channel(row, window, cx);
                    } else {
                        self.remove_list_channel(row, window, cx);
                    }
                }
            }
            Shortcut::SeekBack => self.seek_key(-1, false, cx),
            Shortcut::SeekForward => self.seek_key(1, false, cx),
            Shortcut::Up | Shortcut::Down | Shortcut::Left | Shortcut::Right | Shortcut::Ok => {}
        }
    }

    /// A bar menu from the keyboard opens over the bar's right side.
    fn open_menu_at_bar(&mut self, kind: MenuKind, window: &mut Window, cx: &mut Context<Self>) {
        let size = window.viewport_size();
        let at = gpui::point(size.width - gpui::px(60.), size.height - gpui::px(120.));
        self.open_menu(kind, at, cx);
    }

    /// Back, one step at a time; false when there was nothing to go back from.
    pub(super) fn go_back(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.tv.menu.is_some() {
            self.close_menu(cx);
        } else if self.tv.header_cursor.is_some() || (self.tv.dock_cursor.is_some() && self.tv.controls_visible) {
            self.tv.header_cursor = None;
            self.tv.dock_cursor = None;
        } else if self.tv.entry.active() {
            self.cancel_number(cx);
        } else if self.tv.was_fullscreen && self.tv.overlay_list {
            self.tv.overlay_list = false;
        } else if !self.tv.was_fullscreen && !self.shape.pip && self.tv.sidebar_visible {
            self.tv.sidebar_visible = false;
        } else if self.tv.controls_visible && !self.shape.pip && (self.tv.was_fullscreen || self.shape.frameless) {
            // The bar over the picture is a step of its own; picture in picture has nothing else, so Back leaves it.
            self.tv.controls_visible = false;
            self.tv.controls_serial += 1;
        } else if self.shape.pip {
            self.set_pip(false, window, cx);
        } else if self.shape.frameless {
            self.set_frameless(false, window, cx);
        } else if window.is_fullscreen() {
            window.toggle_fullscreen();
        } else if !self.tv.view.search.is_empty() {
            self.set_search(String::new(), cx);
        } else if self.vod_on_screen() {
            self.vod_back_to_catalogue(cx);
        } else {
            return false;
        }
        cx.notify();
        true
    }

    pub(super) fn toggle_fullscreen(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !window.is_fullscreen() && self.shape.bare() {
            // Full screen takes the framed window's place, so the window is framed again first.
            self.set_pip(false, window, cx);
            self.set_frameless(false, window, cx);
            tv::after(cx, std::time::Duration::from_millis(250), |_, cx| {
                cx.defer(|cx| {
                    super::shell::with_window(cx, |_, window, cx| {
                        if !window.is_fullscreen() {
                            window.toggle_fullscreen();
                        }
                        cx.notify();
                    })
                });
            });
            return;
        }
        window.toggle_fullscreen();
        cx.notify();
    }

    // --- channel numbers ---

    fn type_digit(&mut self, digit: u32, cx: &mut Context<Self>) {
        let highest = self.highest_number();
        if highest <= 0 {
            return;
        }
        match self.tv.entry.type_digit(digit, highest) {
            Typed::Ignored => {}
            Typed::Shown => {
                self.show_number_card();
                if !self.tv.entry.pad_open {
                    self.tv.entry_serial += 1;
                    let serial = self.tv.entry_serial;
                    tv::after(cx, number_entry::WAIT, move |app, cx| {
                        if app.tv.entry_serial == serial && app.tv.entry.active() {
                            app.commit_number(cx);
                        }
                    });
                }
            }
            Typed::Commit => self.commit_number(cx),
        }
        cx.notify();
    }

    fn show_number_card(&mut self) {
        let highest = self.highest_number();
        let (digits, rest) = number_entry::slots(self.tv.entry.typed(), number_entry::longest(highest));
        let name = self.tv.entry.value().and_then(|n| self.row_by_number(n)).map(|r| r.name).unwrap_or_default();
        // The pad shows the number itself; the card is for the keys.
        if self.tv.entry.pad_open {
            self.tv.entry_card = None;
        } else {
            self.tv.entry_card = Some(EntryCard { digits, rest, name });
        }
    }

    fn commit_number(&mut self, cx: &mut Context<Self>) {
        let pad = self.tv.entry.pad_open;
        let Some(number) = self.tv.entry.take() else { return };
        self.tv.entry_serial += 1;
        let serial = self.tv.entry_serial;
        let (digits, _) = number_entry::slots(&number.to_string(), 0);
        let stay = match self.row_by_number(number) {
            Some(row) => {
                self.tv.entry_card = (!pad).then(|| EntryCard { digits, rest: String::new(), name: row.name.clone() });
                self.select_key(&row.key, true);
                self.open_channel(row, "number", cx);
                number_entry::DONE_STAY
            }
            None => {
                self.tv.entry_card =
                    Some(EntryCard { digits, rest: String::new(), name: t("No channel with this number").into() });
                number_entry::MISS_STAY
            }
        };
        if pad {
            self.close_menu(cx);
        }
        tv::after(cx, stay, move |app, cx| {
            if app.tv.entry_serial == serial {
                app.tv.entry_card = None;
                cx.notify();
            }
        });
        cx.notify();
    }

    fn cancel_number(&mut self, cx: &mut Context<Self>) {
        self.tv.entry.clear();
        self.tv.entry_serial += 1;
        self.tv.entry_card = None;
        cx.notify();
    }

    pub(super) fn pad_key(&mut self, key: PadKey, cx: &mut Context<Self>) {
        match key {
            PadKey::Digit(digit) => self.type_digit(digit, cx),
            PadKey::Clear => self.tv.entry.clear(),
            PadKey::Back => {
                self.tv.entry.backspace();
            }
            PadKey::Cancel => self.close_menu(cx),
            PadKey::Go => self.commit_number(cx),
        }
        cx.notify();
    }
}
