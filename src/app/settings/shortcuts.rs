//! Shortcuts page: actions of every key and remote button, and rebinding. Pick a device, then click a binding
//! and press the new key or button; input is captured until then or Cancel, so Esc, Enter and arrows can be
//! bound too.

use std::collections::{BTreeMap, HashMap};

use alptra_engine::catalog::input_bindings::{InputBindingStore, InputCode, InputDevice};
use gpui::{div, prelude::*, px, AnyElement, Context, SharedString, Window};
use serde_json::{json, Map, Value};

use super::widgets::{self, ComboItem, Severity};
use super::SettingsView;
use crate::app::keys::{self, Shortcut, ALT, CTRL, MODIFIER_MASK, SHIFT};
use crate::app::AlptraApp;
use crate::i18n::{f, t};
use crate::theme::Palette;

pub const KEYBOARD: &str = "keyboard";
const KEY_SLOTS: usize = 2;
const GESTURES: [&str; 4] = ["Single press", "Double press", "Triple press", "Hold"];
const NUMBERS: [&str; 10] =
    ["Number 0", "Number 1", "Number 2", "Number 3", "Number 4", "Number 5", "Number 6", "Number 7", "Number 8", "Number 9"];

#[derive(Default)]
pub struct ShortcutsState {
    map: Option<Bindings>,
    device: Option<String>,
    capture: Option<(Shortcut, usize)>,
    adding_remote: bool,
    notice: Option<String>,
}

/// An action's name on the page.
fn label_of(action: Shortcut) -> &'static str {
    match action {
        Shortcut::Up => "Up",
        Shortcut::Down => "Down",
        Shortcut::Left => "Left",
        Shortcut::Right => "Right",
        Shortcut::Ok => "OK",
        Shortcut::Back => "Back",
        Shortcut::ChannelUp => "Next channel",
        Shortcut::ChannelDown => "Previous channel",
        Shortcut::ChannelList => "Channel list",
        Shortcut::Guide => "Guide",
        Shortcut::ChannelManager => "Channel manager",
        Shortcut::Info => "Info",
        Shortcut::QuickMenu => "Quick menu",
        Shortcut::VolumeUp => "Volume +",
        Shortcut::VolumeDown => "Volume -",
        Shortcut::Mute => "Mute",
        Shortcut::Pause => "Pause",
        Shortcut::Teletext => "Teletext",
        Shortcut::Record => "Record",
        Shortcut::Favourite => "Favourite",
        Shortcut::FullScreen => "Full screen",
        Shortcut::Frameless => "Frameless window",
        Shortcut::Pip => "Picture in picture",
        Shortcut::Settings => "Settings",
        Shortcut::EditMenu => "Edit channel",
        Shortcut::Rename => "Rename channel",
        Shortcut::Remove => "Remove channel",
        Shortcut::NumberPad => "Channel number pad",
        Shortcut::SeekBack => "10 seconds back",
        Shortcut::SeekForward => "10 seconds on",
        Shortcut::Digit(d) => NUMBERS[usize::from(d.min(9))],
    }
}

/// The action's number in the native application's `input_map`; -1 where it has no such action.
fn native_of(action: Shortcut) -> i32 {
    match action {
        Shortcut::Up => 0,
        Shortcut::Down => 1,
        Shortcut::Left => 2,
        Shortcut::Right => 3,
        Shortcut::Ok => 4,
        Shortcut::Back => 5,
        Shortcut::ChannelList => 6,
        Shortcut::Settings => 7,
        Shortcut::Info => 8,
        Shortcut::VolumeUp => 9,
        Shortcut::VolumeDown => 10,
        Shortcut::Mute => 11,
        Shortcut::QuickMenu => 12,
        _ => -1,
    }
}

fn info_of(action: Shortcut) -> &'static keys::ShortcutInfo {
    keys::ALL.iter().find(|info| info.action == action).expect("every shortcut is listed")
}

fn default_keys(action: Shortcut) -> Vec<u32> {
    let mut slots = vec![0; KEY_SLOTS];
    for (slot, key) in slots.iter_mut().zip(info_of(action).defaults) {
        *slot = *key;
    }
    slots
}

