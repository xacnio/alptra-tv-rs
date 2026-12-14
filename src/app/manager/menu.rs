//! Manager pop-ups: the table's context menu (only actions that would change something, sub-menus as pages)
//! and the filters' sort, saved-filter and choice menus.

use alptra_engine::iptv::IptvChannel;
use alptra_engine::lists::{BackupState, ChannelSource};
use gpui::{anchored, deferred, div, prelude::*, px, AnyElement, Context, Corner, Pixels, Point, SharedString, Window};

use super::filters::{Choice, Facet, FacetItem};
use super::table::{MovePlace, SortColumn, SORT_CHOICES};
use super::Field;
use crate::app::rows::group_name;
use crate::app::ui::{self, menu_card, MenuEntry};
use crate::app::AlptraApp;
use crate::i18n::{f, t, t_owned};
use crate::theme::Palette;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Page {
    Main,
    Lists,
    Categories,
    Backup,
    Move,
}

pub enum Popup {
    Table { at: Point<Pixels>, page: Page },
    Sort { at: Point<Pixels> },
    Saved { at: Point<Pixels>, filters: Vec<(String, String)> },
    Choice { at: Point<Pixels>, choice: Choice },
    Facet { at: Point<Pixels>, facet: Facet, narrow: Field, items: Vec<FacetItem> },
}

#[derive(Clone)]
pub enum Act {
    Page(Page),
    Watch,
    Favourite(bool),
    Rename,
    ResetNames,
    List(usize, bool),
    NewList,
    Category(usize, bool),
    Backup(Option<Box<IptvChannel>>, bool),
    SearchBackup,
    Move(MovePlace),
    AskNumber,
    Hide(bool),
    Groups(bool),
    TakeOutOfShown,
    Remove,
    Sort(SortColumn),
    Descending,
    TakeFilter(usize),
    SaveFilter,
    DeleteFilter(usize),
    Choose(usize),
    Nothing,
}

/// Checked when every chosen channel has it, with a count when only some do.
fn tick(name: &str, holding: usize, chosen: usize, act: impl Fn(bool) -> Act) -> MenuEntry<Act> {
    let all = holding == chosen && holding > 0;
    let label = if holding > 0 && !all { format!("{name}  ({holding}/{chosen})") } else { name.to_owned() };
    MenuEntry::choice(label, all, act(!all))
}

impl AlptraApp {
    pub(super) fn open_table_menu(&mut self, at_row: usize, position: Point<Pixels>, cx: &mut Context<Self>) {
        let Some(m) = self.manager.as_mut() else { return };
        let Some(&row) = m.shown.get(at_row) else { return };
        if !m.marked.contains(m.rows[row].key()) {
            m.marked.only(m.rows[row].key().to_owned());
        }
        m.cursor = Some(at_row);
        m.popup = Some(Popup::Table { at: position, page: Page::Main });
        cx.notify();
    }

    pub(super) fn close_manager_popup(&mut self, cx: &mut Context<Self>) {
        let Some(m) = self.manager.as_mut() else { return };
        let was_facet = matches!(m.popup, Some(Popup::Facet { .. }));
        m.popup = None;
        if was_facet {
            self.manager_filter(None, None, false, cx);
        }
        cx.notify();
    }

