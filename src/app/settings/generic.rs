//! Stored preferences rendered from the schema: one row per key, editor chosen by key type. The recording
//! folder and file name have custom editors; the subtitle page shows a live sample.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use alptra_engine::catalog::languages;
use alptra_engine::catalog::recording_names::{self, RecordingFolders};
use alptra_engine::catalog::recording_plans;
use alptra_engine::catalog::settings_schema::{self as schema, SettingDefinition, SettingKind, SettingValue};
use gpui::{div, linear_color_stop, linear_gradient, prelude::*, px, AnyElement, Context, FontWeight, MouseButton, MouseMoveEvent, Window};

use super::widgets::{self, ComboItem};
use crate::app::ui;
use super::{SettingsEvent, SettingsView};
use crate::app::text_input::TextInputEvent;
use crate::i18n::{f, t, t_owned};
use crate::theme::{a, c, Palette};

/// UTC offsets in use somewhere, in minutes, including half and quarter hours.
pub const UTC_OFFSETS: &[i32] = &[
    -720, -660, -600, -570, -540, -480, -420, -360, -300, -240, -210, -180, -120, -60, 0, 60, 120, 180, 210, 240,
    270, 300, 330, 345, 360, 390, 420, 480, 525, 540, 570, 600, 630, 660, 720, 765, 780, 840,
];

/// A Windows time zone: offset, name and whether it is this computer's.
#[derive(Clone, Debug, PartialEq)]
pub struct Zone {
    pub id: String,
    pub display: String,
    pub offset_minutes: i32,
    pub local: bool,
}

#[derive(Default)]
pub struct GenericState {
    pub zones: Option<Vec<Zone>>,
    /// The folder recordings go to when none is chosen.
    pub default_recordings: String,
    /// Slider being dragged: its key, displayed value, and whether it is still held.
    pub sliding: Option<Sliding>,
    pub slide_serial: u64,
    pub peek_serial: u64,
    /// Recent snapshot of the channel's picture, as background for the subtitle sample.
    pub picture: Option<Arc<gpui::RenderImage>>,
}

#[derive(Clone, Copy, Debug)]
pub struct Sliding {
    pub key: &'static str,
    pub value: i32,
    pub dragging: bool,
}

/// "UTC+03:00", with a true minus sign for western offsets.
pub fn offset_name(minutes: i32) -> String {
    let abs = minutes.abs();
    format!("UTC{}{:02}:{:02}", if minutes < 0 { '−' } else { '+' }, abs / 60, abs % 60)
}

/// Zone names sharing an offset, in Windows' wording, this computer's zone first, without duplicates.
pub fn places(zones: &[Zone], minutes: i32) -> String {
    let mut keeping: Vec<&Zone> =
        zones.iter().filter(|z| z.offset_minutes == minutes && !z.id.starts_with("UTC")).collect();
    keeping.sort_by_key(|z| !z.local);
    let mut places: Vec<String> = Vec::new();
    for zone in keeping {
        let mut name = zone.display.as_str();
        if name.starts_with("(UTC") {
            if let Some(close) = name.find(") ") {
                name = &name[close + 2..];
            }
        }
        for place in name.split(',').map(str::trim).filter(|p| !p.is_empty()) {
            if !places.iter().any(|p| p.to_lowercase() == place.to_lowercase()) {
                places.push(place.to_owned());
            }
        }
    }
    places.join(", ")
}

/// Listed offsets; a stored one not among them is inserted in order.
pub fn offsets_with(current: i32, minimum: i32, maximum: i32) -> Vec<i32> {
    let mut offsets = UTC_OFFSETS.to_vec();
    if !offsets.contains(&current) && (minimum..=maximum).contains(&current) {
        offsets.push(current);
        offsets.sort_unstable();
    }
    offsets
}