/// A key's name as the user reads it.
pub fn key_name(combo: u32) -> String {
    if combo == 0 {
        return "—".to_owned();
    }
    let mut prefix = String::new();
    if combo & CTRL != 0 {
        prefix += "Ctrl+";
    }
    if combo & SHIFT != 0 {
        prefix += "Shift+";
    }
    if combo & ALT != 0 {
        prefix += "Alt+";
    }
    let vk = combo & !MODIFIER_MASK;
    let name = match vk {
        0x26 => t("Up arrow").to_owned(),
        0x28 => t("Down arrow").to_owned(),
        0x25 => t("Left arrow").to_owned(),
        0x27 => t("Right arrow").to_owned(),
        0x0D => "Enter".to_owned(),
        0x1B => "Esc".to_owned(),
        0x20 => t("Space").to_owned(),
        0x08 => "Backspace".to_owned(),
        0x09 => "Tab".to_owned(),
        0x2E => "Delete".to_owned(),
        0x2D => "Insert".to_owned(),
        0x24 => "Home".to_owned(),
        0x23 => "End".to_owned(),
        0x21 => "Page Up".to_owned(),
        0x22 => "Page Down".to_owned(),
        0x6B => "Num +".to_owned(),
        0x6D => "Num -".to_owned(),
        0x6A => "Num *".to_owned(),
        0x6F => "Num /".to_owned(),
        0xBB => "+".to_owned(),
        0xBD => "-".to_owned(),
        0x5D => t("Menu key").to_owned(),
        0xB3 => t("Play/Pause").to_owned(),
        0xB2 => t("Stop").to_owned(),
        0xB0 => t("Next track").to_owned(),
        0xB1 => t("Previous track").to_owned(),
        0xAD => t("Mute").to_owned(),
        0xAE => t("Volume -").to_owned(),
        0xAF => t("Volume +").to_owned(),
        0xA6..=0xAC => t("Browser key").to_owned(),
        0x70..=0x87 => format!("F{}", vk - 0x70 + 1),
        0x60..=0x69 => format!("Num {}", vk - 0x60),
        0x30..=0x39 | 0x41..=0x5A => char::from_u32(vk).map(String::from).unwrap_or_default(),
        _ => format!("0x{vk:02X}"),
    };
    prefix + &name
}

/// Virtual key a pressed key is bound as; symbols present on both blocks map to the main block.
fn captured_key(key: &str) -> Option<u32> {
    keys::virtual_keys(key).last().copied()
}

/// Bindings being edited: keyboard, each remote, and added remotes. Changes are made here and written by the
/// page.
pub struct Bindings {
    keys: HashMap<Shortcut, Vec<u32>>,
    remote: HashMap<String, HashMap<Shortcut, InputCode>>,
    devices: Vec<InputDevice>,
    drafts: HashMap<(String, Shortcut), i32>,
}

fn parse(json: &str) -> Map<String, Value> {
    match serde_json::from_str::<Value>(json) {
        Ok(Value::Object(root)) => root,
        _ => Map::new(),
    }
}

impl Bindings {
    /// Defaults overlaid with stored bindings: the app's own JSON and each remote's native codes.
    pub fn from_store(json: &str, devices: Vec<InputDevice>, natives: &HashMap<String, BTreeMap<i32, InputCode>>) -> Self {
        let root = parse(json);
        let mut keys: HashMap<Shortcut, Vec<u32>> = keys::ALL.iter().map(|info| (info.action, default_keys(info.action))).collect();
        if let Some(Value::Object(keyboard)) = root.get("keyboard") {
            for info in keys::ALL {
                if let Some(Value::Array(stored)) = keyboard.get(info.id) {
                    let slots = stored.iter().take(KEY_SLOTS).map(|k| k.as_i64().unwrap_or(0) as u32).collect();
                    keys.insert(info.action, slots);
                }
            }
        }
        let mut remote = HashMap::new();
        for device in &devices {
            let mut codes = HashMap::new();
            let native = natives.get(&device.id);
            for info in keys::ALL.iter().filter(|i| native_of(i.action) >= 0) {
                if let Some(code) = native.and_then(|n| n.get(&native_of(info.action))) {
                    codes.insert(info.action, *code);
                }
            }
            if let Some(Value::Object(own)) = root.get("remote").and_then(|r| r.get(&device.id)) {
                for info in keys::ALL.iter().filter(|i| native_of(i.action) < 0) {
                    let Some(Value::Object(entry)) = own.get(info.id) else { continue };
                    let Some(c) = entry.get("c").and_then(Value::as_i64) else { continue };
                    let gesture = entry.get("g").and_then(Value::as_i64).unwrap_or(0) as i32;
                    codes.insert(info.action, InputCode { code: c as u32, gesture });
                }
            }
            remote.insert(device.id.clone(), codes);
        }
        Self { keys, remote, devices, drafts: HashMap::new() }
    }

