//! The window's pop-up menus: the gear's, more options, the sound tracks, the list's filters and lists, a
//! channel's own menu, and the number pad.

use gpui::{
    anchored, canvas, deferred, div, point, prelude::*, px, AnyElement, Context, Corner, FontWeight, MouseButton,
    MouseDownEvent, Pixels, Point, SharedString, Window,
};

use super::keys::Shortcut;
use super::multiview::TileChoice;
use super::number_entry;
use super::playback::{audio_layout, codec_name, language_name};
use super::rows::{self, KindFilter, ListSource, Row};
use super::settings::{IPTV_GROUP, IPTV_GROUPS_GROUP, MANUAL_IPTV_GROUP, SHARING_GROUP, SYNC_GROUP};
use alptra_engine::iptv::IptvMove;
use super::stage::ASPECT_CHOICES;
use super::tv::{MenuKind, OpenMenu};
use super::ui::{self, icon, menu_card, tip, MenuEntry};
use super::{glass, AlptraApp};
use crate::i18n::{f, t, t_owned};
use crate::theme::Palette;

#[derive(Clone, Debug)]
pub enum MenuAction {
    Aspect(i32),
    Settings(Option<&'static str>),
    AudioTrack(i32),
    CustomList(i64),
    Kind(KindFilter),
    Category(i32),
    Playlist(Option<i64>),
    Group(Option<String>),
    ClearFilters,
    OpenRow(Row),
    Favourite(Row, bool),
    Rename(Row),
    Remove(Row),
    ChannelManager,
    Youtube(super::youtube::MenuChoice),
    /// Opens the quality menu's submenu for this height.
    QualityGroup(i32),
    /// The highest picture for a Kick or Twitch channel; 0 is automatic.
    PlatformHeight(i32),
    Frameless,
    MultiView(TileChoice),
    SubtitleTrack(Option<i32>),
    Teletext,
    MoveIptv(Row, IptvMove),
    HideIptv(Row),
    HideIptvGroup(Vec<i64>, String),
    Go(super::chrome::Destination),
    Pip,
    FullScreen,
    Tour,
    /// Another page of the channel menu.
    Page(MenuKind),
    InCustomList(Row, i64, String, bool),
    NewList(Vec<String>),
    RenameList(i64, String),
    DeleteList(i64, String),
    ToggleCategory(Row, i32),
    NewCategory(Option<Row>),
    DeleteCategory(i32, String),
    WatchSatellite(Row),
    WatchInternet(Row, Option<Box<alptra_engine::iptv::models::IptvChannel>>),
    /// The internet lists searched for the channel: to keep as its source (true) or to watch now.
    SearchInternet(Row, bool),
    ChooseBackup(Row, Option<Box<alptra_engine::iptv::models::IptvChannel>>, bool),
    MoveCustom(Row, IptvMove),
    MoveSatellite(Row, i32),
    /// A country (false) or a language (true) ticked or unticked; the menu stays.
    Metadata(bool, String),
}

/// A broadcast language by its code: the interface's name for the common ones, else Windows's.
fn metadata_language_name(code: &str) -> String {
    if code.is_empty() {
        return t("No language").to_owned();
    }
    let known = super::playback::language_name(code);
    if known != code {
        return format!("{code} · {known}");
    }
    #[cfg(windows)]
    let named = windows::Globalization::Language::CreateLanguage(&windows::core::HSTRING::from(code))
        .and_then(|language| language.DisplayName())
        .map(|name| name.to_string())
        .ok()
        .filter(|name| !name.is_empty() && !name.eq_ignore_ascii_case(code));
    // No system list of language names to ask here; the code is shown as it is.
    #[cfg(not(windows))]
    let named: Option<String> = None;
    match named {
        Some(name) => format!("{code} · {name}"),
        None => code.to_owned(),
    }
}

#[derive(Clone, Copy, Debug)]
pub enum PadKey {
    Digit(u32),
    Clear,
    Back,
    Cancel,
    Go,
}

/// A sound track as the menu names it: its language, its title, its codec and layout.
pub fn track_name(language: Option<&str>, title: Option<&str>, codec: &str, channels: u32, index: usize) -> String {
    let mut name = match (language.filter(|l| !l.is_empty() && *l != "und"), title.filter(|t| !t.is_empty())) {
        (Some(language), Some(title)) => format!("{} · {title}", language_name(language)),
        (Some(language), None) => language_name(language),
        (None, Some(title)) => title.to_owned(),
        (None, None) => f("Track {0}", &[&(index + 1)]),
    };
    let details: Vec<String> =
        [codec_name(codec), audio_layout(channels).unwrap_or("").to_owned()].into_iter().filter(|d| !d.is_empty()).collect();
    if !details.is_empty() {
        name = format!("{name} ({})", details.join(", "));
    }
    name
}

/// An internet channel's part of its menu: moving it, hiding it or its group, and the pages that arrange them.
pub(super) fn iptv_edit_entries(row: &Row, entries: &mut Vec<MenuEntry<MenuAction>>) {
    let Some(channel) = row.iptv.as_ref() else { return };
    entries.push(MenuEntry::separator());
    entries.push(MenuEntry::with_icon(t("Move up"), Some("chevron-up"), MenuAction::MoveIptv(row.clone(), IptvMove::Up)));
    entries.push(MenuEntry::with_icon(t("Move down"), Some("chevron-down"), MenuAction::MoveIptv(row.clone(), IptvMove::Down)));
    entries.push(MenuEntry::with_icon(t("Move to the top"), Some("arrow-up-to-line"), MenuAction::MoveIptv(row.clone(), IptvMove::Top)));
    entries.push(MenuEntry::separator());
    entries.push(MenuEntry::with_icon(t("Hide channel"), Some("eye-off"), MenuAction::HideIptv(row.clone())));
    entries.push(MenuEntry::with_icon(
        f("Hide group {0}", &[&rows::group_name(Some(&channel.group))]),
        Some("eye-off"),
        MenuAction::HideIptvGroup(vec![channel.source_id], channel.group.clone()),
    ));
    entries.push(MenuEntry::separator());
    entries.push(MenuEntry::with_icon(t("IPTV groups..."), Some("list"), MenuAction::Settings(Some(IPTV_GROUPS_GROUP))));
    entries.push(MenuEntry::with_icon(t("Manual channels..."), Some("plus"), MenuAction::Settings(Some(MANUAL_IPTV_GROUP))));
    entries.push(MenuEntry::with_icon(t("Playlists..."), Some("gear"), MenuAction::Settings(Some(IPTV_GROUP))));
}

/// A press outside a menu closes it before the press reaches its button; the button then leaves it closed.
const DISMISSED_BY_PRESS: std::time::Duration = std::time::Duration::from_millis(400);

fn opens_upward(kind: MenuKind) -> bool {
    matches!(kind, MenuKind::More | MenuKind::Tracks | MenuKind::NumberPad | MenuKind::Quality | MenuKind::MultiView)
}

/// Where a menu opened from a button hangs: the button's edge on the side the menu opens to; the pointer when
/// the button has not been laid out yet.
pub(in crate::app) fn menu_point(kind: MenuKind, spot: &ui::Spot, pressed: Point<Pixels>) -> Point<Pixels> {
    let Some(button) = spot.get() else { return pressed };
    let gap = px(6.);
    if opens_upward(kind) {
        point(button.right(), button.top() - gap)
    } else if kind == MenuKind::App {
        point(button.right(), button.bottom() + gap)
    } else {
        point(button.left(), button.bottom() + gap)
    }
}

impl AlptraApp {
    pub(super) fn open_menu(&mut self, kind: MenuKind, at: Point<Pixels>, cx: &mut Context<Self>) {
        if self.tv.menu.is_some_and(|m| m.kind == kind) {
            self.close_menu(cx);
            return;
        }
        if let Some((closed, when)) = self.tv.menu_dismissed.take() {
            if closed == kind && when.elapsed() < DISMISSED_BY_PRESS {
                return;
            }
        }
        if kind == MenuKind::NumberPad {
            self.tv.entry.clear();
            self.tv.entry.pad_open = true;
        }
        self.tv.menu = Some(OpenMenu { kind, at });
        self.tv.menu_sub = None;
        self.tv.menu_cursor = None;
        self.tv.menu_sub_cursor = None;
        self.tv.menu_bounds.set(None);
        self.show_controls(None, cx);
        cx.notify();
    }

