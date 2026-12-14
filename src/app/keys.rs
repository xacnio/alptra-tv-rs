//! Keyboard shortcuts: defaults, user bindings from the binding store, and GPUI keys mapped to virtual-key codes.

use std::collections::HashMap;

use alptra_engine::catalog::input_bindings::InputBindingStore;
use gpui::Keystroke;
use serde_json::Value;

pub const CTRL: u32 = 0x0001_0000;
pub const SHIFT: u32 = 0x0002_0000;
pub const ALT: u32 = 0x0004_0000;
pub const MODIFIER_MASK: u32 = 0x0007_0000;
const KEY_SLOTS: usize = 2;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Shortcut {
    Up,
    Down,
    Left,
    Right,
    Ok,
    Back,
    ChannelList,
    Settings,
    Info,
    VolumeUp,
    VolumeDown,
    Mute,
    QuickMenu,
    ChannelUp,
    ChannelDown,
    Guide,
    Record,
    Favourite,
    Pause,
    FullScreen,
    Frameless,
    Pip,
    EditMenu,
    Rename,
    Remove,
    Teletext,
    ChannelManager,
    Digit(u8),
    NumberPad,
    SeekBack,
    SeekForward,
}

pub struct ShortcutInfo {
    pub action: Shortcut,
    pub id: &'static str,
    /// Taken from the keyboard by the window; the others are the list's own navigation.
    pub on_keyboard: bool,
    pub defaults: &'static [u32],
}

const fn info(action: Shortcut, id: &'static str, on_keyboard: bool, defaults: &'static [u32]) -> ShortcutInfo {
    ShortcutInfo { action, id, on_keyboard, defaults }
}

const fn key(c: char) -> u32 {
    c as u32
}

pub const ALL: &[ShortcutInfo] = &[
    info(Shortcut::Up, "up", false, &[0x26]),
    info(Shortcut::Down, "down", false, &[0x28]),
    info(Shortcut::Left, "left", false, &[0x25]),
    info(Shortcut::Right, "right", false, &[0x27]),
    info(Shortcut::Ok, "ok", false, &[0x0D]),
    info(Shortcut::Back, "back", true, &[0x1B]),
    info(Shortcut::ChannelUp, "channel_up", true, &[0x21]),
    info(Shortcut::ChannelDown, "channel_down", true, &[0x22]),
    info(Shortcut::ChannelList, "channel_list", true, &[key('L'), CTRL | key('B')]),
    info(Shortcut::Guide, "guide", true, &[key('G')]),
    info(Shortcut::ChannelManager, "channel_manager", true, &[CTRL | key('L')]),
    info(Shortcut::Info, "info", true, &[key('I')]),
    info(Shortcut::QuickMenu, "quick_menu", true, &[key('A')]),
    info(Shortcut::VolumeUp, "volume_up", true, &[0x6B, 0xBB]),
    info(Shortcut::VolumeDown, "volume_down", true, &[0x6D, 0xBD]),
    info(Shortcut::Mute, "mute", true, &[key('M')]),
    info(Shortcut::Pause, "pause", true, &[key('K'), 0xB3]),
    info(Shortcut::Teletext, "teletext", true, &[key('T')]),
    info(Shortcut::Record, "record", true, &[key('R')]),
    info(Shortcut::Favourite, "favourite", true, &[key('F')]),
    info(Shortcut::FullScreen, "full_screen", true, &[0x7A]),
    info(Shortcut::Frameless, "frameless", true, &[key('W')]),
    info(Shortcut::Pip, "pip", true, &[key('P')]),
    info(Shortcut::Settings, "settings", true, &[key('S')]),
    info(Shortcut::EditMenu, "edit_menu", true, &[key('E'), 0x5D]),
    info(Shortcut::Rename, "rename", true, &[0x71]),
    info(Shortcut::Remove, "remove", true, &[0x2E]),
    info(Shortcut::NumberPad, "number_pad", true, &[key('N')]),
    info(Shortcut::SeekBack, "seek_back", true, &[SHIFT | 0x25]),
    info(Shortcut::SeekForward, "seek_forward", true, &[SHIFT | 0x27]),
    info(Shortcut::Digit(0), "digit_0", true, &[0x30, 0x60]),
    info(Shortcut::Digit(1), "digit_1", true, &[0x31, 0x61]),
    info(Shortcut::Digit(2), "digit_2", true, &[0x32, 0x62]),
    info(Shortcut::Digit(3), "digit_3", true, &[0x33, 0x63]),
    info(Shortcut::Digit(4), "digit_4", true, &[0x34, 0x64]),
    info(Shortcut::Digit(5), "digit_5", true, &[0x35, 0x65]),
    info(Shortcut::Digit(6), "digit_6", true, &[0x36, 0x66]),
    info(Shortcut::Digit(7), "digit_7", true, &[0x37, 0x67]),
    info(Shortcut::Digit(8), "digit_8", true, &[0x38, 0x68]),
    info(Shortcut::Digit(9), "digit_9", true, &[0x39, 0x69]),
];