    /// Reads the binding store; blocking.
    pub(in crate::app) fn load() -> anyhow::Result<Self> {
        let store = InputBindingStore::open(None)?;
        let devices = store.devices()?;
        let mut natives = HashMap::new();
        for device in &devices {
            natives.insert(device.id.clone(), store.native_codes(&device.id)?);
        }
        let map = Self::from_store(&store.app_bindings_json()?, devices, &natives);
        let described: Vec<String> = map
            .devices
            .iter()
            .map(|d| {
                let codes = map.remote.get(&d.id);
                let count = codes.map_or(0, HashMap::len);
                let by_gesture = codes.map_or(0, |c| c.values().filter(|c| c.gesture != 0).count());
                format!("{} '{}' {count} codes ({by_gesture} by gesture)", d.id, d.name)
            })
            .collect();
        log::info!("shortcuts: {}", if described.is_empty() { "no remotes".to_owned() } else { described.join(", ") });
        Ok(map)
    }

    pub fn key_at(&self, action: Shortcut, slot: usize) -> u32 {
        self.keys.get(&action).and_then(|keys| keys.get(slot)).copied().unwrap_or(0)
    }

    /// Binds a key; returns the action it was taken from, if any.
    pub fn set_key(&mut self, action: Shortcut, slot: usize, combo: u32) -> Option<Shortcut> {
        let mut taken = None;
        if combo != 0 {
            for info in keys::ALL {
                let Some(keys) = self.keys.get_mut(&info.action) else { continue };
                for (i, key) in keys.iter_mut().enumerate() {
                    if *key == combo && !(info.action == action && i == slot) {
                        *key = 0;
                        if taken.is_none() && info.action != action {
                            taken = Some(info.action);
                        }
                    }
                }
            }
        }
        let mine = self.keys.entry(action).or_insert_with(|| vec![0; KEY_SLOTS]);
        if mine.len() < KEY_SLOTS {
            mine.resize(KEY_SLOTS, 0);
        }
        mine[slot] = combo;
        taken
    }

    pub fn reset_keyboard(&mut self) {
        self.keys = keys::ALL.iter().map(|info| (info.action, default_keys(info.action))).collect();
    }

    pub fn remote_at(&self, device: &str, action: Shortcut) -> InputCode {
        self.remote.get(device).and_then(|codes| codes.get(&action)).copied().unwrap_or(InputCode { code: 0, gesture: 0 })
    }

    /// Teaches (or with code 0 forgets) a remote button: returns the action it was taken from, if any, and the
    /// native rows to write (native action and code, 0 to forget).
    pub fn set_remote(&mut self, device: &str, action: Shortcut, code: InputCode) -> (Option<Shortcut>, Vec<(i32, InputCode)>) {
        let codes = self.remote.entry(device.to_owned()).or_default();
        let mut taken = None;
        let mut changed = vec![action];
        if code.code != 0 {
            for info in keys::ALL {
                if info.action != action && codes.get(&info.action) == Some(&code) {
                    codes.remove(&info.action);
                    changed.push(info.action);
                    taken = taken.or(Some(info.action));
                }
            }
        }
        if code.code == 0 {
            codes.remove(&action);
        } else {
            codes.insert(action, code);
        }
        let native = changed
            .into_iter()
            .filter(|each| native_of(*each) >= 0)
            .map(|each| (native_of(each), codes.get(&each).copied().unwrap_or(InputCode { code: 0, gesture: 0 })))
            .collect();
        (taken, native)
    }