    /// The country or language page's search field; made, and given the keyboard, as the page opens.
    fn metadata_input(&mut self, window: &mut Window, cx: &mut Context<Self>) -> gpui::Entity<super::text_input::TextInput> {
        if let Some((input, _)) = &self.tv.metadata_input {
            return input.clone();
        }
        let selection = glass::selection();
        let input = cx.new(|cx| {
            let mut input = super::text_input::TextInput::new(window, cx).with_placeholder(t("Search")).max_chars(40);
            input.set_selection_color(selection);
            input
        });
        let subscription = cx.subscribe(&input, |app, input, event, cx| {
            if *event == super::text_input::TextInputEvent::Changed {
                app.tv.metadata_query = input.read(cx).text().to_owned();
                cx.notify();
            }
        });
        input.read(cx).focus(window);
        self.tv.metadata_query.clear();
        self.tv.metadata_input = Some((input.clone(), subscription));
        input
    }

    pub(super) fn close_menu(&mut self, cx: &mut Context<Self>) {
        self.tv.metadata_input = None;
        self.tv.metadata_query.clear();
        if let Some(menu) = self.tv.menu.take() {
            if menu.kind == MenuKind::NumberPad {
                self.tv.entry.pad_open = false;
                self.tv.entry.clear();
            }
            self.tv.menu_row = None;
            self.tv.menu_sub = None;
            self.tv.menu_cursor = None;
            self.tv.menu_sub_cursor = None;
            cx.notify();
        }
    }

    /// The open menu over the television page; the gear's has its own layer over every page.
    pub(super) fn menu_layer(&mut self, palette: &Palette, window: &mut Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        self.tv.menu.filter(|m| m.kind != MenuKind::App)?;
        self.menu_sheet_layer(palette, window, cx)
    }

    /// The gear's menu, laid over whatever page is up.
    pub(super) fn app_menu_layer(&mut self, palette: &Palette, window: &mut Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        self.tv.menu.filter(|m| m.kind == MenuKind::App)?;
        self.menu_sheet_layer(palette, window, cx)
    }