fn of(action: Shortcut) -> &'static ShortcutInfo {
    ALL.iter().find(|info| info.action == action).expect("every shortcut is listed")
}

pub struct ShortcutMap {
    keys: HashMap<Shortcut, [u32; KEY_SLOTS]>,
}

impl Default for ShortcutMap {
    fn default() -> Self {
        let keys = ALL
            .iter()
            .map(|info| {
                let mut slots = [0; KEY_SLOTS];
                for (slot, key) in slots.iter_mut().zip(info.defaults) {
                    *slot = *key;
                }
                (info.action, slots)
            })
            .collect();
        Self { keys }
    }
}

impl ShortcutMap {
    /// The defaults with the user's keyboard keys over them, from the binding store's JSON.
    pub fn from_json(json: &str) -> Self {
        let mut map = Self::default();
        let root: Value = serde_json::from_str(json).unwrap_or(Value::Null);
        if let Some(keyboard) = root.get("keyboard").and_then(Value::as_object) {
            for info in ALL {
                if let Some(keys) = keyboard.get(info.id).and_then(Value::as_array) {
                    let mut slots = [0; KEY_SLOTS];
                    for (slot, key) in slots.iter_mut().zip(keys) {
                        *slot = key.as_u64().and_then(|n| u32::try_from(n).ok()).unwrap_or(0);
                    }
                    map.keys.insert(info.action, slots);
                }
            }
        }
        map
    }

    /// Reads the binding store; the defaults when it cannot be read.
    pub fn load() -> Self {
        match InputBindingStore::open(None).and_then(|store| store.app_bindings_json()) {
            Ok(json) => Self::from_json(&json),
            Err(e) => {
                log::info!("shortcuts: bindings not read, defaults in force: {e}");
                Self::default()
            }
        }
    }

    pub fn for_combo(&self, combo: u32) -> Option<Shortcut> {
        if combo == 0 {
            return None;
        }
        ALL.iter()
            .filter(|info| info.on_keyboard)
            .find(|info| self.keys.get(&info.action).is_some_and(|keys| keys.contains(&combo)))
            .map(|info| info.action)
    }

    /// The shortcut a GPUI key press is bound to.
    pub fn for_keystroke(&self, keystroke: &Keystroke) -> Option<Shortcut> {
        let modifiers = modifiers_of(keystroke);
        virtual_keys(&keystroke.key).iter().find_map(|vk| self.for_combo(vk | modifiers))
    }

    pub fn key_at(&self, action: Shortcut, slot: usize) -> u32 {
        self.keys.get(&action).and_then(|keys| keys.get(slot)).copied().unwrap_or(0)
    }

    /// The first key an action is on, as a tool tip names it.
    pub fn describe(&self, action: Shortcut) -> String {
        describe(self.key_at(action, 0))
    }
}

fn modifiers_of(keystroke: &Keystroke) -> u32 {
    let m = &keystroke.modifiers;
    (if m.control { CTRL } else { 0 }) | (if m.shift { SHIFT } else { 0 }) | (if m.alt { ALT } else { 0 })
}

/// The virtual keys a GPUI key name can come from; a symbol may be the number pad's or the main block's.
pub fn virtual_keys(key: &str) -> Vec<u32> {
    let named = match key {
        "backspace" => Some(0x08),
        "tab" => Some(0x09),
        "enter" => Some(0x0D),
        "escape" => Some(0x1B),
        "space" => Some(0x20),
        "pageup" => Some(0x21),
        "pagedown" => Some(0x22),
        "end" => Some(0x23),
        "home" => Some(0x24),
        "left" => Some(0x25),
        "up" => Some(0x26),
        "right" => Some(0x27),
        "down" => Some(0x28),
        "insert" => Some(0x2D),
        "delete" => Some(0x2E),
        "menu" => Some(0x5D),
        _ => None,
    };
    if let Some(vk) = named {
        return vec![vk];
    }
    if let Some(n) = key.strip_prefix('f').and_then(|n| n.parse::<u32>().ok()).filter(|n| (1..=24).contains(n)) {
        return vec![0x70 + n - 1];
    }
    let mut chars = key.chars();
    let (Some(c), None) = (chars.next(), chars.next()) else { return Vec::new() };
    match c {
        'a'..='z' => vec![c.to_ascii_uppercase() as u32],
        'A'..='Z' => vec![c as u32],
        '0'..='9' => vec![c as u32],
        '+' => vec![0x6B, 0xBB],
        '=' => vec![0xBB],
        '-' => vec![0x6D, 0xBD],
        '*' => vec![0x6A],
        '/' => vec![0x6F, 0xBF],
        ',' => vec![0xBC],
        '.' => vec![0xBE],
        _ => Vec::new(),
    }
}

