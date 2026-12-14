//! Channel menu pages: user lists, categories and source; creating, renaming and deleting lists and categories.

use std::collections::HashSet;

use alptra_engine::catalog::categories::CategoryEditor;
use alptra_engine::catalog::EditResult;
use alptra_engine::iptv::channel_match::ChannelMatch;
use alptra_engine::iptv::models::IptvChannel;
use alptra_engine::iptv::store::IptvStore;
use alptra_engine::iptv::IptvMove;
use gpui::{Context, Window};

use super::manager::{Dialog, Field, Purpose};
use super::menus::MenuAction;
use super::rows::{self, ListSource, Row};
use super::settings::{IPTV_GROUP, IPTV_GROUPS_GROUP};
use super::tv::{self, MenuKind, Severity};
use super::ui::MenuEntry;
use super::AlptraApp;
use crate::i18n::{f, t};

/// What a page of the channel menu reads once as it opens.
#[derive(Default)]
pub struct ChannelPage {
    /// The lists holding the channel.
    pub holding: HashSet<i64>,
    /// The channel's name on the internet lists, the preferred country first.
    pub variants: Vec<IptvChannel>,
    /// Its internet source chosen by hand: the playlist and the name, empty for none.
    pub chosen: Option<(i64, String)>,
}

impl AlptraApp {
    /// The channel menu's own entries, after Watch and the favourite, as the list shown allows.
    pub(super) fn channel_menu_entries(&self, row: &Row, entries: &mut Vec<MenuEntry<MenuAction>>) {
        let source = self.tv.source;
        let satellite = row.iptv.is_none();
        let page = |label: &str, icon: &'static str, kind: MenuKind| MenuEntry::with_icon(label, Some(icon), MenuAction::Page(kind)).hint("›");
        match source {
            ListSource::Custom => {
                entries.push(MenuEntry::with_icon(t("Move up"), Some("chevron-up"), MenuAction::MoveCustom(row.clone(), IptvMove::Up)));
                entries.push(MenuEntry::with_icon(t("Move down"), Some("chevron-down"), MenuAction::MoveCustom(row.clone(), IptvMove::Down)));
                entries.push(MenuEntry::with_icon(t("Move to the top"), Some("arrow-up-to-line"), MenuAction::MoveCustom(row.clone(), IptvMove::Top)));
                entries.push(MenuEntry::with_icon(
                    t("Move to the bottom"),
                    Some("arrow-down-to-line"),
                    MenuAction::MoveCustom(row.clone(), IptvMove::Bottom),
                ));
                entries.push(MenuEntry::separator());
                entries.push(MenuEntry::with_icon(t("Remove from this list"), Some("minus"), MenuAction::Remove(row.clone())));
                if satellite {
                    entries.push(MenuEntry::separator());
                    entries.push(page(t("Categories"), "tag", MenuKind::ChannelCategories));
                    self.mixed_entries(row, entries);
                }
            }
            _ if !satellite => super::menus::iptv_edit_entries(row, entries),
            ListSource::Mixed => {
                entries.push(page(t("Categories"), "tag", MenuKind::ChannelCategories));
                entries.push(MenuEntry::separator());
                entries.push(MenuEntry::with_icon(t("Move up"), Some("chevron-up"), MenuAction::MoveIptv(row.clone(), IptvMove::Up)));
                entries.push(MenuEntry::with_icon(t("Move down"), Some("chevron-down"), MenuAction::MoveIptv(row.clone(), IptvMove::Down)));
                self.mixed_entries(row, entries);
            }
            _ => {
                entries.push(
                    MenuEntry::with_icon(t("Rename"), Some("pencil"), MenuAction::Rename(row.clone()))
                        .hint(self.tv.shortcuts.describe(super::keys::Shortcut::Rename)),
                );
                entries.push(MenuEntry::with_icon(t("Move up"), Some("chevron-up"), MenuAction::MoveSatellite(row.clone(), -1)));
                entries.push(MenuEntry::with_icon(t("Move down"), Some("chevron-down"), MenuAction::MoveSatellite(row.clone(), 1)));
                entries.push(page(t("Categories"), "tag", MenuKind::ChannelCategories));
                if self.uses_internet() {
                    entries.push(MenuEntry::separator());
                    let on_internet = self.tv.use_backup && self.is_current(row);
                    if on_internet {
                        entries.push(MenuEntry::with_icon(t("Watch from the satellite"), Some("satellite-dish"), MenuAction::WatchSatellite(row.clone())));
                    }
                    entries.push(page(t("Watch over the internet"), "globe", MenuKind::ChannelInternet));
                }
                entries.push(MenuEntry::separator());
                entries.push(
                    MenuEntry::with_icon(t("Remove from list"), Some("trash"), MenuAction::Remove(row.clone()))
                        .hint(self.tv.shortcuts.describe(super::keys::Shortcut::Remove)),
                );
            }
        }
        if self.tv.lists.has_store {
            entries.push(MenuEntry::separator());
            entries.push(page(t("My lists"), "list", MenuKind::ChannelLists));
        }
    }