    fn menu_sheet_layer(&mut self, palette: &Palette, window: &mut Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        let menu = self.tv.menu?;
        let upward = opens_upward(menu.kind);
        let weak = cx.entity().downgrade();
        let choose = move |action: MenuAction, window: &mut Window, cx: &mut gpui::App| {
            let _ = weak.update(cx, |app, cx| app.menu_chosen(action, window, cx));
        };
        let scroll = ui::kept_scroll(SharedString::from(format!("menu-{:?}", menu.kind)), window, cx);
        let room = ui::menu_room(menu.at, upward, window);
        let mut sub = None;
        let follow = std::mem::take(&mut self.tv.menu_follow);
        let cursor = self.tv.menu_cursor;
        let card = if menu.kind == MenuKind::NumberPad {
            self.number_pad(palette, cx)
        } else if menu.kind == MenuKind::MultiView {
            let mut entries = self.multiview_entries();
            focus_entry(&mut entries, cursor, follow.then_some(&scroll));
            let choose = move |choice: TileChoice, window: &mut Window, cx: &mut gpui::App| choose(MenuAction::MultiView(choice), window, cx);
            menu_card(None, entries, &scroll, room, palette, choose).into_any_element()
        } else {
            let header = matches!(menu.kind, MenuKind::Countries | MenuKind::Languages).then(|| {
                let input = self.metadata_input(window, cx);
                super::text_input::field(&input, palette, window, cx).w_full().into_any_element()
            });
            let mut entries = self.menu_entries(menu.kind);
            sub = self.submenu_layer(menu.kind, &entries, room, follow, palette, window, cx);
            focus_entry(&mut entries, cursor, follow.then_some(&scroll));
            menu_card(header, entries, &scroll, room, palette, choose).into_any_element()
        };
        if sub.is_none() {
            self.tv.menu_sub_bounds.set(None);
        }
        let sub_bounds = self.tv.menu_sub_bounds.clone();
        let close = cx.listener(move |app, event: &MouseDownEvent, _, cx| {
            // A press on the submenu is not outside the menu.
            if sub_bounds.get().is_some_and(|b| b.contains(&event.position)) {
                return;
            }
            app.tv.menu_dismissed = app.tv.menu.map(|m| (m.kind, std::time::Instant::now()));
            app.close_menu(cx);
        });
        let drawn = self.tv.menu_bounds.clone();
        let main = deferred(
            anchored()
                .position(menu.at)
                .anchor(if upward {
                    Corner::BottomRight
                } else if menu.kind == MenuKind::App {
                    Corner::TopRight
                } else {
                    Corner::TopLeft
                })
                .snap_to_window_with_margin(px(8.))
                .child(
                    div()
                        .id("menu")
                        .relative()
                        .occlude()
                        .on_mouse_down_out(close)
                        .child(canvas(move |b, _, _| drawn.set(Some(b)), |_, _, _, _| {}).absolute().inset_0())
                        .child(card),
                ),
        )
        .with_priority(1)
        .into_any_element();
        Some(match sub {
            Some(sub) => div().child(main).child(sub).into_any_element(),
            None => main,
        })
    }

    /// The open submenu, on its own layer beside the menu: to its right where there is room, else to its
    /// left, level with the row that opened it. Placed from where the menu was last drawn.
    fn submenu_layer(
        &mut self,
        kind: MenuKind,
        entries: &[MenuEntry<MenuAction>],
        room: Pixels,
        follow: bool,
        palette: &Palette,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let (mut sub_entries, row_top) = self.menu_submenu(kind, entries, room)?;
        let menu = self.tv.menu_bounds.get()?;
        let weak = cx.entity().downgrade();
        let choose = move |action: MenuAction, window: &mut Window, cx: &mut gpui::App| {
            let _ = weak.update(cx, |app, cx| app.menu_chosen(action, window, cx));
        };
        let gap = px(4.);
        let wide = px(300.);
        let right = window.viewport_size().width - menu.right() - px(8.) > wide;
        let top = menu.top() + row_top - px(6.);
        let (at, corner) = if right {
            (point(menu.right() + gap, top), Corner::TopLeft)
        } else {
            (point(menu.left() - gap, top), Corner::TopRight)
        };
        let sub_room = ui::menu_room(point(at.x, px(8.)), false, window);
        let scroll = ui::kept_scroll(SharedString::from("menu-sub"), window, cx);
        focus_entry(&mut sub_entries, self.tv.menu_sub_cursor, follow.then_some(&scroll));
        let drawn = self.tv.menu_sub_bounds.clone();
        Some(
            deferred(
                anchored().position(at).anchor(corner).snap_to_window_with_margin(px(8.)).child(
                    div()
                        .id("menu-sub")
                        .relative()
                        .occlude()
                        .child(canvas(move |b, _, _| drawn.set(Some(b)), |_, _, _, _| {}).absolute().inset_0())
                        .child(menu_card(None, sub_entries, &scroll, sub_room, palette, choose)),
                ),
            )
            .with_priority(2)
            .into_any_element(),
        )
    }