/// Cards for a page's stored settings: card title (empty for none) and its keys in order.
pub fn card_layout(group: &str) -> &'static [(&'static str, &'static [&'static str])] {
    match group {
        schema::GENERAL => &[
            ("Language and clock", &["language", "timezone_offset_minutes"]),
            ("Channels", &["open_last_channel", "fallback_no_receiver", "fallback_on_failure"]),
        ],
        schema::APPEARANCE => &[
            ("Theme and size", &["app_theme", "font_scale"]),
            ("Panels", &["panel_width", "transparency", "full_screen_controls"]),
            ("Ambient light", &["ambient_light", "ambient_dim"]),
            ("Channel change", &["blank_on_switch", "channel_transition", "channel_transition_speed"]),
        ],
        schema::PICTURE => &[
            ("Picture", &["video_aspect", "window_follows_picture", "animate_window_shape", "copyright_mode"]),
            ("Decoding", &["hwdec_mode"]),
        ],
        schema::PLAYBACK => &[
            ("Sound", &["volume", "muted"]),
            ("Audio languages", &["default_audio_language_code", "audio_language_2"]),
            ("Pausing live television", &["timeshift_mb"]),
        ],
        schema::SUBTITLES => &[
            ("Subtitle languages", &["default_subtitle_language_code", "subtitle_language_2"]),
            ("Text", &["subtitle_font", "subtitle_bold", "subtitle_scale", "subtitle_color", "subtitle_opacity", "subtitle_margin"]),
            ("Outline and shadow", &["subtitle_outline", "subtitle_outline_width", "subtitle_outline_color", "subtitle_shadow"]),
            ("Background box", &["subtitle_background", "subtitle_background_color", "subtitle_background_opacity"]),
        ],
        schema::RECORDING => &[
            ("Files", &[recording_names::DIRECTORY_KEY, recording_names::FOLDERS_KEY, recording_names::FORMAT_KEY]),
            ("Scheduled recordings", &["recording_pre_minutes", "recording_post_minutes"]),
        ],
        schema::VOD => &[
            ("TMDB", &["tmdb_enabled", "tmdb_api_key"]),
            ("OMDb", &["omdb_enabled", "omdb_api_key"]),
            ("Ratings", &["vod_show_unverified_rating"]),
        ],
        _ => &[],
    }
}

/// Whether a choice is short enough to show as pills side by side.
pub fn fits_segments(items: &[ComboItem]) -> bool {
    items.len() >= 2 && items.len() <= 3 && items.iter().map(|item| item.text.chars().count()).sum::<usize>() <= 34
}

/// Whether every key a row depends on is satisfied: on, or off when prefixed with '!'.
pub fn gates_open(gates: &str, read: impl Fn(&str) -> i32) -> bool {
    gates.split(',').map(str::trim).filter(|g| !g.is_empty()).all(|part| {
        let off = part.starts_with('!');
        let key = part.trim_start_matches('!');
        (read(key) != 0) != off
    })
}

/// File name and folder of a sample recording of a fictional programme tonight.
pub fn recording_example(format: &str, folders: i32, today: chrono::NaiveDate) -> String {
    let start = today.and_hms_opt(20, 30, 0).unwrap_or_default();
    let folders = RecordingFolders::from_i32(folders.clamp(0, 3));
    let full = recording_names::build(Path::new(""), folders, format, "TRT 1 HD", 1, t("Evening news"), start);
    full.to_string_lossy().trim_start_matches(std::path::MAIN_SEPARATOR).to_owned()
}

/// All Windows time zones from the registry, with this computer's marked.
#[cfg(windows)]
pub fn windows_zones() -> Vec<Zone> {
    use windows::core::{HSTRING, PCWSTR};
    use windows::Win32::System::Registry::{
        RegCloseKey, RegEnumKeyExW, RegGetValueW, RegOpenKeyExW, HKEY, HKEY_LOCAL_MACHINE, KEY_READ, RRF_RT_REG_BINARY,
        RRF_RT_REG_SZ,
    };

    fn string(root: HKEY, sub: &str, name: &str) -> Option<String> {
        let mut buffer = vec![0u16; 512];
        let mut size = (buffer.len() * 2) as u32;
        let status = unsafe {
            RegGetValueW(
                root,
                &HSTRING::from(sub),
                &HSTRING::from(name),
                RRF_RT_REG_SZ,
                None,
                Some(buffer.as_mut_ptr().cast()),
                Some(&mut size),
            )
        };
        status.is_ok().then(|| String::from_utf16_lossy(&buffer[..(size as usize / 2).saturating_sub(1)]))
    }

    let local = string(HKEY_LOCAL_MACHINE, r"SYSTEM\CurrentControlSet\Control\TimeZoneInformation", "TimeZoneKeyName")
        .unwrap_or_default();
    let base = r"SOFTWARE\Microsoft\Windows NT\CurrentVersion\Time Zones";
    let mut zones = Vec::new();
    let mut key = HKEY::default();
    if unsafe { RegOpenKeyExW(HKEY_LOCAL_MACHINE, &HSTRING::from(base), None, KEY_READ, &mut key) }.is_err() {
        return zones;
    }
    for index in 0.. {
        let mut name = vec![0u16; 256];
        let mut length = name.len() as u32;
        let status = unsafe {
            RegEnumKeyExW(key, index, Some(windows::core::PWSTR(name.as_mut_ptr())), &mut length, None, None, None, None)
        };
        if status.is_err() {
            break;
        }
        let id = String::from_utf16_lossy(&name[..length as usize]);
        let display = string(key, &id, "Display").unwrap_or_default();
        let mut tzi = [0u8; 44];
        let mut size = tzi.len() as u32;
        let read = unsafe {
            RegGetValueW(key, &HSTRING::from(id.as_str()), PCWSTR(HSTRING::from("TZI").as_ptr()), RRF_RT_REG_BINARY, None, Some(tzi.as_mut_ptr().cast()), Some(&mut size))
        };
        if read.is_err() || size < 4 {
            continue;
        }
        let bias = i32::from_le_bytes([tzi[0], tzi[1], tzi[2], tzi[3]]);
        zones.push(Zone { local: id == local, id, display, offset_minutes: -bias });
    }
    unsafe {
        let _ = RegCloseKey(key);
    }
    zones
}