    /// Gesture shown for a row: the bound one, or the one picked before teaching.
    pub fn gesture_at(&self, device: &str, action: Shortcut) -> i32 {
        let code = self.remote_at(device, action);
        if code.code != 0 {
            return code.gesture;
        }
        self.drafts.get(&(device.to_owned(), action)).copied().unwrap_or(0)
    }

    /// Each remote's codes with their gestures and actions, for lookup.
    pub fn remote_codes(&self) -> HashMap<(String, u32), Vec<(i32, Shortcut)>> {
        let mut bound: HashMap<(String, u32), Vec<(i32, Shortcut)>> = HashMap::new();
        for (device, codes) in &self.remote {
            for (action, code) in codes.iter().filter(|(_, c)| c.code != 0) {
                bound.entry((device.clone(), code.code)).or_default().push((code.gesture, *action));
            }
        }
        bound
    }

    pub fn is_known_device(&self, id: &str) -> bool {
        self.devices.iter().any(|d| d.id == id)
    }

    pub fn remove_device(&mut self, id: &str) {
        self.devices.retain(|d| d.id != id);
        self.remote.remove(id);
    }

    /// The app's own bindings as stored: keys differing from defaults (none when `keyboard_defaults`), and
    /// remote codes for actions the native application lacks.
    pub fn app_json(&self, keyboard_defaults: bool) -> String {
        let mut keyboard = Map::new();
        if !keyboard_defaults {
            for info in keys::ALL {
                let Some(keys) = self.keys.get(&info.action) else { continue };
                if *keys != default_keys(info.action) {
                    keyboard.insert(info.id.to_owned(), Value::from(keys.iter().map(|k| i64::from(*k)).collect::<Vec<_>>()));
                }
            }
        }
        let mut remote = Map::new();
        let mut ids: Vec<&String> = self.devices.iter().map(|d| &d.id).collect();
        ids.extend(self.remote.keys().filter(|id| !self.is_known_device(id)));
        for id in ids {
            let Some(codes) = self.remote.get(id) else { continue };
            let mut own = Map::new();
            for info in keys::ALL.iter().filter(|i| native_of(i.action) < 0) {
                if let Some(code) = codes.get(&info.action) {
                    own.insert(info.id.to_owned(), json!({ "c": i64::from(code.code), "g": code.gesture }));
                }
            }
            if !own.is_empty() {
                remote.insert(id.clone(), Value::Object(own));
            }
        }
        json!({ "keyboard": keyboard, "remote": remote }).to_string()
    }
}

impl AlptraApp {
    /// Bindings changed on the page: the window's keys follow immediately.
    pub(in crate::app) fn shortcuts_changed(&mut self, json: String, cx: &mut Context<Self>) {
        self.tv.shortcuts = keys::ShortcutMap::from_json(&json);
        self.reload_remote_bindings(cx);
        cx.notify();
    }
}

impl SettingsView {
    pub(super) fn enter_shortcuts(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        self.work(cx, Bindings::load, |view, loaded, cx| {
            match loaded {
                Ok(map) => view.shortcuts.map = Some(map),
                Err(e) => log::info!("shortcuts: bindings not read: {e}"),
            }
            cx.notify();
        });
    }

    pub(super) fn leave_shortcuts(&mut self, _: &mut Context<Self>) {
        self.shortcuts.capture = None;
        self.shortcuts.adding_remote = false;
        self.shortcuts.notice = None;
    }

    fn device(&self) -> String {
        self.shortcuts.device.clone().unwrap_or_else(|| KEYBOARD.to_owned())
    }

    fn stop_capture(&mut self) {
        self.shortcuts.capture = None;
        self.shortcuts.adding_remote = false;
    }

    /// Writes the app's own bindings after every change and passes them to the window.
    fn save_bindings(&mut self, keyboard_defaults: bool, cx: &mut Context<Self>) {
        let Some(map) = self.shortcuts.map.as_ref() else { return };
        let json = map.app_json(keyboard_defaults);
        let stored = json.clone();
        self.write(move || InputBindingStore::open(None)?.set_app_bindings_json(&stored), "saving the shortcuts");
        self.tell_host(cx, move |app, cx| app.shortcuts_changed(json, cx));
    }