    fn menu_entries(&self, kind: MenuKind) -> Vec<MenuEntry<MenuAction>> {
        let mut entries = Vec::new();
        match kind {
            MenuKind::More => {
                entries.push(MenuEntry::heading(t("Aspect ratio")));
                for (index, label) in ASPECT_CHOICES.iter().enumerate() {
                    let index = index as i32;
                    entries.push(MenuEntry::choice(t_owned(label), self.tv.settings.aspect == index, MenuAction::Aspect(index)));
                }
                entries.push(MenuEntry::separator());
                if !self.tv.current_is_iptv() && self.tv.current.is_some() {
                    entries.push(
                        MenuEntry::choice(t("Teletext"), self.teletext.open, MenuAction::Teletext)
                            .hint(self.tv.shortcuts.describe(Shortcut::Teletext)),
                    );
                }
                entries.push(
                    MenuEntry::choice(t("Window without a frame"), self.shape.frameless, MenuAction::Frameless)
                        .hint(self.tv.shortcuts.describe(Shortcut::Frameless)),
                );
                entries.push(MenuEntry::separator());
                entries.push(MenuEntry::with_icon(t("All settings..."), Some("gear"), MenuAction::Settings(None)));
                entries.push(MenuEntry::with_icon(t("Support Alptra TV..."), Some("heart"), MenuAction::Settings(Some(super::settings::SUPPORT_GROUP))));
            }
            MenuKind::Tracks if self.youtube_track_entries(&mut entries) => {}
            MenuKind::Tracks => {
                let player = self.tv.player.as_ref().map(|p| &p.player);
                let tracks = player.map(|p| p.audio_tracks()).unwrap_or_default();
                if !tracks.is_empty() {
                    entries.push(MenuEntry::heading(t("Audio")));
                }
                for (index, track) in tracks.iter().enumerate() {
                    let name = track_name(track.language.as_deref(), track.title.as_deref(), &track.codec, track.channels, index);
                    let on = self.tv.audio_track.map_or(index == 0, |at| at == track.index);
                    entries.push(MenuEntry::choice(name, on, MenuAction::AudioTrack(track.index)));
                }
                let subtitles = player.map(|p| p.subtitle_tracks()).unwrap_or_default();
                if !subtitles.is_empty() {
                    if !entries.is_empty() {
                        entries.push(MenuEntry::separator());
                    }
                    entries.push(MenuEntry::heading(t("Subtitles")));
                    let visible = self.subtitles.visible;
                    entries.push(MenuEntry::choice(t("Off"), !visible, MenuAction::SubtitleTrack(None)));
                    let open = player.and_then(|p| p.subtitle_track());
                    for (index, track) in subtitles.iter().enumerate() {
                        let name = track_name(track.language.as_deref(), track.title.as_deref(), &track.codec, 0, index);
                        let on = visible && open == Some(track.index);
                        entries.push(MenuEntry::choice(name, on, MenuAction::SubtitleTrack(Some(track.index))));
                    }
                }
                if entries.is_empty() {
                    entries.push(MenuEntry::heading(t("No tracks yet")));
                }
            }
            MenuKind::Lists => {
                entries.push(MenuEntry::heading(t("My lists")));
                for list in &self.tv.lists.custom_lists {
                    let on = self.tv.source == ListSource::Custom && self.tv.custom_list == list.id;
                    entries.push(MenuEntry::choice(format!("{}  ({})", list.name, list.count), on, MenuAction::CustomList(list.id)));
                }
                entries.push(MenuEntry::separator());
                entries.push(MenuEntry::with_icon(t("New list..."), Some("plus"), MenuAction::NewList(Vec::new())));
                let shown = self.tv.lists.custom_lists.iter().find(|l| self.tv.source == ListSource::Custom && l.id == self.tv.custom_list);
                if let Some(list) = shown {
                    entries.push(MenuEntry::with_icon(f("Rename {0}...", &[&list.name]), Some("pencil"), MenuAction::RenameList(list.id, list.name.clone())));
                    entries.push(MenuEntry::with_icon(f("Delete {0}...", &[&list.name]), Some("trash"), MenuAction::DeleteList(list.id, list.name.clone())));
                }
                entries.push(MenuEntry::separator());
                entries.push(MenuEntry::with_icon(t("Channel manager"), Some("list"), MenuAction::ChannelManager));
            }
            MenuKind::Filters => {
                let view = &self.tv.view;
                let source = self.tv.source;
                for kind in KindFilter::EVERY {
                    entries.push(MenuEntry::choice(kind.label(), view.filter == kind, MenuAction::Kind(kind)));
                }
                if source == ListSource::Satellite || source.combined() {
                    entries.push(MenuEntry::separator());
                    entries.push(MenuEntry::heading(t("Category")));
                    let all = alptra_engine::catalog::category_codes::ALL;
                    entries.push(MenuEntry::choice(t("All categories"), view.category == all, MenuAction::Category(all)));
                    for category in &self.tv.lists.categories {
                        entries.push(MenuEntry::choice(
                            category.name.clone(),
                            view.category == category.code,
                            MenuAction::Category(category.code),
                        ));
                    }
                    self.category_commands(&mut entries);
                }
                if source != ListSource::Satellite && !self.tv.lists.sources.is_empty() {
                    entries.push(MenuEntry::separator());
                    entries.push(MenuEntry::heading(t("Playlist")));
                    entries.push(MenuEntry::choice(t("All"), view.iptv_source.is_none(), MenuAction::Playlist(None)));
                    for source in &self.tv.lists.sources {
                        entries.push(MenuEntry::choice(
                            t_owned(&source.name),
                            view.iptv_source == Some(source.id),
                            MenuAction::Playlist(Some(source.id)),
                        ));
                    }
                    let mut groups: Vec<String> = self
                        .tv
                        .lists
                        .iptv
                        .iter()
                        .filter_map(|row| row.iptv.as_ref())
                        .filter(|c| view.iptv_source.is_none_or(|id| c.source_id == id))
                        .map(|c| c.group.clone())
                        .collect();
                    groups.sort_by_key(|g| g.to_lowercase());
                    groups.dedup();
                    entries.push(MenuEntry::separator());
                    let summary = |set: &std::collections::BTreeSet<String>, all: &str, name: &dyn Fn(&str) -> String| match set.len() {
                        0 => all.to_owned(),
                        1 | 2 => set.iter().map(|code| name(code)).collect::<Vec<_>>().join(", "),
                        n => f("{0} selected", &[&n]),
                    };
                    let country = summary(&view.countries, t("All countries"), &|code: &str| super::settings::iptv::country_name(code));
                    let language = summary(&view.languages, t("All languages"), &|code: &str| metadata_language_name(code));
                    entries.push(
                        MenuEntry::with_icon(format!("{}: {country}", t("Country")), Some("globe"), MenuAction::Page(MenuKind::Countries)).hint("›"),
                    );
                    entries.push(
                        MenuEntry::with_icon(format!("{}: {language}", t("Language")), Some("message-circle"), MenuAction::Page(MenuKind::Languages))
                            .hint("›"),
                    );
                    entries.push(MenuEntry::separator());
                    entries.push(MenuEntry::heading(t("Groups")));
                    entries.push(MenuEntry::choice(rows::group_name(None), view.iptv_group.is_none(), MenuAction::Group(None)));
                    for group in groups {
                        let on = view.iptv_group.as_deref() == Some(group.as_str());
                        entries.push(MenuEntry::choice(rows::group_name(Some(&group)), on, MenuAction::Group(Some(group))));
                    }
                    entries.push(MenuEntry::separator());
                    if let Some(selected) = view.iptv_group.clone() {
                        let mut sources: Vec<i64> = self
                            .tv
                            .lists
                            .iptv
                            .iter()
                            .filter_map(|row| row.iptv.as_ref())
                            .filter(|c| c.group == selected && view.iptv_source.is_none_or(|id| c.source_id == id))
                            .map(|c| c.source_id)
                            .collect();
                        sources.dedup();
                        let label = f("Hide group {0}", &[&rows::group_name(Some(&selected))]);
                        entries.push(MenuEntry::with_icon(label, Some("eye-off"), MenuAction::HideIptvGroup(sources, selected)));
                    }
                    entries.push(MenuEntry::with_icon(t("IPTV groups..."), Some("list"), MenuAction::Settings(Some(IPTV_GROUPS_GROUP))));
                    entries.push(MenuEntry::with_icon(t("Manual channels..."), Some("plus"), MenuAction::Settings(Some(MANUAL_IPTV_GROUP))));
                    entries.push(MenuEntry::with_icon(t("Playlists..."), Some("gear"), MenuAction::Settings(Some(IPTV_GROUP))));
                }
                entries.push(MenuEntry::separator());
                entries.push(MenuEntry::with_icon(t("Clear filters"), Some("filter-x"), MenuAction::ClearFilters));
            }
            MenuKind::Countries | MenuKind::Languages => {
                let language = kind == MenuKind::Languages;
                let title = if language { t("Language") } else { t("Country") };
                entries.push(MenuEntry::with_icon(title, Some("arrow-left"), MenuAction::Page(MenuKind::Filters)));
                entries.push(MenuEntry::separator());
                let view = &self.tv.view;
                let chosen = if language { &view.languages } else { &view.countries };
                let mut counts: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
                for channel in self.internet_rows_shown().filter_map(|row| row.iptv.as_ref()) {
                    if language {
                        let codes = channel.languages();
                        if codes.is_empty() {
                            *counts.entry(String::new()).or_default() += 1;
                        }
                        for code in codes {
                            *counts.entry(code.to_owned()).or_default() += 1;
                        }
                    } else {
                        *counts.entry(channel.country().unwrap_or_default()).or_default() += 1;
                    }
                }
                // Chosen entries stay listed so they can be unticked, even with no channel left.
                for code in chosen {
                    counts.entry(code.clone()).or_default();
                }
                let name = |code: &str| if language { metadata_language_name(code) } else { super::settings::iptv::country_name(code) };
                let mut listed: Vec<(String, String, usize)> = counts.into_iter().map(|(code, n)| (name(&code), code, n)).collect();
                // The ones with none last, the rest by name.
                listed.sort_by(|a, b| (a.1.is_empty(), a.0.to_lowercase()).cmp(&(b.1.is_empty(), b.0.to_lowercase())));
                let query = self.tv.metadata_query.trim().to_lowercase();
                for (shown, code, count) in listed {
                    let on = chosen.contains(&code);
                    if !query.is_empty() && !on && !shown.to_lowercase().contains(&query) && !code.to_lowercase().contains(&query) {
                        continue;
                    }
                    entries.push(MenuEntry::choice(format!("{shown}  ({count})"), on, MenuAction::Metadata(language, code)));
                }
            }
            MenuKind::Groups => {
                let view = &self.tv.view;
                let source = self.tv.source;
                if source == ListSource::Satellite || source.combined() {
                    let all = alptra_engine::catalog::category_codes::ALL;
                    entries.push(MenuEntry::choice(t("All categories"), view.category == all, MenuAction::Category(all)));
                    for category in &self.tv.lists.categories {
                        let on = view.category == category.code;
                        entries.push(MenuEntry::choice(category.name.clone(), on, MenuAction::Category(category.code)));
                    }
                    self.category_commands(&mut entries);
                }
                if source != ListSource::Satellite && !self.tv.lists.sources.is_empty() {
                    if !entries.is_empty() {
                        entries.push(MenuEntry::separator());
                        entries.push(MenuEntry::heading(t("Groups")));
                    }
                    entries.push(MenuEntry::choice(rows::group_name(None), view.iptv_group.is_none(), MenuAction::Group(None)));
                    for (label, group) in self.chip_groups().iter() {
                        let on = view.iptv_group.as_deref() == Some(group.as_str());
                        entries.push(MenuEntry::choice(label.clone(), on, MenuAction::Group(Some(group.clone()))));
                    }
                }
            }
            MenuKind::Channel => {
                let Some(row) = self.tv.menu_row.clone() else { return entries };
                entries.push(MenuEntry::with_icon(t("Watch"), Some("play"), MenuAction::OpenRow(row.clone())));
                let label = if row.favourite { t("Remove from favourites") } else { t("Add to favourites") };
                entries.push(
                    MenuEntry::with_icon(label, Some(if row.favourite { "star-fill" } else { "star" }), MenuAction::Favourite(row.clone(), !row.favourite))
                        .hint(self.tv.shortcuts.describe(Shortcut::Favourite)),
                );
                self.youtube_channel_entries(&row, &mut entries);
                entries.push(MenuEntry::separator());
                self.channel_menu_entries(&row, &mut entries);
                entries.push(MenuEntry::separator());
                entries.push(MenuEntry::with_icon(t("Channel manager"), Some("list"), MenuAction::ChannelManager));
            }
            MenuKind::ChannelLists | MenuKind::ChannelCategories | MenuKind::ChannelInternet | MenuKind::ChannelSource => {
                return self.channel_page_entries(kind);
            }
            MenuKind::App => self.app_entries(&mut entries),
            MenuKind::NumberPad | MenuKind::MultiView => {}
            MenuKind::Quality if self.platform_quality_on_screen() => self.platform_quality_entries(&mut entries),
            MenuKind::Quality => self.youtube_quality_entries(&mut entries),
        }
        entries
    }