#[cfg(not(windows))]
pub fn windows_zones() -> Vec<Zone> {
    Vec::new()
}

/// The folder picker, owned by the window; None when nothing is chosen.
pub fn pick_folder(
    view: &SettingsView,
    cx: &mut Context<SettingsView>,
    done: impl FnOnce(&mut SettingsView, PathBuf, &mut Context<SettingsView>) + 'static,
) {
    let chosen = cx.prompt_for_paths(gpui::PathPromptOptions {
        files: false,
        directories: true,
        multiple: false,
        prompt: Some(t("Choose...").into()),
    });
    let _ = view;
    cx.spawn(async move |this, cx| {
        let picked = match chosen.await {
            Ok(Ok(Some(paths))) => paths.into_iter().next(),
            Ok(Err(e)) => {
                log::warn!("folder picker failed: {e}");
                None
            }
            _ => None,
        };
        if let Some(folder) = picked {
            let _ = this.update(cx, |view, cx| done(view, folder, cx));
        }
    })
    .detach();
}

impl SettingsView {
    /// The General and Recording pages load what their editors need.
    pub(super) fn enter_generic(&mut self, cx: &mut Context<Self>) {
        if self.generic.zones.is_none() {
            self.work(cx, windows_zones, |view, zones, cx| {
                view.generic.zones = Some(zones);
                cx.notify();
            });
        }
        if self.generic.default_recordings.is_empty() {
            self.work(
                cx,
                || recording_plans::default_directory(None).to_string_lossy().into_owned(),
                |view, folder, cx| {
                    view.generic.default_recordings = folder;
                    cx.notify();
                },
            );
        }
    }

    /// A group's stored settings on cards of related rows; a row shows only while its dependencies are on.
    pub(super) fn render_generic(
        &mut self,
        group: &str,
        palette: &Palette,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let mut out = Vec::new();
        if group == schema::SUBTITLES {
            out.push(self.subtitle_sample(palette));
        }
        let peeking = self.peek.is_some();
        let settings: Vec<&'static SettingDefinition> = schema::ALL.iter().filter(|s| s.group == group).collect();
        let mut placed: Vec<&str> = Vec::new();
        let mut cards: Vec<(Option<&'static str>, Vec<&'static SettingDefinition>)> = Vec::new();
        for (title, keys) in card_layout(group) {
            let members: Vec<_> = settings.iter().copied().filter(|s| keys.contains(&s.key)).collect();
            placed.extend(members.iter().map(|s| s.key));
            cards.push(((!title.is_empty()).then_some(*title), members));
        }
        // Keys not named by any card go on a card of their own, so no setting is left out.
        let rest: Vec<_> = settings.iter().copied().filter(|s| !placed.contains(&s.key)).collect();
        if !rest.is_empty() {
            cards.push((None, rest));
        }
        for (title, members) in cards {
            let mut rows = Vec::new();
            for setting in members {
                if let Some(gates) = setting.depends_on {
                    if !gates_open(gates, |key| self.int(key)) {
                        continue;
                    }
                }
                rows.push(self.setting_row(setting, palette, window, cx));
            }
            if rows.is_empty() {
                continue;
            }
            let title = title.map(|title| gpui::SharedString::from(t_owned(title)));
            out.push(if peeking {
                // While a slider clears the page, only that slider is drawn, without its card.
                div().px(px(23.)).children(rows).into_any_element()
            } else {
                widgets::group(title, None, rows, palette)
            });
        }
        out
    }