    fn noticed(&mut self, taken: Option<Shortcut>) {
        if let Some(from) = taken {
            self.shortcuts.notice = Some(f("Taken from {0}", &[&t(label_of(from))]));
        }
    }

    fn set_remote_code(&mut self, device: String, action: Shortcut, code: InputCode, cx: &mut Context<Self>) -> Option<Shortcut> {
        let map = self.shortcuts.map.as_mut()?;
        let (taken, native) = map.set_remote(&device, action, code);
        self.write(
            move || {
                let store = InputBindingStore::open(None)?;
                for (action, code) in native {
                    store.set_native_code(&device, action, code)?;
                }
                Ok(())
            },
            "saving a remote code",
        );
        self.save_bindings(false, cx);
        taken
    }

    /// A remote report, seen before the window acts on it: true when the page consumed it, to add the remote or
    /// teach the button being captured.
    pub(in crate::app) fn remote_claim(&mut self, device: &str, code: u32, cx: &mut Context<Self>) -> bool {
        if self.dialog.is_some() || self.shortcuts.map.is_none() {
            return false;
        }
        if self.shortcuts.adding_remote {
            let name = crate::app::remote_input::connected().remove(device).unwrap_or_default();
            if let Some(map) = self.shortcuts.map.as_mut() {
                if !map.is_known_device(device) {
                    map.devices.push(InputDevice { id: device.to_owned(), name: name.clone() });
                    map.remote.entry(device.to_owned()).or_default();
                    let (id, stored) = (device.to_owned(), name);
                    self.write(move || InputBindingStore::open(None)?.add_device(&id, &stored), "adding a remote");
                }
            }
            log::info!("shortcuts: remote {device} added");
            self.shortcuts.device = Some(device.to_owned());
            self.shortcuts.notice = None;
            self.stop_capture();
            cx.notify();
            return true;
        }
        let Some((action, _)) = self.shortcuts.capture else { return false };
        let chosen = self.device();
        if chosen == KEYBOARD {
            return false;
        }
        if chosen != device {
            // Another remote: neither taught nor passed through while capturing.
            return true;
        }
        let gesture = self.shortcuts.map.as_ref().map_or(0, |map| map.gesture_at(&chosen, action));
        let taken = self.set_remote_code(chosen, action, InputCode { code, gesture }, cx);
        self.noticed(taken);
        self.stop_capture();
        cx.notify();
        true
    }

    /// Keys handled first while a binding waits for one.
    pub(super) fn shortcut_key(&mut self, event: &gpui::KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.dialog.is_some() || self.shortcuts.map.is_none() {
            return false;
        }
        let keystroke = &event.keystroke;
        if self.shortcuts.adding_remote {
            // The keyboard cannot be added as a remote; Esc cancels.
            if keystroke.key == "escape" {
                self.stop_capture();
                cx.notify();
            }
            return true;
        }
        let Some((action, slot)) = self.shortcuts.capture else { return false };
        if self.device() != KEYBOARD {
            return true;
        }
        let Some(vk) = captured_key(&keystroke.key) else { return true };
        let m = &keystroke.modifiers;
        let combo = vk | if m.control { CTRL } else { 0 } | if m.shift { SHIFT } else { 0 } | if m.alt { ALT } else { 0 };
        let taken = self.shortcuts.map.as_mut().and_then(|map| map.set_key(action, slot, combo));
        self.save_bindings(false, cx);
        self.noticed(taken);
        self.stop_capture();
        cx.notify();
        true
    }