    fn table_entries(&self, page: Page) -> Vec<MenuEntry<Act>> {
        let Some(m) = self.manager.as_ref() else { return Vec::new() };
        let selected = m.selected_shared();
        let satellite = m.of_source(&selected, ChannelSource::Satellite);
        let internet = m.of_source(&selected, ChannelSource::Iptv);
        let mut entries: Vec<MenuEntry<Act>> = Vec::new();
        let back = |entries: &mut Vec<MenuEntry<Act>>, title: &str| {
            entries.push(MenuEntry::with_icon(title.to_owned(), Some("arrow-left"), Act::Page(Page::Main)));
            entries.push(MenuEntry::separator());
        };
        match page {
            Page::Main => {
                let separate = |entries: &mut Vec<MenuEntry<Act>>| {
                    if entries.last().is_some_and(|e| !(e.label.is_empty() && e.action.is_none())) {
                        entries.push(MenuEntry::separator());
                    }
                };
                if selected.len() == 1 {
                    entries.push(MenuEntry::with_icon(t("Watch"), Some("play"), Act::Watch));
                }
                let favourites = selected.iter().filter(|&&i| m.rows[i].channel.favourite).count();
                if favourites < selected.len() {
                    entries.push(MenuEntry::with_icon(t("Add to favourites"), Some("heart"), Act::Favourite(true)));
                }
                if favourites > 0 {
                    entries.push(MenuEntry::with_icon(t("Remove from favourites"), Some("heart-off"), Act::Favourite(false)));
                }
                separate(&mut entries);
                let rename = if selected.len() == 1 { t("Rename...") } else { t("Replace in names...") };
                entries.push(MenuEntry::with_icon(rename, Some("pencil"), Act::Rename));
                if internet.iter().any(|&i| m.rows[i].channel.iptv.as_ref().is_some_and(|c| !c.alias.is_empty())) {
                    let label = if internet.len() == 1 { t("The provider's name") } else { t("The providers' names") };
                    entries.push(MenuEntry::with_icon(label, Some("rotate-ccw"), Act::ResetNames));
                }
                separate(&mut entries);
                entries.push(MenuEntry::with_icon(t("My lists"), Some("list"), Act::Page(Page::Lists)).hint("›"));
                if !satellite.is_empty() && !m.categories.is_empty() {
                    entries.push(MenuEntry::with_icon(t("Categories"), Some("tag"), Act::Page(Page::Categories)).hint("›"));
                }
                if !satellite.is_empty() && m.mixed.is_some() {
                    entries.push(MenuEntry::with_icon(t("Internet source"), Some("globe"), Act::Page(Page::Backup)).hint("›"));
                }
                entries.push(MenuEntry::with_icon(t("Move"), Some("move"), Act::Page(Page::Move)).hint("›"));
                separate(&mut entries);
                if !internet.is_empty() {
                    let hidden = internet.iter().filter(|&&i| m.rows[i].channel.hidden).count();
                    if hidden < internet.len() {
                        entries.push(MenuEntry::with_icon(t("Hide"), Some("eye-off"), Act::Hide(true)));
                    }
                    if hidden > 0 {
                        entries.push(MenuEntry::with_icon(t("Show"), Some("eye"), Act::Hide(false)));
                    }
                    let mut groups: Vec<(i64, &str)> = Vec::new();
                    for &i in &internet {
                        let c = &m.rows[i].channel;
                        let group = (c.iptv.as_ref().map_or(0, |x| x.source_id), c.group.as_str());
                        if !groups.contains(&group) {
                            groups.push(group);
                        }
                    }
                    let single = groups.len() == 1;
                    let in_hidden = internet.iter().filter(|&&i| m.rows[i].channel.group_hidden).count();
                    if in_hidden < internet.len() {
                        let label = if single { t("Hide its group") } else { t("Hide their groups") };
                        entries.push(MenuEntry::with_icon(label, Some("eye-off"), Act::Groups(true)));
                    }
                    if in_hidden > 0 {
                        let label = if single { t("Show its group") } else { t("Show their groups") };
                        entries.push(MenuEntry::with_icon(label, Some("eye"), Act::Groups(false)));
                    }
                }
                if let Some(list) = m.query.custom_list.and_then(|id| m.custom_lists.iter().find(|l| l.id == id)) {
                    entries.push(MenuEntry::with_icon(f("Take out of {0}", &[&list.name]), Some("minus"), Act::TakeOutOfShown));
                }
                if !satellite.is_empty() {
                    entries.push(MenuEntry::with_icon(t("Remove from list..."), Some("trash"), Act::Remove));
                }
                if entries.last().is_some_and(|e| e.label.is_empty() && e.action.is_none()) {
                    entries.pop();
                }
            }
            Page::Lists => {
                back(&mut entries, t("My lists"));
                for (index, list) in m.custom_lists.iter().enumerate() {
                    let holding = selected.iter().filter(|&&i| m.rows[i].channel.lists.contains_key(&list.id)).count();
                    entries.push(tick(&list.name, holding, selected.len(), |add| Act::List(index, add)));
                }
                if !m.custom_lists.is_empty() {
                    entries.push(MenuEntry::separator());
                }
                let label = if selected.len() == 1 { t("New list with this channel...") } else { t("New list with these...") };
                entries.push(MenuEntry::with_icon(label, Some("plus"), Act::NewList));
            }
            Page::Categories => {
                back(&mut entries, t("Categories"));
                for (index, category) in m.categories.iter().enumerate() {
                    let holding = satellite.iter().filter(|&&i| m.rows[i].channel.categories.contains(&category.code)).count();
                    entries.push(tick(&category.name, holding, satellite.len(), |file| Act::Category(index, file)));
                }
            }
            Page::Backup => {
                back(&mut entries, t("Internet source"));
                let automatic = satellite
                    .iter()
                    .all(|&i| matches!(m.rows[i].channel.backup, BackupState::Automatic | BackupState::None));
                let none = satellite.iter().all(|&i| m.rows[i].channel.backup == BackupState::ChosenNone);
                entries.push(MenuEntry::choice(t("Automatic"), automatic, Act::Backup(None, false)));
                entries.push(MenuEntry::choice(t("None"), none, Act::Backup(None, true)));
                if let (1, Some(mixed)) = (satellite.len(), m.mixed.as_ref()) {
                    let channel = &m.rows[satellite[0]].channel;
                    let variants = mixed.channel_match().candidates(&channel.name);
                    if !variants.is_empty() {
                        entries.push(MenuEntry::separator());
                    }
                    for variant in variants.iter().take(20) {
                        let chosen = channel.backup == BackupState::Chosen && channel.backup_name == variant.name;
                        let label = format!("{}  ·  {}", variant.name, group_name(Some(&variant.group)));
                        entries.push(MenuEntry::choice(label, chosen, Act::Backup(Some(Box::new(variant.clone())), false)));
                    }
                    // A backup chosen by hand outside the name's variants is still shown as chosen.
                    if channel.backup == BackupState::Chosen && variants.iter().all(|v| v.name != channel.backup_name) {
                        entries.push(MenuEntry::choice(channel.backup_name.clone(), true, Act::Nothing));
                    }
                    entries.push(MenuEntry::separator());
                    entries.push(MenuEntry::with_icon(t("Search the IPTV list..."), Some("search"), Act::SearchBackup));
                }
            }
            Page::Move => {
                back(&mut entries, t("Move"));
                entries.push(MenuEntry::with_icon(t("To the top"), Some("arrow-up-to-line"), Act::Move(MovePlace::Top)));
                entries.push(MenuEntry::with_icon(t("To the bottom"), Some("arrow-down-to-line"), Act::Move(MovePlace::Bottom)));
                entries.push(MenuEntry::with_icon(t("Before a number..."), Some("hash"), Act::AskNumber));
            }
        }
        entries
    }