    fn setting_row(
        &mut self,
        setting: &'static SettingDefinition,
        palette: &Palette,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let label = widgets::label(t_owned(setting.label), setting.description.map(t_owned).unwrap_or_default(), palette);
        let editor = self.editor(setting, palette, window, cx);
        match self.peek {
            // Of the dragged row only the slider stays, over the window behind the page.
            Some(key) if key == setting.key => {
                widgets::item(div().opacity(0.).child(label), editor).into_any_element()
            }
            Some(_) => widgets::item(label, editor).opacity(0.).into_any_element(),
            None => widgets::item(label, editor).into_any_element(),
        }
    }

    fn editor(
        &mut self,
        setting: &'static SettingDefinition,
        palette: &Palette,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let id = setting.key;
        if setting.key == recording_names::DIRECTORY_KEY {
            return self.recording_folder_editor(setting, palette, cx);
        }
        if setting.key == recording_names::FORMAT_KEY {
            return self.recording_name_editor(setting, palette, window, cx);
        }
        match setting.kind {
            SettingKind::Toggle => {
                let on = self.int(setting.key) != 0;
                widgets::toggle(id, on, true, palette, cx, move |view, on, _, cx| {
                    view.commit(setting, SettingValue::Bool(on), cx)
                })
                .into_any_element()
            }
            SettingKind::Number if setting.unit == Some("%") => self.percent_slider(setting, palette, cx),
            SettingKind::Number => {
                let value = self.int(setting.key) as i64;
                let number = self.number_box(
                    id,
                    value,
                    setting.minimum as i64,
                    setting.maximum as i64,
                    palette,
                    window,
                    cx,
                    move |view, number, _, cx| {
                        if view.int(setting.key) as i64 != number {
                            view.commit(setting, SettingValue::Int(number as i32), cx);
                        }
                    },
                );
                match setting.unit {
                    Some(unit) => widgets::with_unit(number, t_owned(unit), palette).into_any_element(),
                    None => number.into_any_element(),
                }
            }
            SettingKind::Choice => {
                let choices = setting.choices.unwrap_or(&[]);
                let items: Vec<ComboItem> = if setting.key == "subtitle_font" {
                    choices.iter().map(|font| ComboItem { text: (*font).into(), detail: None, font: Some((*font).into()) }).collect()
                } else {
                    choices.iter().map(|choice| ComboItem::new(t_owned(choice))).collect()
                };
                let current = self.int(setting.key);
                let selected = (current >= 0 && (current as usize) < items.len()).then_some(current as usize);
                if setting.key != "subtitle_font" && fits_segments(&items) {
                    return self.segments(setting, &items, selected, palette, cx);
                }
                widgets::combo(self, id, items, selected, 220., true, palette, cx, move |view, index, _, cx| {
                    view.commit(setting, SettingValue::Int(index as i32), cx)
                })
            }
            SettingKind::Language => {
                let items: Vec<ComboItem> = languages::ALL.iter().map(|l| ComboItem::new(t_owned(l.name))).collect();
                let current = self.text(setting.key);
                let selected = Some(languages::index_of(Some(&current)));
                widgets::combo(self, id, items, selected, 220., true, palette, cx, move |view, index, _, cx| {
                    let code = languages::ALL[index].code.to_owned();
                    view.commit(setting, SettingValue::Text(code), cx)
                })
            }
            SettingKind::UtcOffset => self.utc_offset_combo(setting, palette, cx),
            SettingKind::Secret | SettingKind::Text => {
                let secret = setting.kind == SettingKind::Secret;
                let stored = self.text(setting.key);
                self.text_box(
                    id,
                    220.,
                    palette,
                    window,
                    cx,
                    |input| {
                        let input = input.with_text(stored);
                        if secret { input.masked() } else { input }
                    },
                    move |view, entity, event, _, cx| {
                        if *event == TextInputEvent::Blurred {
                            let text = entity.read(cx).text().to_owned();
                            if text != view.text(setting.key) {
                                view.commit(setting, SettingValue::Text(text), cx);
                            }
                        }
                    },
                )
                .into_any_element()
            }
        }
    }

    /// A short choice as pills side by side.
    fn segments(
        &mut self,
        setting: &'static SettingDefinition,
        items: &[ComboItem],
        selected: Option<usize>,
        palette: &Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let mut track = ui::segmented(palette);
        for (index, item) in items.iter().enumerate() {
            let active = selected == Some(index);
            track = track.child(
                ui::segment((setting.key, index), None, Some(item.text.clone().into()), active, palette).on_click(
                    cx.listener(move |view, _, _, cx| {
                        cx.stop_propagation();
                        if view.int(setting.key) != index as i32 {
                            view.commit(setting, SettingValue::Int(index as i32), cx);
                        }
                    }),
                ),
            );
        }
        track.into_any_element()
    }