    pub(super) fn render_shortcuts(&mut self, palette: &Palette, _: &mut Window, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let Some(map) = self.shortcuts.map.as_ref() else { return Vec::new() };
        let mut device = self.device();
        if device != KEYBOARD && !map.is_known_device(&device) {
            device = KEYBOARD.to_owned();
            self.shortcuts.device = None;
        }
        let keyboard = device == KEYBOARD;
        let mut out = widgets::Cards::new(palette);
        out.push(self.device_row(&device, palette, cx));

        let note = if keyboard {
            t("Click a key to change it, then press the new one. Esc, Enter and the arrows can be bound too; Cancel stops listening.").to_owned()
        } else {
            format!(
                "{} {}",
                t("Buttons taught here also work in Alptra DTV, the native application, and those taught there work here."),
                t("A button can drive several actions by how it is pressed; such a button answers after a short wait.")
            )
        };
        out.push(widgets::note(note, palette));

        if self.shortcuts.adding_remote {
            out.push(self.listening(palette, cx));
        }
        if let Some(notice) = self.shortcuts.notice.clone() {
            out.push(widgets::info_bar(Severity::Informational, None, notice, palette).into_any_element());
        }
        for (index, info) in keys::ALL.iter().enumerate() {
            out.row(self.shortcut_row(index, info.action, &device, palette, cx));
        }

        let footer = if keyboard {
            widgets::button("shortcuts-reset", t("Reset to defaults"), true, palette, cx, |view, _, cx| {
                view.stop_capture();
                view.shortcuts.notice = None;
                if let Some(map) = view.shortcuts.map.as_mut() {
                    map.reset_keyboard();
                }
                view.save_bindings(true, cx);
                cx.notify();
            })
        } else {
            widgets::button("shortcuts-forget", t("Forget this remote"), true, palette, cx, move |view, _, cx| {
                view.forget_remote(cx)
            })
        };
        out.push(div().mt(px(4.)).flex().gap(px(8.)).child(footer));
        out.finish()
    }

    /// The keyboard, each added remote, and an add button, as pills.
    fn device_row(&mut self, chosen: &str, palette: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let Some(map) = self.shortcuts.map.as_ref() else { return div().into_any_element() };
        let connected = crate::app::remote_input::connected();
        let mut pills: Vec<(String, String)> = vec![(KEYBOARD.to_owned(), t("Keyboard").to_owned())];
        for device in &map.devices {
            let name = if device.name.is_empty() { device.id.clone() } else { device.name.clone() };
            let state = if connected.contains_key(&device.id) { t("Connected now") } else { t("Not connected") };
            pills.push((device.id.clone(), format!("{name} · {state}")));
        }
        let mut row = div().mb(px(10.)).flex().flex_wrap().gap(px(6.));
        for (index, (id, text)) in pills.into_iter().enumerate() {
            let selected = id == chosen;
            let choose = move |view: &mut SettingsView, _: &mut Window, cx: &mut Context<SettingsView>| {
                view.stop_capture();
                view.shortcuts.notice = None;
                log::info!("shortcuts: device {id} selected in place");
                view.shortcuts.device = (id != KEYBOARD).then(|| id.clone());
                cx.notify();
            };
            let pill_id = SharedString::from(format!("shortcut-device-{index}"));
            let pill = crate::app::ui::filter_chip(pill_id, text, selected, palette)
                .h(px(30.))
                .px(px(14.))
                .on_click(cx.listener(move |view, _, window, cx| {
                    cx.stop_propagation();
                    choose(view, window, cx)
                }));
            row = row.child(pill);
        }
        let add = widgets::button("shortcut-add-remote", format!("＋ {}", t("Add remote")), true, palette, cx, |view, _, cx| {
            view.stop_capture();
            view.shortcuts.notice = None;
            view.shortcuts.adding_remote = true;
            cx.notify();
        });
        row.child(add.rounded_full().h(px(30.))).into_any_element()
    }