    /// A satellite channel of a combined list: where it is watched from.
    fn mixed_entries(&self, row: &Row, entries: &mut Vec<MenuEntry<MenuAction>>) {
        entries.push(MenuEntry::separator());
        if self.tv.use_backup && self.is_current(row) {
            entries.push(MenuEntry::with_icon(t("Watch from the satellite"), Some("satellite-dish"), MenuAction::WatchSatellite(row.clone())));
        } else if row.backup.is_some() {
            entries.push(MenuEntry::with_icon(t("Watch over the internet"), Some("globe"), MenuAction::WatchInternet(row.clone(), None)));
        }
        entries.push(MenuEntry::with_icon(t("Internet source"), Some("globe"), MenuAction::Page(MenuKind::ChannelSource)).hint("›"));
        entries.push(MenuEntry::with_icon(t("IPTV groups..."), Some("list"), MenuAction::Settings(Some(IPTV_GROUPS_GROUP))));
    }

    fn is_current(&self, row: &Row) -> bool {
        self.tv.current.as_ref().is_some_and(|c| c.key == row.key)
    }

    /// A page of the channel menu.
    pub(super) fn channel_page_entries(&self, kind: MenuKind) -> Vec<MenuEntry<MenuAction>> {
        let mut entries = Vec::new();
        let Some(row) = self.tv.menu_row.clone() else { return entries };
        let page = &self.tv.menu_page;
        let back = |entries: &mut Vec<MenuEntry<MenuAction>>, title: &str| {
            entries.push(MenuEntry::with_icon(title, Some("arrow-left"), MenuAction::Page(MenuKind::Channel)));
            entries.push(MenuEntry::separator());
        };
        match kind {
            MenuKind::ChannelLists => {
                back(&mut entries, t("My lists"));
                for list in &self.tv.lists.custom_lists {
                    let holds = page.holding.contains(&list.id);
                    entries.push(MenuEntry::choice(list.name.clone(), holds, MenuAction::InCustomList(row.clone(), list.id, list.name.clone(), !holds)));
                }
                if !self.tv.lists.custom_lists.is_empty() {
                    entries.push(MenuEntry::separator());
                }
                entries.push(MenuEntry::with_icon(t("New list with this channel..."), Some("plus"), MenuAction::NewList(vec![row.key.clone()])));
            }
            MenuKind::ChannelCategories => {
                back(&mut entries, t("Categories"));
                let filed = alptra_engine::catalog::models::category_codes::parse(row.satellite.as_ref().map(|c| c.categories.as_str()));
                for category in &self.tv.lists.categories {
                    let on = filed.contains(&category.code);
                    entries.push(MenuEntry::choice(category.name.clone(), on, MenuAction::ToggleCategory(row.clone(), category.code)));
                }
                if !self.tv.lists.categories.is_empty() {
                    entries.push(MenuEntry::separator());
                }
                entries.push(MenuEntry::with_icon(t("New category..."), Some("plus"), MenuAction::NewCategory(Some(row.clone()))));
            }
            MenuKind::ChannelInternet => {
                back(&mut entries, t("Watch over the internet"));
                if self.tv.lists.iptv.is_empty() {
                    entries.push(MenuEntry::with_icon(t("Add an IPTV list..."), Some("plus"), MenuAction::Settings(Some(IPTV_GROUP))));
                    return entries;
                }
                let on_internet = self.tv.use_backup && self.is_current(&row);
                if page.variants.is_empty() {
                    let mut none = MenuEntry::heading(t("Not found on the internet lists"));
                    none.enabled = false;
                    entries.push(none);
                }
                for variant in page.variants.iter().take(20) {
                    let label = format!("{}  ·  {}", variant.name, rows::group_name(Some(&variant.group)));
                    let on = on_internet && self.tv.current.as_ref().and_then(|c| c.backup.as_ref()) == Some(variant);
                    entries.push(MenuEntry::choice(label, on, MenuAction::WatchInternet(row.clone(), Some(Box::new(variant.clone())))));
                }
                entries.push(MenuEntry::separator());
                entries.push(MenuEntry::with_icon(t("Search the IPTV list..."), Some("search"), MenuAction::SearchInternet(row.clone(), false)));
            }
            MenuKind::ChannelSource => {
                back(&mut entries, t("Internet source"));
                let automatic = match page.variants.first() {
                    Some(first) => f("Automatic: {0}", &[&first.name]),
                    None => t("Automatic: none found").to_owned(),
                };
                entries.push(MenuEntry::choice(automatic, page.chosen.is_none(), MenuAction::ChooseBackup(row.clone(), None, false)));
                let none = page.chosen.as_ref().is_some_and(|(_, name)| name.is_empty());
                entries.push(MenuEntry::choice(t("None"), none, MenuAction::ChooseBackup(row.clone(), None, true)));
                if !page.variants.is_empty() {
                    entries.push(MenuEntry::separator());
                }
                let is_chosen = |v: &IptvChannel| page.chosen.as_ref().is_some_and(|(s, n)| *s == v.source_id && *n == v.name);
                for variant in page.variants.iter().take(20) {
                    let label = format!("{}  ·  {}", variant.name, rows::group_name(Some(&variant.group)));
                    entries.push(MenuEntry::choice(label, is_chosen(variant), MenuAction::ChooseBackup(row.clone(), Some(Box::new(variant.clone())), false)));
                }
                // One chosen by hand from outside the name's variants is still shown as chosen.
                if let Some((_, name)) = page.chosen.as_ref().filter(|(_, n)| !n.is_empty()) {
                    if !page.variants.iter().any(is_chosen) {
                        let mut entry = MenuEntry::choice(name.clone(), true, MenuAction::Page(MenuKind::ChannelSource));
                        entry.enabled = false;
                        entries.push(entry);
                    }
                }
                entries.push(MenuEntry::separator());
                entries.push(MenuEntry::with_icon(t("Search the IPTV list..."), Some("search"), MenuAction::SearchInternet(row.clone(), true)));
            }
            _ => {}
        }
        entries
    }