    // --- percent slider ---

    /// A percentage slider with its value beside it, saved once dragging stops. List width, panel transparency
    /// and light dimming clear the page to show the window while dragging.
    fn percent_slider(&mut self, setting: &'static SettingDefinition, palette: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let stored = self.int(setting.key);
        let value = match self.generic.sliding {
            Some(sliding) if sliding.key == setting.key => sliding.value,
            _ => stored,
        };
        let (min, max) = (setting.minimum, setting.maximum);
        let share = if max > min { (value - min) as f32 / (max - min) as f32 } else { 0. };
        let track_id = format!("slider-{}", setting.key);
        let slider = div()
            .id(gpui::ElementId::Name(track_id.clone().into()))
            .relative()
            .w(px(220.))
            .h(px(32.))
            .flex()
            .items_center()
            .cursor_pointer()
            .child(widgets::track_bounds(self, track_id.clone()))
            .child(ui::slider(share, palette))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |view, event: &gpui::MouseDownEvent, _, cx| {
                    cx.stop_propagation();
                    let Some(value) = view.slider_value(setting, &track_id, event.position.x) else { return };
                    view.generic.sliding = Some(Sliding { key: setting.key, value, dragging: true });
                    view.slider_moved(setting, value, cx);
                }),
            );
        let label = ui::tabular(div())
            .w(px(52.))
            .flex()
            .justify_end()
            .text_size(px(13.))
            .font_weight(FontWeight::BOLD)
            .text_color(palette.text)
            .child(f("{0} %", &[&value]));
        div().flex().items_center().gap(px(12.)).child(slider).child(label).into_any_element()
    }

    fn slider_value(&self, setting: &SettingDefinition, track: &str, x: gpui::Pixels) -> Option<i32> {
        let area = self.bounds.borrow().get(track).copied()?;
        let width = f32::from(area.size.width).max(1.);
        let share = (f32::from(x - area.left()) / width).clamp(0., 1.);
        Some(setting.minimum + ((setting.maximum - setting.minimum) as f32 * share).round() as i32)
    }

    fn peeks(key: &str) -> bool {
        matches!(key, "panel_width" | "transparency" | "ambient_dim")
    }

    /// Value changed: shown at once, saved shortly after the last step.
    fn slider_moved(&mut self, setting: &'static SettingDefinition, value: i32, cx: &mut Context<Self>) {
        let waits_for_release = setting.key == "font_scale";
        let dragging = self.generic.sliding.is_some_and(|s| s.dragging);
        if !(waits_for_release && dragging) {
            cx.emit(SettingsEvent::Preview(setting.key, value));
        }
        if Self::peeks(setting.key) {
            self.set_peek(Some(setting.key), cx);
            self.end_peek_later(cx);
        }
        self.commit_later(setting, cx);
        cx.notify();
    }

    fn commit_later(&mut self, setting: &'static SettingDefinition, cx: &mut Context<Self>) {
        self.generic.slide_serial += 1;
        let serial = self.generic.slide_serial;
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(Duration::from_millis(300)).await;
            let _ = this.update(cx, |view, cx| {
                if view.generic.slide_serial != serial {
                    return;
                }
                let Some(sliding) = view.generic.sliding.filter(|s| s.key == setting.key) else { return };
                if setting.key == "font_scale" && sliding.dragging {
                    return;
                }
                if !sliding.dragging {
                    view.generic.sliding = None;
                }
                view.commit(setting, SettingValue::Int(sliding.value), cx);
            });
        })
        .detach();
    }

    fn end_peek_later(&mut self, cx: &mut Context<Self>) {
        self.generic.peek_serial += 1;
        let serial = self.generic.peek_serial;
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(Duration::from_millis(1200)).await;
            let _ = this.update(cx, |view, cx| {
                if view.generic.peek_serial == serial && !view.generic.sliding.is_some_and(|s| s.dragging) {
                    view.set_peek(None, cx);
                }
            });
        })
        .detach();
    }

    pub(super) fn set_peek(&mut self, key: Option<&'static str>, cx: &mut Context<Self>) {
        if self.peek.is_some() == key.is_some() {
            self.peek = key.or(self.peek.filter(|_| key.is_some()));
            return;
        }
        self.peek = key;
        cx.emit(SettingsEvent::Peek(key.is_some()));
        cx.notify();
    }

    /// A held slider follows the pointer anywhere on the page.
    pub(super) fn slider_drag(&mut self, event: &MouseMoveEvent, cx: &mut Context<Self>) {
        let Some(sliding) = self.generic.sliding.filter(|s| s.dragging) else { return };
        if event.pressed_button != Some(MouseButton::Left) {
            self.slider_release(cx);
            return;
        }
        let Some(setting) = schema::find(sliding.key) else { return };
        let track = format!("slider-{}", setting.key);
        if let Some(value) = self.slider_value(setting, &track, event.position.x) {
            if value != sliding.value {
                self.generic.sliding = Some(Sliding { value, ..sliding });
                self.slider_moved(setting, value, cx);
            }
        }
    }

    /// Slider released: the size waits for this; the view returns shortly after.
    pub(super) fn slider_release(&mut self, cx: &mut Context<Self>) {
        let Some(sliding) = self.generic.sliding.filter(|s| s.dragging) else { return };
        self.generic.sliding = Some(Sliding { dragging: false, ..sliding });
        let Some(setting) = schema::find(sliding.key) else { return };
        if Self::peeks(setting.key) {
            self.end_peek_later(cx);
        }
        if setting.key == "font_scale" {
            cx.emit(SettingsEvent::Preview(setting.key, sliding.value));
        }
        self.commit_later(setting, cx);
    }

    // --- time zone ---

    fn utc_offset_combo(&mut self, setting: &'static SettingDefinition, palette: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let current = self.int(setting.key);
        let offsets = offsets_with(current, setting.minimum, setting.maximum);
        let zones = self.generic.zones.clone().unwrap_or_default();
        let items: Vec<ComboItem> = offsets
            .iter()
            .map(|minutes| {
                let places = places(&zones, *minutes);
                ComboItem { text: offset_name(*minutes), detail: (!places.is_empty()).then_some(places), font: None }
            })
            .collect();
        let selected = offsets.iter().position(|o| *o == current);
        let chosen = offsets.clone();
        widgets::combo(self, setting.key, items, selected, 380., true, palette, cx, move |view, index, _, cx| {
            view.commit(setting, SettingValue::Int(chosen[index]), cx)
        })
    }

    // --- recording ---

    fn recording_folder_editor(&mut self, setting: &'static SettingDefinition, palette: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let chosen = self.text(setting.key);
        let shown = if chosen.is_empty() { self.generic.default_recordings.clone() } else { chosen.clone() };
        let open = shown.clone();
        let mut buttons = div()
            .flex()
            .gap(px(8.))
            .justify_end()
            .child(widgets::button("recording-choose", t("Choose..."), true, palette, cx, move |view, _, cx| {
                pick_folder(view, cx, move |view, folder, cx| {
                    view.commit(setting, SettingValue::Text(folder.to_string_lossy().into_owned()), cx)
                })
            }))
            .child(widgets::button("recording-show", t("Show in folder"), true, palette, cx, move |_, _, _| {
                let folder = PathBuf::from(&open);
                crate::app::tv::detach("worker", move || {
                    if let Err(e) = std::fs::create_dir_all(&folder) {
                        log::warn!("recording folder could not be shown: {e}");
                        return;
                    }
                    widgets::show_in_folder(&folder, true);
                });
            }));
        if !chosen.is_empty() {
            buttons = buttons.child(widgets::button("recording-default", t("Default"), true, palette, cx, move |view, _, cx| {
                view.commit(setting, SettingValue::Text(String::new()), cx)
            }));
        }
        div()
            .flex()
            .flex_col()
            .items_end()
            .gap(px(8.))
            .child(
                div()
                    .max_w(px(320.))
                    .text_size(px(14.))
                    .text_color(if chosen.is_empty() { palette.text_secondary } else { palette.text })
                    .child(shown),
            )
            .child(buttons)
            .into_any_element()
    }

    fn recording_name_editor(
        &mut self,
        setting: &'static SettingDefinition,
        palette: &Palette,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let format = self.text(setting.key);
        let field = self.text_box(
            setting.key,
            320.,
            palette,
            window,
            cx,
            |input| input.with_text(format).with_placeholder(recording_names::DEFAULT_FORMAT),
            move |view, entity, event, _, cx| match event {
                TextInputEvent::Changed => cx.notify(),
                TextInputEvent::Blurred => {
                    let typed = entity.read(cx).text().trim().to_owned();
                    let value = if typed.is_empty() { recording_names::DEFAULT_FORMAT.to_owned() } else { typed };
                    if value != view.text(setting.key) {
                        view.commit(setting, SettingValue::Text(value), cx);
                    }
                }
                TextInputEvent::Submitted => {}
            },
        );
        let typed = self.existing_input(setting.key).map(|e| e.read(cx).text().to_owned()).unwrap_or_default();
        let today = chrono::Local::now().date_naive();
        let example = f("For example: {0}", &[&recording_example(&typed, self.int(recording_names::FOLDERS_KEY), today)]);
        div()
            .w(px(320.))
            .flex()
            .flex_col()
            .gap(px(4.))
            .child(field)
            .child(widgets::line(example, palette))
            .child(
                widgets::hyperlink("recording-native-name", t("The native name"), palette, cx, move |view, _, cx| {
                    if let Some(entity) = view.existing_input(setting.key) {
                        entity.update(cx, |input, cx| input.set_text(recording_names::DEFAULT_FORMAT, cx));
                    }
                    view.commit(setting, SettingValue::Text(recording_names::DEFAULT_FORMAT.to_owned()), cx);
                })
                .text_size(px(12.)),
            )
            .into_any_element()
    }

    // --- subtitle sample ---

    /// The snapshot behind the sample is refreshed every second while the page is open.
    pub(super) fn enter_subtitles(&mut self, cx: &mut Context<Self>) {
        let visit = PICTURE_VISIT.fetch_add(1, Ordering::Relaxed) + 1;
        cx.spawn(async move |this, cx| loop {
            let open = this.update(cx, |view, cx| {
                if view.group() != schema::SUBTITLES || PICTURE_VISIT.load(Ordering::Relaxed) != visit {
                    return false;
                }
                view.host_call(
                    cx,
                    |app, _| app.picture_surface(),
                    |view, surface, cx| {
                        let Some(surface) = surface else {
                            if view.generic.picture.take().is_some() {
                                cx.notify();
                            }
                            return;
                        };
                        cx.spawn(async move |this, cx| {
                            let picture = cx.background_executor().spawn(async move { still(&surface) }).await;
                            let _ = this.update(cx, |view, cx| {
                                if picture.is_some() {
                                    view.generic.picture = picture;
                                    cx.notify();
                                }
                            });
                        })
                        .detach();
                    },
                );
                true
            });
            if !matches!(open, Ok(true)) {
                return;
            }
            cx.background_executor().timer(Duration::from_secs(1)).await;
        })
        .detach();
    }

    /// The sample over a dark background, using current values, including a slider being dragged.
    fn subtitle_sample(&self, palette: &Palette) -> AnyElement {
        let read = |key: &str| match self.generic.sliding {
            Some(sliding) if sliding.key == key => sliding.value,
            _ => self.int(key),
        };
        let scale = read("subtitle_scale").clamp(50, 200) as f32 / 100.;
        let margin = read("subtitle_margin").clamp(0, 40) as f32 / 100.;
        let opacity = read("subtitle_opacity").clamp(30, 100) as f32 / 100.;
        let colour = match read("subtitle_color").clamp(0, 4) {
            0 | 1 => 0xffffff,
            2 => 0xffde00,
            3 => 0x00e6e6,
            _ => 0x3ce63c,
        };
        let dark = [0x000000, 0x303030, 0x0c1438];
        let background = read("subtitle_background") != 0;
        let box_colour = dark[read("subtitle_background_color").clamp(0, 2) as usize];
        let box_opacity = read("subtitle_background_opacity").clamp(10, 100) as f32 / 100.;
        let fonts = schema::find("subtitle_font").and_then(|s| s.choices).unwrap_or(&[]);
        let font = fonts.get(read("subtitle_font").max(0) as usize).copied().unwrap_or("Segoe UI");
        let bold = read("subtitle_bold") != 0;
        let (width, height) = (480., 270.);
        let size = (height * 0.055 * scale).max(12.);
        let mut words = div()
            .px(px(6.))
            .font_family(font)
            .text_size(px(size))
            .text_color(a(colour, opacity))
            .when(bold, |s| s.font_weight(FontWeight::BOLD))
            .child(t("Subtitles look like this"));
        if background {
            words = words.bg(a(box_colour, box_opacity));
        }
        // A dusk sky stands in for the picture while no channel is on.
        let ground = linear_gradient(180., linear_color_stop(c(0x2a3442), 0.), linear_color_stop(c(0x0c0e12), 1.));
        let picture = self.generic.picture.clone();
        let hidden = self.peek.is_some();
        div()
            .mb(px(16.))
            .px(px(4.))
            .flex()
            .flex_col()
            .gap(px(8.))
            .when(hidden, |s| s.opacity(0.))
            .child(widgets::heading(t("Preview"), palette).mt(px(0.)).mb(px(0.)))
            .child(
                div()
                    .w(px(width))
                    .h(px(height))
                    .rounded(px(ui::RADIUS_CARD))
                    .border_1()
                    .border_color(crate::app::glass::edge(palette))
                    .bg(ground)
                    .overflow_hidden()
                    .relative()
                    .flex()
                    .flex_col()
                    .justify_end()
                    .items_center()
                    .pb(px(height * margin.max(0.02)))
                    .when_some(picture.clone(), |s, picture| {
                        s.child(gpui::img(picture).absolute().inset_0().size_full().object_fit(gpui::ObjectFit::Cover))
                    })
                    .child(words),
            )
            .when(picture.is_none(), |s| {
                s.child(
                    div()
                        .text_size(px(12.))
                        .text_color(palette.text_tertiary)
                        .child(t("With a channel on, the sample is shown over its picture.")),
                )
            })
            .into_any_element()
    }
}