    fn listening(&mut self, palette: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let cancel = widgets::button("shortcut-listen-cancel", t("Cancel"), true, palette, cx, |view, _, cx| {
            view.stop_capture();
            cx.notify();
        });
        widgets::panel(palette)
            .mb(px(8.))
            .px(px(18.))
            .py(px(14.))
            .bg(crate::app::glass::lit(palette))
            .border_1()
            .border_color(crate::app::glass::lit_edge(palette))
            .flex()
            .items_center()
            .gap(px(16.))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .items_center()
                    .gap(px(12.))
                    .child(widgets::progress_ring("shortcut-listen-ring", palette))
                    .child(div().text_size(px(14.)).child(t(
                        "Press any button on the remote you want to add. Remotes are told apart by their USB identity.",
                    ))),
            )
            .child(cancel)
            .into_any_element()
    }

    fn shortcut_row(&mut self, index: usize, action: Shortcut, device: &str, palette: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let Some(map) = self.shortcuts.map.as_ref() else { return div().into_any_element() };
        let keyboard = device == KEYBOARD;
        let capture = self.shortcuts.capture.filter(|(a, _)| *a == action);
        let mut editor = div().flex().items_center().gap(px(8.));
        let chip_texts: Vec<(usize, String)> = if keyboard {
            (0..KEY_SLOTS).map(|slot| (slot, key_name(map.key_at(action, slot)))).collect()
        } else {
            let code = map.remote_at(device, action).code;
            vec![(0, if code == 0 { t("Not taught").to_owned() } else { format!("{code:08X}") })]
        };
        if !keyboard {
            let gestures = GESTURES.map(|g| ComboItem::new(t(g))).to_vec();
            let chosen = usize::try_from(map.gesture_at(device, action)).ok();
            let owner = device.to_owned();
            editor = editor.child(widgets::combo(self, SharedString::from(format!("shortcut-gesture-{index}")), gestures, chosen, 150., true, palette, cx, move |view, choice, _, cx| {
                view.set_gesture(owner.clone(), action, choice as i32, cx)
            }));
        }
        for (slot, text) in chip_texts {
            let listening = capture.is_some_and(|(_, s)| s == slot);
            let id = SharedString::from(format!("shortcut-chip-{index}-{slot}"));
            let shown = if !listening {
                text
            } else if keyboard {
                t("Press a key…").to_owned()
            } else {
                t("Press the button on the remote…").to_owned()
            };
            let listen = move |view: &mut SettingsView, _: &mut Window, cx: &mut Context<SettingsView>| {
                view.shortcuts.adding_remote = false;
                view.shortcuts.notice = None;
                view.shortcuts.capture = Some((action, slot));
                cx.notify();
            };
            let chip = if listening {
                widgets::accent_button(id, shown, true, palette, cx, listen)
            } else {
                widgets::button(id, shown, true, palette, cx, listen)
            };
            editor = editor.child(chip.min_w(px(120.)));
        }
        if let Some((_, slot)) = capture {
            let owner = device.to_owned();
            editor = editor
                .child(widgets::button(SharedString::from(format!("shortcut-clear-{index}")), t("Clear"), true, palette, cx, move |view, _, cx| {
                    if owner == KEYBOARD {
                        if let Some(map) = view.shortcuts.map.as_mut() {
                            map.set_key(action, slot, 0);
                        }
                        view.save_bindings(false, cx);
                    } else {
                        view.set_remote_code(owner.clone(), action, InputCode { code: 0, gesture: 0 }, cx);
                    }
                    view.stop_capture();
                    cx.notify();
                }))
                .child(widgets::button(SharedString::from(format!("shortcut-cancel-{index}")), t("Cancel"), true, palette, cx, |view, _, cx| {
                    view.stop_capture();
                    cx.notify();
                }));
        }
        widgets::item(div().text_size(px(14.)).child(t(label_of(action))), editor).min_h(px(52.)).py(px(10.)).into_any_element()
    }

    /// The press type can be chosen before or after the button is taught.
    fn set_gesture(&mut self, device: String, action: Shortcut, gesture: i32, cx: &mut Context<Self>) {
        let Some(map) = self.shortcuts.map.as_mut() else { return };
        let code = map.remote_at(&device, action);
        map.drafts.insert((device.clone(), action), gesture);
        if code.code != 0 {
            self.set_remote_code(device, action, InputCode { gesture, ..code }, cx);
        }
        cx.notify();
    }

    fn forget_remote(&mut self, cx: &mut Context<Self>) {
        let removed = self.device();
        self.stop_capture();
        self.shortcuts.notice = None;
        if let Some(map) = self.shortcuts.map.as_mut() {
            map.remove_device(&removed);
        }
        let id = removed.clone();
        self.write(move || InputBindingStore::open(None)?.remove_device(&id), "forgetting a remote");
        self.save_bindings(false, cx);
        self.shortcuts.device = None;
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn device(id: &str) -> InputDevice {
        InputDevice { id: id.into(), name: format!("Remote {id}") }
    }

    #[test]
    fn untouched_bindings_store_an_empty_keyboard() {
        let map = Bindings::from_store("", Vec::new(), &HashMap::new());
        assert_eq!(map.key_at(Shortcut::Guide, 0), 'G' as u32);
        assert_eq!(map.app_json(false), r#"{"keyboard":{},"remote":{}}"#);
    }

    #[test]
    fn a_key_is_taken_from_the_action_that_had_it() {
        let mut map = Bindings::from_store("", Vec::new(), &HashMap::new());
        assert_eq!(map.set_key(Shortcut::Guide, 1, 'M' as u32), Some(Shortcut::Mute));
        assert_eq!(map.key_at(Shortcut::Mute, 0), 0);
        assert_eq!(map.key_at(Shortcut::Guide, 1), 'M' as u32);
        // Moved within one action: no message.
        assert_eq!(map.set_key(Shortcut::Guide, 0, 'M' as u32), None);
        assert_eq!(map.key_at(Shortcut::Guide, 1), 0);
        let stored: Value = serde_json::from_str(&map.app_json(false)).unwrap();
        assert_eq!(stored["keyboard"]["guide"], json!([77, 0]));
        assert_eq!(stored["keyboard"]["mute"], json!([0, 0]));
        assert_eq!(map.app_json(true), r#"{"keyboard":{},"remote":{}}"#);
        map.reset_keyboard();
        assert_eq!(map.key_at(Shortcut::Mute, 0), 'M' as u32);
    }

    #[test]
    fn stored_keys_and_remote_codes_are_read() {
        let json = r#"{"keyboard":{"guide":[72]},"remote":{"hid:1":{"guide":{"c":4294967295,"g":2}}}}"#;
        let natives = HashMap::from([("hid:1".to_owned(), BTreeMap::from([(8, InputCode { code: 0x10, gesture: 0 })]))]);
        let map = Bindings::from_store(json, vec![device("hid:1")], &natives);
        assert_eq!(map.key_at(Shortcut::Guide, 0), 'H' as u32);
        assert_eq!(map.key_at(Shortcut::Guide, 1), 0);
        assert_eq!(map.remote_at("hid:1", Shortcut::Guide), InputCode { code: u32::MAX, gesture: 2 });
        assert_eq!(map.remote_at("hid:1", Shortcut::Info), InputCode { code: 0x10, gesture: 0 });
        // A short stored list differs from the defaults and is written back as is.
        let stored: Value = serde_json::from_str(&map.app_json(false)).unwrap();
        assert_eq!(stored["keyboard"]["guide"], json!([72]));
        assert_eq!(stored["remote"]["hid:1"]["guide"], json!({ "c": 4294967295u32, "g": 2 }));
        assert!(stored["remote"]["hid:1"].get("info").is_none());
    }

    #[test]
    fn a_remote_code_moves_and_native_rows_follow() {
        let mut map = Bindings::from_store("", vec![device("hid:1")], &HashMap::new());
        let code = InputCode { code: 0x42, gesture: 0 };
        let (taken, native) = map.set_remote("hid:1", Shortcut::Info, code);
        assert_eq!(taken, None);
        assert_eq!(native, vec![(8, code)]);
        let (taken, native) = map.set_remote("hid:1", Shortcut::Guide, code);
        assert_eq!(taken, Some(Shortcut::Info));
        assert_eq!(native, vec![(8, InputCode { code: 0, gesture: 0 })]);
        assert_eq!(map.gesture_at("hid:1", Shortcut::Mute), 0);
        map.drafts.insert(("hid:1".into(), Shortcut::Mute), 3);
        assert_eq!(map.gesture_at("hid:1", Shortcut::Mute), 3);
        map.remove_device("hid:1");
        assert!(!map.is_known_device("hid:1"));
        assert_eq!(map.app_json(false), r#"{"keyboard":{},"remote":{}}"#);
    }

    #[test]
    fn keys_are_named_as_on_the_page() {
        assert_eq!(key_name(0), "—");
        assert_eq!(key_name(CTRL | 'B' as u32), "Ctrl+B");
        assert_eq!(key_name(0x21), "Page Up");
        assert_eq!(key_name(SHIFT | 0x7A), "Shift+F11");
        assert_eq!(key_name(0x65), "Num 5");
        assert_eq!(captured_key("+"), Some(0xBB));
        assert_eq!(captured_key("pagedown"), Some(0x22));
        assert_eq!(captured_key("shift"), None);
    }
}