    /// Goes to a page of the channel menu, reading what it shows.
    pub(super) fn open_channel_page(&mut self, kind: MenuKind, cx: &mut Context<Self>) {
        let Some(menu) = self.tv.menu.as_mut() else { return };
        menu.kind = kind;
        let Some(row) = self.tv.menu_row.clone() else { return };
        let mut page = super::list_menus::ChannelPage::default();
        match kind {
            MenuKind::ChannelLists => {
                page.holding = IptvStore::open(None).and_then(|s| s.lists_holding(&row.key)).unwrap_or_default();
            }
            MenuKind::ChannelInternet | MenuKind::ChannelSource => {
                let channels: Vec<IptvChannel> = self.tv.lists.iptv.iter().filter_map(|r| r.iptv.clone()).collect();
                let found = ChannelMatch::build(&channels, &self.tv.lists.preferred_country, None);
                let mut variants: Vec<IptvChannel> = Vec::new();
                if kind == MenuKind::ChannelInternet {
                    variants.extend(row.backup.clone());
                }
                for variant in found.candidates(&row.name) {
                    if !variants.contains(variant) {
                        variants.push(variant.clone());
                    }
                }
                page.variants = variants;
                if kind == MenuKind::ChannelSource {
                    page.chosen = IptvStore::open(None).and_then(|s| s.backup_choices()).ok().and_then(|mut c| c.remove(&row.key));
                }
            }
            _ => {}
        }
        self.tv.menu_page = page;
        cx.notify();
    }