/// A stored key as a person reads it: "Ctrl+B", "PgUp", "F11".
pub fn describe(combo: u32) -> String {
    if combo == 0 {
        return String::new();
    }
    let mut parts = Vec::new();
    if combo & CTRL != 0 {
        parts.push("Ctrl".to_owned());
    }
    if combo & SHIFT != 0 {
        parts.push("Shift".to_owned());
    }
    if combo & ALT != 0 {
        parts.push("Alt".to_owned());
    }
    let vk = combo & !MODIFIER_MASK;
    let name = match vk {
        0x08 => "Backspace".to_owned(),
        0x0D => "Enter".to_owned(),
        0x1B => "Esc".to_owned(),
        0x20 => "Space".to_owned(),
        0x21 => "PgUp".to_owned(),
        0x22 => "PgDn".to_owned(),
        0x25 => "Left".to_owned(),
        0x26 => "Up".to_owned(),
        0x27 => "Right".to_owned(),
        0x28 => "Down".to_owned(),
        0x2E => "Del".to_owned(),
        0x5D => "Menu".to_owned(),
        0x6B | 0xBB => "+".to_owned(),
        0x6D | 0xBD => "-".to_owned(),
        0xB3 => "Play/Pause".to_owned(),
        0x60..=0x69 => format!("Num {}", vk - 0x60),
        0x70..=0x87 => format!("F{}", vk - 0x70 + 1),
        0x30..=0x39 | 0x41..=0x5A => char::from_u32(vk).map(String::from).unwrap_or_default(),
        _ => format!("0x{vk:02X}"),
    };
    parts.push(name);
    parts.join("+")
}

/// Only what moves repeats while a key is held.
pub fn repeats(action: Shortcut) -> bool {
    matches!(
        action,
        Shortcut::Up
            | Shortcut::Down
            | Shortcut::Left
            | Shortcut::Right
            | Shortcut::VolumeUp
            | Shortcut::VolumeDown
            | Shortcut::ChannelUp
            | Shortcut::ChannelDown
            | Shortcut::SeekBack
            | Shortcut::SeekForward
    )
}

#[allow(dead_code)]
pub fn id_of(action: Shortcut) -> &'static str {
    of(action).id
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::Modifiers;

    fn stroke(key: &str, control: bool, shift: bool) -> Keystroke {
        Keystroke {
            modifiers: Modifiers { control, shift, ..Default::default() },
            key: key.into(),
            key_char: None,
        }
    }

    #[test]
    fn defaults_match_csharp() {
        let map = ShortcutMap::default();
        assert_eq!(map.for_combo(0x21), Some(Shortcut::ChannelUp));
        assert_eq!(map.for_combo(CTRL | 'B' as u32), Some(Shortcut::ChannelList));
        assert_eq!(map.for_combo(CTRL | 'L' as u32), Some(Shortcut::ChannelManager));
        assert_eq!(map.for_combo('L' as u32), Some(Shortcut::ChannelList));
        assert_eq!(map.for_combo(0x65), Some(Shortcut::Digit(5)));
        // Navigation is the list's own, not a window shortcut.
        assert_eq!(map.for_combo(0x26), None);
    }

    #[test]
    fn keystrokes_find_their_shortcut() {
        let map = ShortcutMap::default();
        assert_eq!(map.for_keystroke(&stroke("pagedown", false, false)), Some(Shortcut::ChannelDown));
        assert_eq!(map.for_keystroke(&stroke("b", true, false)), Some(Shortcut::ChannelList));
        assert_eq!(map.for_keystroke(&stroke("f11", false, false)), Some(Shortcut::FullScreen));
        assert_eq!(map.for_keystroke(&stroke("+", false, false)), Some(Shortcut::VolumeUp));
        assert_eq!(map.for_keystroke(&stroke("-", false, false)), Some(Shortcut::VolumeDown));
        assert_eq!(map.for_keystroke(&stroke("7", false, false)), Some(Shortcut::Digit(7)));
        assert_eq!(map.for_keystroke(&stroke("left", false, true)), Some(Shortcut::SeekBack));
        assert_eq!(map.for_keystroke(&stroke("escape", false, false)), Some(Shortcut::Back));
        assert_eq!(map.for_keystroke(&stroke("x", false, false)), None);
    }

    #[test]
    fn user_keys_replace_the_defaults() {
        let map = ShortcutMap::from_json(r#"{"keyboard":{"guide":[72,0],"mute":[]}}"#);
        assert_eq!(map.for_combo('H' as u32), Some(Shortcut::Guide));
        assert_eq!(map.for_combo('G' as u32), None);
        assert_eq!(map.for_combo('M' as u32), None);
        assert_eq!(ShortcutMap::from_json("garbage").for_combo('G' as u32), Some(Shortcut::Guide));
    }

    #[test]
    fn keys_are_described() {
        assert_eq!(describe(CTRL | 'B' as u32), "Ctrl+B");
        assert_eq!(describe(0x22), "PgDn");
        assert_eq!(describe(0x7A), "F11");
        assert_eq!(describe(SHIFT | 0x25), "Shift+Left");
        assert_eq!(describe(0), "");
    }
}