    fn sort_entries(&self) -> Vec<MenuEntry<Act>> {
        let Some(m) = self.manager.as_ref() else { return Vec::new() };
        let mut entries: Vec<MenuEntry<Act>> = SORT_CHOICES
            .iter()
            .map(|(column, title)| {
                let mut entry = MenuEntry::with_icon(t_owned(title), None, Act::Sort(*column));
                entry.checked = *column == m.sort;
                entry
            })
            .collect();
        entries.push(MenuEntry::separator());
        entries.push(MenuEntry::choice(t("Descending"), m.descending, Act::Descending));
        entries
    }

    fn saved_entries(&self, filters: &[(String, String)]) -> Vec<MenuEntry<Act>> {
        let Some(m) = self.manager.as_ref() else { return Vec::new() };
        let mut entries: Vec<MenuEntry<Act>> = filters
            .iter()
            .enumerate()
            .map(|(index, (name, _))| MenuEntry::with_icon(name.clone(), Some("filter"), Act::TakeFilter(index)))
            .collect();
        if filters.is_empty() {
            let mut none = MenuEntry::with_icon(t("No filter has been saved yet."), None, Act::Nothing);
            none.enabled = false;
            entries.push(none);
        }
        entries.push(MenuEntry::separator());
        let mut save = MenuEntry::with_icon(t("Save this filter..."), Some("save"), Act::SaveFilter);
        save.enabled = !m.query.is_empty();
        entries.push(save);
        if !filters.is_empty() {
            entries.push(MenuEntry::heading(t("Delete")));
            for (index, (name, _)) in filters.iter().enumerate() {
                entries.push(MenuEntry::with_icon(name.clone(), Some("trash"), Act::DeleteFilter(index)));
            }
        }
        entries
    }