    pub(super) fn watch_from_satellite(&mut self, row: Row, cx: &mut Context<Self>) {
        self.tv.backup_chosen.remove(&row.key);
        self.open_channel(row, "satellite", cx);
    }

    /// A satellite channel watched over the internet: its own source, or one chosen from the menu.
    pub(super) fn watch_over_internet(&mut self, mut row: Row, channel: Option<IptvChannel>, cx: &mut Context<Self>) {
        if self.recording_running() {
            self.notify_user(t("This recording has started; press R while watching to stop it").to_owned(), Severity::Warning, false, cx);
            return;
        }
        match channel {
            Some(channel) => {
                log::info!("satellite list: {} over the internet from {}, chosen from the menu", row.name, channel.name);
                row.backup = Some(channel);
            }
            None => {
                self.tv.backup_chosen.insert(row.key.clone());
            }
        }
        self.open_channel(row, "backup", cx);
    }

    pub(super) fn choose_backup(&mut self, row: Row, channel: Option<IptvChannel>, none: bool, cx: &mut Context<Self>) {
        let key = row.key.clone();
        tv::work(
            cx,
            move || super::manager::set_backup(&[key], channel.as_ref(), none),
            move |app, done, cx| match done {
                Ok(_) => {
                    log::info!("mixed: {} internet source chosen", row.name);
                    app.reload_lists(Some(row.key.clone()), cx);
                }
                Err(e) => {
                    log::warn!("mixed: internet source not kept: {e:#}");
                    app.notify_user(t("The change could not be saved.").to_owned(), Severity::Warning, false, cx);
                }
            },
        );
    }

    /// The internet lists searched by name, for a channel's source or to watch it now.
    pub(super) fn ask_internet_search(&mut self, row: Row, keep: bool, window: &mut Window, cx: &mut Context<Self>) {
        let purpose = if keep { Purpose::BackupSearch(vec![row.key.clone()]) } else { Purpose::WatchSearch(row.clone()) };
        let mut dialog = Dialog::new(f("Internet source for {0}", &[&row.name]), purpose);
        dialog.body = Some(t("Type part of the name, then choose the channel.").to_owned());
        let mut field = Field::new(cx);
        field.placeholder = "Search the IPTV list";
        dialog.fields.push(field);
        self.show_dialog(dialog, false, window, cx);
    }

    pub(super) fn set_in_custom_list(&mut self, row: Row, list: i64, name: String, add: bool, cx: &mut Context<Self>) {
        let key = row.key.clone();
        tv::work(
            cx,
            move || {
                let store = IptvStore::open(None)?;
                if add { store.add_to_custom_list(list, &[key]) } else { store.remove_from_custom_list(list, &[key]) }
            },
            move |app, done, cx| {
                if let Err(e) = done {
                    log::warn!("list change failed: {e}");
                    return;
                }
                let said = if add { f("{0} added to {1}.", &[&row.name, &name]) } else { f("{0} taken out of {1}.", &[&row.name, &name]) };
                app.notify_user(said, Severity::Informational, false, cx);
                let keep = if add { Some(row.key.clone()) } else { app.selected_row().map(|r| r.key) };
                app.reload_lists(keep, cx);
            },
        );
    }

    pub(super) fn move_in_custom_list(&mut self, row: Row, how: IptvMove, cx: &mut Context<Self>) {
        let list = self.tv.custom_list;
        let key = row.key.clone();
        tv::work(
            cx,
            move || IptvStore::open(None).and_then(|s| s.move_in_custom_list(list, &key, how)),
            move |app, moved, cx| match moved {
                Ok(true) => {
                    log::info!("list {list}: {} moved {how:?}", row.name);
                    app.reload_lists(Some(row.key.clone()), cx);
                }
                Ok(false) => {}
                Err(e) => log::warn!("list move failed: {e}"),
            },
        );
    }