/// Which visit to the subtitle page takes snapshots; older ones stop.
static PICTURE_VISIT: AtomicU64 = AtomicU64::new(0);
const STILL_W: u32 = 480;
const STILL_H: u32 = 270;

/// The picture on `surface` downscaled, hidden when copy protection requires it.
fn still(surface: &alptra_player::SurfaceInfo) -> Option<Arc<gpui::RenderImage>> {
    let mut pixels = alptra_player::capture::sample(surface, STILL_W, STILL_H).ok()?;
    for pixel in pixels.chunks_exact_mut(4) {
        pixel[3] = 255;
    }
    let buffer = if crate::app::copyright::on() {
        let (small, w, h) = crate::app::copyright::obscure(&pixels, STILL_W, STILL_H, 4, 3.);
        image::RgbaImage::from_raw(w, h, small)?
    } else {
        image::RgbaImage::from_raw(STILL_W, STILL_H, pixels)?
    };
    Some(Arc::new(gpui::RenderImage::new(vec![image::Frame::new(buffer)])))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn offsets_keep_an_unlisted_one() {
        let list = offsets_with(195, -720, 840);
        assert!(list.contains(&195));
        assert!(list.windows(2).all(|w| w[0] < w[1]));
        assert_eq!(offsets_with(180, -720, 840).len(), UTC_OFFSETS.len());
        assert_eq!(offsets_with(9999, -720, 840).len(), UTC_OFFSETS.len());
    }

    #[test]
    fn offset_names() {
        assert_eq!(offset_name(180), "UTC+03:00");
        assert_eq!(offset_name(-210), "UTC−03:30");
        assert_eq!(offset_name(0), "UTC+00:00");
        assert_eq!(offset_name(345), "UTC+05:45");
    }

    #[test]
    fn places_local_first_once() {
        let zone = |id: &str, display: &str, offset, local| Zone {
            id: id.into(),
            display: display.into(),
            offset_minutes: offset,
            local,
        };
        let zones = vec![
            zone("Arab Standard Time", "(UTC+03:00) Kuwait, Riyadh", 180, false),
            zone("Turkey Standard Time", "(UTC+03:00) Istanbul", 180, true),
            zone("UTC-11", "(UTC-11:00) Coordinated Universal Time-11", -660, false),
            zone("Other", "(UTC+03:00) Istanbul, Minsk", 180, false),
        ];
        assert_eq!(places(&zones, 180), "Istanbul, Kuwait, Riyadh, Minsk");
        assert_eq!(places(&zones, -660), "");
    }

    #[test]
    fn every_stored_setting_has_a_card() {
        for group in schema::groups() {
            for (_, keys) in card_layout(group) {
                for key in keys.iter() {
                    assert_eq!(schema::find(key).map(|s| s.group), Some(group), "{key}");
                }
            }
        }
    }

    #[test]
    fn gates() {
        let read = |key: &str| match key {
            "on" => 1,
            _ => 0,
        };
        assert!(gates_open("on", read));
        assert!(!gates_open("off", read));
        assert!(gates_open("on,!off", read));
        assert!(!gates_open("on, !on", read));
    }

    #[test]
    fn recording_example_follows_folders() {
        let _turn = crate::i18n::TURN.lock().unwrap_or_else(|e| e.into_inner());
        crate::i18n::set_language(crate::i18n::ENGLISH);
        let day = chrono::NaiveDate::from_ymd_opt(2026, 3, 4).unwrap();
        let plain = recording_example("{yyyyMMdd}-{number}", 0, day);
        assert_eq!(plain, "20260304-001.ts");
        let sorted = recording_example("{yyyyMMdd}-{number}", 3, day);
        let sep = std::path::MAIN_SEPARATOR;
        assert_eq!(sorted, format!("TRT 1 HD{sep}2026-03-04{sep}20260304-001.ts"));
    }
}