    pub(super) fn manager_popup_layer(&mut self, palette: &Palette, window: &mut Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        let m = self.manager.as_ref()?;
        let weak = cx.entity().downgrade();
        let choose = move |act: Act, window: &mut Window, cx: &mut gpui::App| {
            let _ = weak.update(cx, |app, cx| app.popup_chosen(act, window, cx));
        };
        let (key, at) = match m.popup.as_ref()? {
            Popup::Table { at, .. } => ("table", *at),
            Popup::Sort { at } => ("sort", *at),
            Popup::Saved { at, .. } => ("saved", *at),
            Popup::Choice { at, .. } => ("choice", *at),
            Popup::Facet { at, .. } => ("facet", *at),
        };
        let scroll = ui::kept_scroll(SharedString::from(format!("manager-popup-{key}")), window, cx);
        let room = ui::menu_room(at, false, window).min(px(560.));
        let (at, card) = match m.popup.as_ref()? {
            Popup::Table { at, page } => (*at, menu_card(None, self.table_entries(*page), &scroll, room, palette, choose).into_any_element()),
            Popup::Sort { at } => (*at, menu_card(None, self.sort_entries(), &scroll, room, palette, choose).into_any_element()),
            Popup::Saved { at, filters } => (*at, menu_card(None, self.saved_entries(filters), &scroll, room, palette, choose).into_any_element()),
            Popup::Choice { at, choice } => (*at, menu_card(None, self.choice_entries(*choice), &scroll, room, palette, choose).into_any_element()),
            Popup::Facet { at, .. } => (*at, self.facet_card(palette, window, cx)),
        };
        let close = cx.listener(|app, _, _, cx| app.close_manager_popup(cx));
        Some(
            deferred(
                anchored()
                    .position(at)
                    .anchor(Corner::TopLeft)
                    .snap_to_window_with_margin(px(8.))
                    .child(div().id("manager-popup").occlude().max_h(px(560.)).on_mouse_down_out(close).child(card)),
            )
            .with_priority(1)
            .into_any_element(),
        )
    }