    /// The open submenu's entries and where its row starts in the menu, if one is open.
    fn menu_submenu(&self, kind: MenuKind, entries: &[MenuEntry<MenuAction>], room: Pixels) -> Option<(Vec<MenuEntry<MenuAction>>, Pixels)> {
        let height = self.tv.menu_sub?;
        if kind != MenuKind::Quality || self.platform_quality_on_screen() {
            return None;
        }
        let index = entries.iter().position(|e| matches!(e.action, Some(MenuAction::QualityGroup(h)) if h == height))?;
        let sub = self.youtube_quality_pictures(height);
        let top = ui::menu_row_top(entries, index).min(room);
        (!sub.is_empty()).then_some((sub, top))
    }

    /// The open menu's rows as the keys walk them; none for the number pad, which has its own keys.
    fn key_entries(&self, kind: MenuKind) -> Option<Vec<MenuEntry<MenuAction>>> {
        match kind {
            MenuKind::NumberPad => None,
            MenuKind::MultiView => Some(self.multiview_entries().into_iter().map(|e| e.map(MenuAction::MultiView)).collect()),
            _ => Some(self.menu_entries(kind)),
        }
    }

    /// Keys while a menu is open; true when the menu handled the key.
    pub(super) fn menu_key(&mut self, key: &str, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some(menu) = self.tv.menu else { return false };
        let Some(entries) = self.key_entries(menu.kind) else { return false };
        let sub_entries = |app: &Self| app.menu_submenu(menu.kind, &entries, px(f32::MAX)).map(|(sub, _)| sub);
        let mut inside = self.tv.menu_sub_cursor.is_some().then(|| sub_entries(self)).flatten();
        if inside.is_none() {
            self.tv.menu_sub_cursor = None;
        }
        let at = self.tv.menu_cursor.filter(|&i| entries.get(i).is_some_and(MenuEntry::walkable));
        let opener = at.filter(|&i| entries[i].opens).and_then(|i| entries[i].action.clone());
        match key {
            "up" | "down" => {
                let by = if key == "up" { -1 } else { 1 };
                if let Some(sub) = &inside {
                    self.tv.menu_sub_cursor = walk_entries(sub, self.tv.menu_sub_cursor, by);
                } else {
                    self.tv.menu_cursor = walk_entries(&entries, at, by);
                    // A row with a submenu shows it, as the pointer over it does.
                    match self.tv.menu_cursor.filter(|&i| entries[i].opens).and_then(|i| entries[i].action.clone()) {
                        Some(action) => self.menu_chosen(action, window, cx),
                        None => self.tv.menu_sub = None,
                    }
                }
            }
            "right" | "enter" | "space" if inside.is_none() && opener.is_some() => {
                if let Some(action) = opener {
                    self.menu_chosen(action, window, cx);
                }
                inside = sub_entries(self);
                self.tv.menu_sub_cursor = inside.as_ref().and_then(|sub| walk_entries(sub, None, 1));
            }
            "enter" | "space" => {
                let chosen = match (&inside, at) {
                    (Some(sub), _) => self.tv.menu_sub_cursor.and_then(|i| sub.get(i)).and_then(|e| e.action.clone()),
                    (None, Some(i)) => entries[i].action.clone(),
                    (None, None) => {
                        self.tv.menu_cursor = walk_entries(&entries, None, 1);
                        None
                    }
                };
                if let Some(action) = chosen {
                    self.menu_chosen(action, window, cx);
                    // A page of the menu starts its own walk.
                    if self.tv.menu.is_some_and(|m| m.kind != menu.kind) {
                        self.tv.menu_cursor = None;
                        self.tv.menu_sub_cursor = None;
                    }
                }
            }
            "left" | "escape" if inside.is_some() => self.tv.menu_sub_cursor = None,
            "left" | "right" => {}
            _ => return false,
        }
        self.tv.menu_follow = true;
        cx.notify();
        true
    }