    /// Asks a name for a new list, made with the channels given; an empty one is shown at once, to be filled.
    pub(super) fn ask_list_name(&mut self, keys: Vec<String>, window: &mut Window, cx: &mut Context<Self>) {
        let mut dialog = Dialog::new(t("New list").to_owned(), Purpose::NewList(keys));
        let mut field = Field::new(cx);
        field.placeholder = "A name for the list";
        dialog.fields.push(field);
        dialog.primary = Some(t("Save").to_owned());
        self.show_dialog(dialog, false, window, cx);
    }

    pub(super) fn ask_rename_list(&mut self, id: i64, name: String, window: &mut Window, cx: &mut Context<Self>) {
        let mut dialog = Dialog::new(t("Rename the list").to_owned(), Purpose::RenameCustomList(id));
        let mut field = Field::new(cx);
        field.text = name;
        field.selected = true;
        field.placeholder = "A name for the list";
        dialog.fields.push(field);
        dialog.primary = Some(t("Save").to_owned());
        self.show_dialog(dialog, false, window, cx);
    }

    pub(super) fn ask_delete_list(&mut self, id: i64, name: String, window: &mut Window, cx: &mut Context<Self>) {
        let dialog = Dialog::confirm(
            f("Delete the list {0}?", &[&name]),
            t("The channels stay where they are; only the list goes."),
            t("Delete"),
            Purpose::DeleteCustomList(id, name),
        );
        self.show_dialog(dialog, false, window, cx);
    }

    pub(super) fn ask_new_category(&mut self, file_here: Option<Row>, window: &mut Window, cx: &mut Context<Self>) {
        let mut dialog = Dialog::new(t("New category").to_owned(), Purpose::NewCategory(file_here));
        let mut field = Field::new(cx);
        field.placeholder = "Name";
        dialog.fields.push(field);
        dialog.primary = Some(t("Create").to_owned());
        self.show_dialog(dialog, false, window, cx);
    }

    pub(super) fn ask_delete_category(&mut self, code: i32, name: String, window: &mut Window, cx: &mut Context<Self>) {
        let dialog = Dialog::confirm(
            f("Delete {0}?", &[&name]),
            t("Every channel filed under it is unfiled. The channels themselves stay."),
            t("Delete"),
            Purpose::DeleteCategory(code, name),
        );
        self.show_dialog(dialog, false, window, cx);
    }