    fn popup_chosen(&mut self, act: Act, window: &mut Window, cx: &mut Context<Self>) {
        let Some(m) = self.manager.as_mut() else { return };
        if let Act::Page(page) = act {
            if let Some(Popup::Table { page: shown, .. }) = m.popup.as_mut() {
                *shown = page;
            }
            return cx.notify();
        }
        let popup = m.popup.take();
        let selected = m.selected();
        let satellite = m.of_source(&selected, ChannelSource::Satellite);
        let internet = m.of_source(&selected, ChannelSource::Iptv);
        match act {
            Act::Watch => {
                if let Some(&row) = selected.first() {
                    let channel = m.rows[row].channel.clone();
                    self.play_from_manager(&channel, cx);
                }
            }
            Act::Favourite(on) => self.manager_set_favourite(selected, on, cx),
            Act::Rename => self.rename_quick(selected, true, window, cx),
            Act::ResetNames => self.manager_reset_names(internet, cx),
            Act::List(index, add) => {
                if let Some(list) = m.custom_lists.get(index).cloned() {
                    self.manager_set_in_list(selected, list, add, cx);
                }
            }
            Act::NewList => self.ask_new_list(selected, window, cx),
            Act::Category(index, file) => {
                let keys: Vec<String> = satellite.iter().map(|&i| m.rows[i].key().to_owned()).collect();
                if let Some(code) = m.categories.get(index).map(|c| c.code) {
                    self.manager_set_category(&keys, code, file, cx);
                }
            }
            Act::Backup(variant, none) => self.manager_set_backup(satellite, variant.map(|v| *v), none, cx),
            Act::SearchBackup => self.ask_backup(satellite, window, cx),
            Act::Move(place) => self.manager_move_rows(selected, place, None, None, cx),
            Act::AskNumber => self.ask_number(selected, true, window, cx),
            Act::Hide(hidden) => self.manager_set_hidden(internet, hidden, cx),
            Act::Groups(hidden) => self.manager_set_groups_hidden(internet, hidden, cx),
            Act::TakeOutOfShown => {
                if let Some(list) = m.query.custom_list.and_then(|id| m.custom_lists.iter().find(|l| l.id == id)).cloned() {
                    self.manager_set_in_list(selected, list, false, cx);
                }
            }
            Act::Remove => self.ask_remove_satellite(satellite, window, cx),
            Act::Sort(column) => {
                m.sort = column;
                self.manager_filter(None, None, false, cx);
            }
            Act::Descending => {
                m.descending = !m.descending;
                self.manager_filter(None, None, false, cx);
            }
            Act::TakeFilter(index) => {
                if let Some(Popup::Saved { filters, .. }) = popup {
                    if let Some((name, json)) = filters.get(index) {
                        m.query = alptra_engine::lists::ChannelQuery::from_json(json);
                        m.search.text = m.query.text.clone();
                        let said = f("Filter {0} taken.", &[name]);
                        self.manager_filter(None, None, false, cx);
                        self.manager_done(Some(said), cx);
                    }
                }
            }
            Act::SaveFilter => {
                let mut dialog = super::Dialog::new(t("Save this filter").to_owned(), super::Purpose::SaveFilter);
                let mut field = Field::new(cx);
                field.placeholder = "A name for the filter";
                dialog.fields.push(field);
                dialog.primary = Some(t("Save").to_owned());
                self.show_dialog(dialog, true, window, cx);
            }
            Act::DeleteFilter(index) => {
                if let Some(Popup::Saved { filters, .. }) = popup {
                    if let Some((name, _)) = filters.get(index).cloned() {
                        crate::app::tv::work(
                            cx,
                            {
                                let name = name.clone();
                                move || super::actions::delete_filter(&name)
                            },
                            move |app, deleted, cx| match deleted {
                                Ok(()) => app.manager_done(Some(f("Filter {0} deleted.", &[&name])), cx),
                                Err(e) => log::warn!("channel manager: filter not deleted: {e:#}"),
                            },
                        );
                    }
                }
            }
            Act::Choose(index) => {
                if let Some(Popup::Choice { choice, .. }) = popup {
                    self.choice_made(choice, index, cx);
                }
            }
            Act::Page(_) | Act::Nothing => {}
        }
        cx.notify();
    }

    /// Loads the saved filters off the UI thread, then opens their menu.
    pub(super) fn open_saved_filters(&mut self, at: Point<Pixels>, cx: &mut Context<Self>) {
        crate::app::tv::work(
            cx,
            || alptra_engine::iptv::store::IptvStore::open(None).and_then(|s| s.saved_filters()),
            move |app, filters, cx| {
                let filters = filters.unwrap_or_else(|e| {
                    log::warn!("channel manager: saved filters unreadable: {e:#}");
                    Vec::new()
                });
                if let Some(m) = app.manager.as_mut() {
                    m.popup = Some(Popup::Saved { at, filters });
                    cx.notify();
                }
            },
        );
    }
}