    fn menu_chosen(&mut self, action: MenuAction, window: &mut Window, cx: &mut Context<Self>) {
        if let MenuAction::Page(kind) = action {
            if self.tv.metadata_input.take().is_some() {
                self.tv.metadata_query.clear();
                window.focus(&self.tv.focus);
            }
            return self.open_channel_page(kind, cx);
        }
        if let MenuAction::QualityGroup(height) = action {
            if self.tv.menu_sub != Some(height) {
                self.tv.menu_sub = Some(height);
                self.tv.menu_sub_cursor = None;
                cx.notify();
            }
            return;
        }
        if let MenuAction::Metadata(language, code) = action {
            return self.toggle_metadata_filter(language, code, cx);
        }
        self.close_menu(cx);
        window.focus(&self.tv.focus);
        match action {
            MenuAction::Aspect(aspect) => self.set_aspect(aspect, cx),
            MenuAction::Settings(group) => self.open_settings_at(group, cx),
            MenuAction::AudioTrack(index) => self.choose_audio(index, cx),
            MenuAction::SubtitleTrack(index) => self.choose_subtitles(index, cx),
            MenuAction::Teletext => self.toggle_teletext(cx),
            MenuAction::CustomList(id) => self.show_custom_list(id, cx),
            MenuAction::Kind(kind) => self.set_kind_filter(kind, cx),
            MenuAction::Category(code) => self.set_category(code, cx),
            MenuAction::Playlist(source) => self.set_iptv_source(source, cx),
            MenuAction::Group(group) => self.set_iptv_group(group, cx),
            MenuAction::ClearFilters => self.clear_filters(cx),
            MenuAction::Rename(row) => self.rename_list_channel(row, window, cx),
            MenuAction::Remove(row) => self.remove_list_channel(row, window, cx),
            MenuAction::ChannelManager => self.open_manager(window, cx),
            MenuAction::OpenRow(row) => self.open_channel(row, "list", cx),
            MenuAction::Favourite(row, wanted) => self.set_favourite(&row, wanted, cx),
            MenuAction::Youtube(choice) => self.youtube_menu_chosen(choice, cx),
            MenuAction::PlatformHeight(height) => self.choose_platform_height(height, cx),
            MenuAction::Frameless => self.toggle_frameless(window, cx),
            MenuAction::MultiView(choice) => self.multiview_chosen(choice, cx),
            MenuAction::MoveIptv(row, how) => self.move_iptv_row(row, how, cx),
            MenuAction::Page(_) | MenuAction::Metadata(..) | MenuAction::QualityGroup(_) => {}
            MenuAction::InCustomList(row, list, name, add) => self.set_in_custom_list(row, list, name, add, cx),
            MenuAction::NewList(keys) => self.ask_list_name(keys, window, cx),
            MenuAction::RenameList(id, name) => self.ask_rename_list(id, name, window, cx),
            MenuAction::DeleteList(id, name) => self.ask_delete_list(id, name, window, cx),
            MenuAction::ToggleCategory(row, code) => self.toggle_category(row, code, cx),
            MenuAction::NewCategory(row) => self.ask_new_category(row, window, cx),
            MenuAction::DeleteCategory(code, name) => self.ask_delete_category(code, name, window, cx),
            MenuAction::WatchSatellite(row) => self.watch_from_satellite(row, cx),
            MenuAction::WatchInternet(row, channel) => self.watch_over_internet(row, channel.map(|c| *c), cx),
            MenuAction::SearchInternet(row, keep) => self.ask_internet_search(row, keep, window, cx),
            MenuAction::ChooseBackup(row, channel, none) => self.choose_backup(row, channel.map(|c| *c), none, cx),
            MenuAction::MoveCustom(row, how) => self.move_in_custom_list(row, how, cx),
            MenuAction::MoveSatellite(row, delta) => self.move_row_by(row, delta, cx),
            MenuAction::HideIptv(row) => self.hide_iptv_channel(row, cx),
            MenuAction::HideIptvGroup(sources, group) => self.hide_iptv_group(sources, group, cx),
            MenuAction::Go(to) => self.go_to(to, window, cx),
            MenuAction::Pip => self.toggle_pip(window, cx),
            MenuAction::FullScreen => self.toggle_fullscreen(window, cx),
            MenuAction::Tour => {
                self.close_settings(cx);
                self.show_tour(super::tour::deck(), None, None, cx);
            }
        }
    }