    /// The window's own list dialogs answered with Save, Create or Delete.
    pub(super) fn list_menu_dialog_done(&mut self, purpose: Purpose, text: String, cx: &mut Context<Self>) {
        let name = text.trim().to_owned();
        match purpose {
            Purpose::NewList(keys) if !name.is_empty() => tv::work(
                cx,
                {
                    let (name, keys) = (name.clone(), keys.clone());
                    move || -> anyhow::Result<i64> {
                        let store = IptvStore::open(None)?;
                        let id = store.add_custom_list(&name)?;
                        store.add_to_custom_list(id, &keys)?;
                        Ok(id)
                    }
                },
                move |app, made, cx| match made {
                    Ok(id) if keys.is_empty() => {
                        app.notify_user(
                            f("List {0} made. Add channels to it from their menu, or from the channel manager.", &[&name]),
                            Severity::Informational,
                            false,
                            cx,
                        );
                        app.show_custom_list(id, cx);
                    }
                    Ok(_) => {
                        app.notify_user(f("List {0} made.", &[&name]), Severity::Informational, false, cx);
                        app.reload_lists(None, cx);
                    }
                    Err(e) => log::warn!("new list failed: {e:#}"),
                },
            ),
            Purpose::RenameCustomList(id) if !name.is_empty() => tv::work(
                cx,
                move || IptvStore::open(None).and_then(|s| s.rename_custom_list(id, &name)),
                |app, done, cx| match done {
                    Ok(()) => app.reload_lists(None, cx),
                    Err(e) => log::warn!("list rename failed: {e:#}"),
                },
            ),
            Purpose::DeleteCustomList(id, name) => tv::work(
                cx,
                move || IptvStore::open(None).and_then(|s| s.delete_custom_list(id)),
                move |app, done, cx| match done {
                    Ok(()) => {
                        log::info!("list {name} deleted");
                        if app.tv.source == ListSource::Custom && app.tv.custom_list == id {
                            app.set_source(ListSource::Satellite, cx);
                        } else {
                            app.reload_lists(None, cx);
                        }
                    }
                    Err(e) => log::warn!("list delete failed: {e:#}"),
                },
            ),
            Purpose::NewCategory(file_here) => {
                let ids = self.satellite_ids();
                tv::work(
                    cx,
                    move || CategoryEditor::open(None).and_then(|mut e| e.add_user_category_all(&ids, &name)),
                    move |app, made, cx| match made {
                        Ok(Some(code)) => match file_here {
                            Some(row) => app.toggle_category(row, code, cx),
                            None => app.reload_lists(None, cx),
                        },
                        Ok(None) => app.notify_user(
                            t("Give it a name. A satellite holds at most thirty two categories.").to_owned(),
                            Severity::Warning,
                            false,
                            cx,
                        ),
                        Err(e) => {
                            log::warn!("new category failed: {e:#}");
                            app.notify_user(t("The category could not be created.").to_owned(), Severity::Warning, false, cx);
                        }
                    },
                );
            }
            Purpose::DeleteCategory(code, name) => {
                let ids = self.satellite_ids();
                tv::work(
                    cx,
                    move || CategoryEditor::open(None).and_then(|mut e| e.delete_user_category_all(&ids, code)),
                    move |app, done, cx| {
                        if !matches!(done, Ok(EditResult::Ok)) {
                            log::warn!("category {name} not deleted: {done:?}");
                            app.notify_user(t("The change could not be saved.").to_owned(), Severity::Warning, false, cx);
                            return;
                        }
                        log::info!("category {name} deleted");
                        if app.tv.view.category == code {
                            app.set_category(alptra_engine::catalog::models::category_codes::ALL, cx);
                        }
                        app.reload_lists(None, cx);
                    },
                );
            }
            _ => {}
        }
    }

    /// Files the channel under the category, or takes it out; allowed on every list, like favourites.
    pub(super) fn toggle_category(&mut self, row: Row, code: i32, cx: &mut Context<Self>) {
        let Some(channel) = row.satellite.clone() else { return };
        let position = channel.position;
        tv::work(
            cx,
            move || CategoryEditor::open(None).and_then(|e| e.toggle(&channel, code)),
            move |app, done, cx| match done {
                Ok(EditResult::Ok) => app.reload_lists(Some(row.key.clone()), cx),
                Ok(_) => {
                    let why = if position < 0 {
                        t("This channel has not been scanned yet, so it cannot be filed.")
                    } else {
                        t("A channel can be filed under at most eight categories.")
                    };
                    app.notify_user(why.to_owned(), Severity::Warning, false, cx);
                }
                Err(e) => {
                    log::warn!("category failed: {e:#}");
                    app.notify_user(t("The change could not be saved.").to_owned(), Severity::Warning, false, cx);
                }
            },
        );
    }

    fn satellite_ids(&self) -> Vec<i32> {
        let mut ids: Vec<i32> = self.tv.lists.satellites.keys().copied().collect();
        ids.sort_unstable();
        ids
    }

    /// The category menu's commands: a new category, and deleting the chosen one if user-made.
    pub(super) fn category_commands(&self, entries: &mut Vec<MenuEntry<MenuAction>>) {
        entries.push(MenuEntry::separator());
        entries.push(MenuEntry::with_icon(t("New category..."), Some("plus"), MenuAction::NewCategory(None)));
        let chosen = self.tv.lists.categories.iter().find(|c| c.code == self.tv.view.category && c.user_defined);
        if let Some(category) = chosen {
            entries.push(MenuEntry::with_icon(
                f("Delete {0}", &[&category.name]),
                Some("trash"),
                MenuAction::DeleteCategory(category.code, category.name.clone()),
            ));
        }
    }
}