    /// The gear's menu: the pages without a tab, what runs in the background, the window's shapes, help.
    fn app_entries(&self, entries: &mut Vec<MenuEntry<MenuAction>>) {
        use super::chrome::Destination;
        let keys = &self.tv.shortcuts;
        entries.push(MenuEntry::with_icon(t("Settings"), Some("gear"), MenuAction::Go(Destination::Settings)).hint(keys.describe(Shortcut::Settings)));
        entries.push(
            MenuEntry::with_icon(t("Channel manager"), Some("list-ordered"), MenuAction::Go(Destination::Manager))
                .hint(keys.describe(Shortcut::ChannelManager)),
        );
        entries.push(MenuEntry::separator());
        let mut sharing = MenuEntry::with_icon(t("Receiver sharing"), Some("radio-tower"), MenuAction::Settings(Some(SHARING_GROUP)));
        sharing.checked = self.sharing;
        entries.push(sharing);
        let mut sync = MenuEntry::with_icon(t("Sync"), Some(if self.sync_running() { "cloud" } else { "cloud-off" }), MenuAction::Settings(Some(SYNC_GROUP)));
        sync.checked = self.sync_running();
        entries.push(sync);
        entries.push(MenuEntry::separator());
        if self.setup.is_none() {
            entries.push(MenuEntry::choice(t("Picture in picture"), self.shape.pip, MenuAction::Pip).hint(keys.describe(Shortcut::Pip)));
            entries.push(MenuEntry::choice(t("Window without a frame"), self.shape.frameless, MenuAction::Frameless).hint(keys.describe(Shortcut::Frameless)));
            entries.push(MenuEntry::choice(t("Full screen"), self.tv.was_fullscreen, MenuAction::FullScreen).hint(keys.describe(Shortcut::FullScreen)));
            entries.push(MenuEntry::separator());
        }
        entries.push(MenuEntry::with_icon(t("Open the tour"), Some("circle-help"), MenuAction::Tour));
    }

    /// The pad's sheet: the number so far and its channel, the keys, and Go.
    fn number_pad(&self, palette: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let highest = self.highest_number();
        let (digits, rest) = number_entry::slots(self.tv.entry.typed(), number_entry::longest(highest));
        let name = self.tv.entry.value().and_then(|n| self.row_by_number(n)).map(|r| r.name).unwrap_or_default();
        let weak = cx.entity().downgrade();
        let key_fill = palette.layer;
        let key_hover = glass::sheet_hover(palette);
        let key = |id: &'static str, label: Option<&'static str>, name: Option<&'static str>, tooltip: Option<&str>, pad: PadKey| {
            let weak = weak.clone();
            let press = move |_: &gpui::ClickEvent, _: &mut Window, cx: &mut gpui::App| {
                let _ = weak.update(cx, |app, cx| app.pad_key(pad, cx));
            };
            let base = div()
                .id(id)
                .w(px(68.))
                .h(px(44.))
                .flex()
                .items_center()
                .justify_center()
                .rounded(px(ui::RADIUS_CONTROL))
                .cursor_pointer()
                .bg(key_fill)
                .border_1()
                .border_color(glass::hairline(palette))
                .hover(move |s| s.bg(key_hover))
                .on_click(press);
            match name {
                Some(name) => base
                    .when_some(tooltip.map(str::to_owned), |s, text| s.tooltip(tip(text, *palette)))
                    .child(icon(name, 16.))
                    .into_any_element(),
                None => base.text_size(px(18.)).font_weight(FontWeight::SEMIBOLD).child(label.unwrap_or_default()).into_any_element(),
            }
        };
        const DIGITS: [(&str, &str, u32); 10] = [
            ("pad-1", "1", 1),
            ("pad-2", "2", 2),
            ("pad-3", "3", 3),
            ("pad-4", "4", 4),
            ("pad-5", "5", 5),
            ("pad-6", "6", 6),
            ("pad-7", "7", 7),
            ("pad-8", "8", 8),
            ("pad-9", "9", 9),
            ("pad-0", "0", 0),
        ];
        let mut grid = div().flex().flex_wrap().gap(px(8.)).w(px(220.));
        for (id, label, digit) in &DIGITS[..9] {
            grid = grid.child(key(id, Some(label), None, None, PadKey::Digit(*digit)));
        }
        grid = grid
            .child(key("pad-clear", None, Some("filter-x"), Some(t("Clear")), PadKey::Clear))
            .child(key(DIGITS[9].0, Some(DIGITS[9].1), None, None, PadKey::Digit(0)))
            .child(key("pad-back", None, Some("delete-left"), Some(t("Backspace")), PadKey::Back));
        let typed = self.tv.entry.active();
        let go_weak = weak.clone();
        let cancel_weak = weak;
        ui::menu_sheet(palette)
            .w(px(256.))
            .p(px(14.))
            .rounded(px(ui::RADIUS_PANEL))
            .font_family(super::FONT)
            .gap(px(12.))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(ui::section_heading(t("Channel number"), palette))
            .child(
                div()
                    .h(px(64.))
                    .px(px(14.))
                    .rounded(px(ui::RADIUS_CARD))
                    .bg(palette.well)
                    .border_1()
                    .border_color(glass::edge(palette))
                    .flex()
                    .flex_col()
                    .justify_center()
                    .child(
                        div()
                            .flex()
                            .text_size(px(24.))
                            .font_weight(FontWeight::BOLD)
                            .child(digits)
                            .child(div().text_color(palette.text_tertiary).child(rest)),
                    )
                    .child(div().h(px(18.)).truncate().text_size(px(12.)).text_color(palette.text_secondary).child(name)),
            )
            .child(grid)
            .child(
                div()
                    .flex()
                    .gap(px(8.))
                    .child(ui::secondary_button("pad-cancel", t("Cancel"), palette).flex_1().on_click(move |_, _, cx| {
                        let _ = cancel_weak.update(cx, |app, cx| app.pad_key(PadKey::Cancel, cx));
                    }))
                    .child(
                        ui::button("pad-go", t("Go"), ui::ButtonKind::Primary, Some("play"), palette)
                            .flex_1()
                            .when(!typed, |s| s.opacity(ui::DISABLED))
                            .on_click(move |_, _, cx| {
                                let _ = go_weak.update(cx, |app, cx| app.pad_key(PadKey::Go, cx));
                            }),
                    ),
            )
            .into_any_element()
    }
}

/// The next row the keys land on from `at`, `by` rows on; from none, the checked row or the first.
fn walk_entries<A>(entries: &[MenuEntry<A>], at: Option<usize>, by: i32) -> Option<usize> {
    let live: Vec<usize> = entries.iter().enumerate().filter(|(_, e)| e.walkable()).map(|(i, _)| i).collect();
    let (first, last) = (*live.first()?, *live.last()?);
    Some(match at.and_then(|a| live.iter().position(|&i| i == a)) {
        Some(p) => live[(p as i32 + by).clamp(0, live.len() as i32 - 1) as usize],
        None => live.iter().copied().find(|&i| entries[i].checked).unwrap_or(if by > 0 { first } else { last }),
    })
}

/// Marks the row the keys are on, and scrolls to it when they just moved.
fn focus_entry<A>(entries: &mut [MenuEntry<A>], cursor: Option<usize>, follow: Option<&gpui::ScrollHandle>) {
    let Some(index) = cursor.filter(|&i| i < entries.len()) else { return };
    entries[index].focused = true;
    if let Some(scroll) = follow {
        ui::follow_menu_row(scroll, entries, index);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn track_names() {
        let _turn = crate::i18n::TURN.lock().unwrap_or_else(|e| e.into_inner());
        crate::i18n::set_language(crate::i18n::ENGLISH);
        assert_eq!(track_name(Some("tur"), None, "mp2", 2, 0), "Turkish (MP2, Stereo)");
        assert_eq!(track_name(Some("und"), Some("Commentary"), "aac", 6, 1), "Commentary (AAC, 5.1)");
        assert_eq!(track_name(None, None, "", 0, 2), "Track 3");
    }
}
