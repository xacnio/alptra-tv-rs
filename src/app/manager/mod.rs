//! Channel manager: satellite and internet channels in one table, with filters and multi-select bulk edits.
//! It reads the stores directly and writes through the main window's editors; the window reloads its lists on close.

mod actions;
mod dialogs;
mod filters;
mod list_edit;
mod menu;
mod table;
mod view;

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::time::{Duration, Instant};

use alptra_engine::catalog::categories::CategoryEditor;
use alptra_engine::catalog::{Category, ChannelCatalog};
use alptra_engine::iptv::store::IptvStore;
use alptra_engine::iptv::{CustomList, IptvChannel, IptvPlace};
use alptra_engine::lists::{number_plan, ChannelInventory, ChannelQuery, ChannelSource, ManagedChannel, MixedSources};
use chrono::Utc;
use gpui::{point, px, Context, KeyDownEvent, Pixels, Point, ScrollHandle, ScrollStrategy, UniformListScrollHandle, Window};

pub use dialogs::{Dialog, Field, Purpose};
pub(in crate::app) use actions::set_backup;

use self::actions::{changes, Outcome};
use self::dialogs::Button;
use self::table::{Entry, MovePlace, NumberContext, SortColumn};
use super::keys::Shortcut;
use super::rows::{ListSource, Row};
use super::tv;
use super::AlptraApp;
use crate::i18n::{f, t};

const ROW_H: f32 = 46.;

/// A row drag in the table: pending until the pointer moves, then the drop target.
struct Drag {
    origin: Point<Pixels>,
    rows: Vec<usize>,
    active: bool,
    target: Option<DropTarget>,
}

#[derive(Clone, Copy)]
struct DropTarget {
    place: MovePlace,
    anchor: Option<usize>,
    /// The row the marker stands before, for a drop at the end of a block, where the save has no anchor.
    follower: Option<usize>,
    /// Table index the drop line is drawn above.
    line: usize,
}

/// Selected channels by key, with a version bumped on every change so derived data can be cached.
#[derive(Default)]
struct Marks {
    keys: HashSet<String>,
    version: u64,
}

impl Marks {
    fn contains(&self, key: &str) -> bool {
        self.keys.contains(key)
    }

    fn len(&self) -> usize {
        self.keys.len()
    }

    fn set(&mut self, keys: HashSet<String>) {
        self.keys = keys;
        self.version += 1;
    }

    /// Selects only this one.
    fn only(&mut self, key: String) {
        self.keys.clear();
        self.keys.insert(key);
        self.version += 1;
    }

    fn toggle(&mut self, key: String) {
        if !self.keys.remove(&key) {
            self.keys.insert(key);
        }
        self.version += 1;
    }

    fn extend(&mut self, keys: impl IntoIterator<Item = String>) {
        self.keys.extend(keys);
        self.version += 1;
    }
}

pub struct Manager {
    rows: Vec<Entry>,
    /// Indexes into `rows`, in the table's order.
    shown: Vec<usize>,
    marked: Marks,
    /// Cached selected rows: the selection version, the table order they were computed for, and the result.
    selected_memo: RefCell<Option<(u64, Vec<usize>, Rc<Vec<usize>>)>>,
    /// The keyboard cursor row, an index into `shown`.
    cursor: Option<usize>,
    /// Start of a shift-click range.
    click_anchor: Option<usize>,
    query: ChannelQuery,
    sort: SortColumn,
    descending: bool,
    working: Option<String>,
    notice: Option<String>,
    notice_serial: u64,
    mixed: Option<Rc<MixedSources>>,
    categories: Vec<Category>,
    custom_lists: Vec<CustomList>,
    playing: Option<String>,
    loaded: bool,
    read_serial: u64,
    changes: u8,
    table: UniformListScrollHandle,
    filters_scroll: ScrollHandle,
    actions_scroll: ScrollHandle,
    search: Field,
    filter_serial: u64,
    /// The block being placed with the remote, in table order.
    picking: Vec<usize>,
    context_numbers: HashMap<NumberContext, Vec<i32>>,
    drag: Option<Drag>,
    /// Set when a drag just ended, so the click that ends it selects nothing.
    drag_ended: bool,
    landed: HashSet<String>,
    landed_serial: u64,
    popup: Option<menu::Popup>,
    dialog: Option<Dialog>,
    /// The move being saved was already applied to the table.
    moved_in_table: bool,
    /// Row to keep in view after the table reloads.
    reveal: Option<String>,
}

impl Manager {
    fn new(query: ChannelQuery, playing: Option<String>, cx: &mut gpui::App) -> Self {
        let mut search = Field::new(cx);
        search.placeholder = "Name, group, country or number";
        Self {
            rows: Vec::new(),
            shown: Vec::new(),
            marked: Marks::default(),
            selected_memo: RefCell::new(None),
            cursor: None,
            click_anchor: None,
            query,
            sort: SortColumn::Number,
            descending: false,
            working: None,
            notice: None,
            notice_serial: 0,
            mixed: None,
            categories: Vec::new(),
            custom_lists: Vec::new(),
            playing,
            loaded: false,
            read_serial: 0,
            changes: 0,
            table: UniformListScrollHandle::new(),
            filters_scroll: ScrollHandle::new(),
            actions_scroll: ScrollHandle::new(),
            search,
            filter_serial: 0,
            picking: Vec::new(),
            context_numbers: HashMap::new(),
            drag: None,
            drag_ended: false,
            landed: HashSet::new(),
            landed_serial: 0,
            popup: None,
            dialog: None,
            moved_in_table: false,
            reveal: None,
        }
    }

    /// Selected rows in table order.
    fn selected(&self) -> Vec<usize> {
        self.shown.iter().copied().filter(|&i| self.marked.contains(self.rows[i].key())).collect()
    }

    /// Cached [`Manager::selected`] for drawing, recomputed only when the selection or table order changes.
    fn selected_shared(&self) -> Rc<Vec<usize>> {
        let mut memo = self.selected_memo.borrow_mut();
        if let Some((version, shown, selected)) = memo.as_ref() {
            if *version == self.marked.version && *shown == self.shown {
                return selected.clone();
            }
        }
        let selected = Rc::new(self.selected());
        *memo = Some((self.marked.version, self.shown.clone(), selected.clone()));
        selected
    }

    fn channels(&self, rows: &[usize]) -> Vec<ManagedChannel> {
        rows.iter().map(|&i| self.rows[i].channel.clone()).collect()
    }

    fn of_source(&self, rows: &[usize], source: ChannelSource) -> Vec<usize> {
        rows.iter().copied().filter(|&i| self.rows[i].channel.source == source).collect()
    }

    fn find(&self, key: &str) -> Option<usize> {
        self.rows.iter().position(|e| e.key() == key)
    }

    fn position_in_shown(&self, row: usize) -> Option<usize> {
        self.shown.iter().position(|&i| i == row)
    }

    /// Internet channels of the IPTV list, the mixed list's sources.
    fn visible_internet(&self) -> impl Iterator<Item = &IptvChannel> {
        self.rows.iter().filter(|e| !e.channel.out_of_list()).filter_map(|e| e.channel.iptv.as_ref())
    }
}

/// Data loaded when the page opens and after each change.
struct Snapshot {
    rows: Vec<Entry>,
    mixed: Option<MixedSources>,
    categories: Vec<Category>,
    custom_lists: Vec<CustomList>,
    took: Duration,
}

fn read_snapshot() -> anyhow::Result<Snapshot> {
    let started = Instant::now();
    let catalog = match ChannelCatalog::open(None) {
        Ok(catalog) => Some(catalog),
        Err(e) => {
            log::info!("channel manager: no channel catalog: {e}");
            None
        }
    };
    let store = IptvStore::open(None)?;
    let custom_lists = store.custom_lists()?;
    let mut categories = Vec::new();
    if let Some(catalog) = &catalog {
        let satellites: Vec<i32> = catalog.satellites()?.iter().map(|s| s.id).collect();
        categories = CategoryEditor::open(None)?.categories_of_all(&satellites)?;
    }
    let inventory = ChannelInventory::load(catalog.as_ref(), Some(&store), Utc::now())?;
    let (channels, mixed) = inventory.into_parts();
    let names = table::category_names(&categories);
    let rows = channels.into_iter().map(|channel| Entry::new(channel, &names)).collect();
    Ok(Snapshot { rows, mixed, categories, custom_lists, took: started.elapsed() })
}

/// A query on the list the main window shows, so moves here apply to that list.
fn same_list(source: ListSource, custom_list: i64) -> ChannelQuery {
    ChannelQuery {
        mixed: source == ListSource::Mixed,
        custom_list: (source == ListSource::Custom).then_some(custom_list),
        source: match source {
            ListSource::Satellite => Some(ChannelSource::Satellite),
            ListSource::Iptv => Some(ChannelSource::Iptv),
            _ => None,
        },
        ..Default::default()
    }
}

impl AlptraApp {
    pub(super) fn manager_open(&self) -> bool {
        self.manager.is_some()
    }

    pub(super) fn toggle_manager(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.manager_open() {
            self.close_manager(cx);
            window.focus(&self.tv.focus);
        } else {
            self.open_manager(window, cx);
        }
    }

    pub(super) fn open_manager(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.manager_open() {
            return;
        }
        self.set_guide_visible(false, cx);
        self.set_recordings_page_visible(false, cx);
        self.close_menu(cx);
        self.set_pip(false, window, cx);
        log::info!("channel manager opened");
        self.fit_window_shape(cx);
        let playing = self.tv.current.as_ref().map(|r| r.key.clone());
        let query = same_list(self.tv.source, self.tv.custom_list);
        self.manager = Some(Manager::new(query, playing.clone(), cx));
        window.focus(&self.tv.focus);
        self.read_manager(HashSet::new(), playing, false, cx);
        cx.notify();
    }

    /// Closes the page; the window reloads what changed.
    pub(super) fn close_manager(&mut self, cx: &mut Context<Self>) {
        let Some(manager) = self.manager.take() else { return };
        log::info!("channel manager closed");
        if manager.changes != 0 {
            log::info!("channel manager changed: {}", manager.changes);
            let key = self.tv.current.as_ref().map(|r| r.key.clone());
            self.reload_lists(key, cx);
        } else if let Some(current) = self.tv.current.clone() {
            self.select_key(&current.key, true);
        }
        self.fit_window_shape(cx);
        cx.notify();
    }

    fn read_manager(&mut self, keep: HashSet<String>, scroll_to: Option<String>, keep_place: bool, cx: &mut Context<Self>) {
        let Some(manager) = self.manager.as_mut() else { return };
        manager.working = Some(t("Reading the lists...").to_owned());
        manager.read_serial += 1;
        let serial = manager.read_serial;
        tv::work(cx, read_snapshot, move |app, snapshot, cx| {
            let Some(manager) = app.manager.as_mut().filter(|m| m.read_serial == serial) else { return };
            let snapshot = match snapshot {
                Ok(snapshot) => snapshot,
                Err(e) => {
                    log::warn!("channel manager: reading failed: {e:#}");
                    app.manager_done(Some(t("The lists could not be read.").to_owned()), cx);
                    return;
                }
            };
            log::info!("channel manager: {} channels read in {} ms", snapshot.rows.len(), snapshot.took.as_millis());
            manager.rows = snapshot.rows;
            manager.mixed = snapshot.mixed.map(Rc::new);
            manager.categories = snapshot.categories;
            if let Some(shown) = manager.query.custom_list {
                if !snapshot.custom_lists.iter().any(|l| l.id == shown) {
                    manager.query.custom_list = None;
                }
            }
            manager.custom_lists = snapshot.custom_lists;
            manager.loaded = true;
            manager.picking.clear();
            manager.context_numbers.clear();
            app.manager_done(None, cx);
            app.manager_filter(Some(keep), scroll_to, keep_place, cx);
        });
    }

    /// Rebuilds the table from the rows and current filters.
    fn manager_filter(&mut self, keep: Option<HashSet<String>>, scroll_to: Option<String>, keep_place: bool, cx: &mut Context<Self>) {
        let Some(m) = self.manager.as_mut() else { return };
        let keep = keep.unwrap_or_else(|| m.marked.keys.clone());
        let mut matching = Vec::new();
        for (index, entry) in m.rows.iter_mut().enumerate() {
            if m.query.matches(&entry.channel) {
                entry.use_list_number(&m.query);
                matching.push(index);
            }
        }
        m.shown = table::sorted(&m.rows, matching, m.sort, m.descending, &m.query);
        m.marked.set(if keep.len() <= 5000 {
            m.shown.iter().map(|&i| m.rows[i].key()).filter(|k| keep.contains(*k)).map(str::to_owned).collect()
        } else {
            HashSet::new()
        });
        let target = scroll_to.and_then(|key| m.shown.iter().position(|&i| m.rows[i].key() == key));
        match target {
            Some(at) => {
                m.cursor = Some(at);
                m.table.scroll_to_item(at, ScrollStrategy::Center);
            }
            None if !keep_place => {
                m.cursor = None;
                m.table.scroll_to_item(0, ScrollStrategy::Top);
            }
            None => m.cursor = m.cursor.filter(|&c| c < m.shown.len()),
        }
        cx.notify();
    }

    /// Filters shortly after the last change, so typing does not refilter on every letter.
    fn manager_filter_soon(&mut self, cx: &mut Context<Self>) {
        let Some(m) = self.manager.as_mut() else { return };
        m.filter_serial += 1;
        let serial = m.filter_serial;
        tv::after(cx, Duration::from_millis(180), move |app, cx| {
            if app.manager.as_ref().is_some_and(|m| m.filter_serial == serial) {
                app.manager_filter(None, None, false, cx);
            }
        });
        cx.notify();
    }

    fn manager_working(&mut self, text: &str) {
        if let Some(m) = self.manager.as_mut() {
            m.working = Some(text.to_owned());
        }
    }

    /// Work finished; its message is shown over the table long enough to read.
    fn manager_done(&mut self, said: Option<String>, cx: &mut Context<Self>) {
        let Some(m) = self.manager.as_mut() else { return };
        m.working = None;
        if let Some(text) = said.filter(|s| !s.trim().is_empty()) {
            m.notice_serial += 1;
            let serial = m.notice_serial;
            let seconds = (2.5 + text.chars().count() as f64 / 18.).clamp(4., 12.);
            m.notice = Some(text);
            tv::after(cx, Duration::from_secs_f64(seconds), move |app, cx| {
                if let Some(m) = app.manager.as_mut().filter(|m| m.notice_serial == serial) {
                    m.notice = None;
                    cx.notify();
                }
            });
        }
        cx.notify();
    }

    fn hide_manager_notice(&mut self, cx: &mut Context<Self>) {
        if let Some(m) = self.manager.as_mut() {
            m.notice = None;
            cx.notify();
        }
    }

    /// Runs a change off the UI thread. A move already applied in the table only takes its new places; other
    /// changes reload the lists.
    fn manager_run(
        &mut self,
        working: &str,
        changed: u8,
        job: impl FnOnce() -> anyhow::Result<Outcome> + Send + 'static,
        then: impl FnOnce(&mut Manager, &Outcome) + 'static,
        cx: &mut Context<Self>,
    ) {
        let Some(m) = self.manager.as_mut() else { return };
        if m.working.is_some() {
            return;
        }
        let keep = m.marked.keys.clone();
        m.working = Some(working.to_owned());
        tv::work(cx, job, move |app, result, cx| {
            let outcome = result.unwrap_or_else(|e| {
                log::warn!("channel manager: change failed: {e:#}");
                Outcome::said(t("The change could not be saved.").to_owned())
            });
            log::info!("channel manager: {}", outcome.said);
            let Some(m) = app.manager.as_mut() else {
                if changed != 0 {
                    app.reload_lists(app.tv.current.as_ref().map(|r| r.key.clone()), cx);
                }
                return;
            };
            then(m, &outcome);
            m.changes |= changed;
            let reveal = m.reveal.take();
            let placed_here = m.moved_in_table && outcome.complete;
            m.moved_in_table = false;
            if placed_here {
                app.manager_done(Some(outcome.said), cx);
                return;
            }
            app.manager_done(None, cx);
            app.read_manager(keep, reveal, true, cx);
            app.manager_working(t("Reading the lists..."));
            // Shown once the table reloads.
            let said = outcome.said;
            if let Some(m) = app.manager.as_mut() {
                let serial = m.read_serial;
                wait_for_read(cx, serial, said);
            }
        });
        cx.notify();
    }

    // --- marking ---

    fn manager_mark_all(&mut self, cx: &mut Context<Self>) {
        let Some(m) = self.manager.as_mut() else { return };
        m.marked.set(m.shown.iter().map(|&i| m.rows[i].key().to_owned()).collect());
        cx.notify();
    }

    fn manager_clear_marks(&mut self, cx: &mut Context<Self>) {
        let Some(m) = self.manager.as_mut() else { return };
        m.marked.set(HashSet::new());
        cx.notify();
    }

    fn manager_toggle_mark(&mut self, at: usize) {
        let Some(m) = self.manager.as_mut() else { return };
        let Some(&row) = m.shown.get(at) else { return };
        let key = m.rows[row].key().to_owned();
        m.marked.toggle(key);
        m.cursor = Some(at);
        m.click_anchor = Some(at);
    }

    /// Row click: toggles its selection; with Shift, selects every row from the last click.
    fn row_clicked(&mut self, at: usize, shift: bool, twice: bool, cx: &mut Context<Self>) {
        let Some(m) = self.manager.as_mut() else { return };
        if std::mem::take(&mut m.drag_ended) {
            return;
        }
        m.popup = None;
        if twice {
            if let Some(&row) = m.shown.get(at) {
                let channel = m.rows[row].channel.clone();
                self.play_from_manager(&channel, cx);
            }
            return;
        }
        if m.picking.is_empty() {
            match (shift, m.click_anchor) {
                (true, Some(from)) => {
                    let keys: Vec<String> = table::range(&m.shown, from, at).iter().map(|&i| m.rows[i].key().to_owned()).collect();
                    m.marked.extend(keys);
                    m.cursor = Some(at);
                }
                _ => self.manager_toggle_mark(at),
            }
        }
        cx.notify();
    }

    fn manager_move_cursor(&mut self, delta: i32, cx: &mut Context<Self>) {
        let Some(m) = self.manager.as_mut() else { return };
        if m.shown.is_empty() {
            return;
        }
        let at = match m.cursor {
            Some(at) => (at as i32 + delta).clamp(0, m.shown.len() as i32 - 1) as usize,
            None => 0,
        };
        m.cursor = Some(at);
        m.table.scroll_to_item(at, ScrollStrategy::Center);
        cx.notify();
    }

    fn go_to_playing(&mut self, cx: &mut Context<Self>) {
        let Some(m) = self.manager.as_mut() else { return };
        let Some(key) = m.playing.clone() else {
            return self.manager_done(Some(t("No channel is on.").to_owned()), cx);
        };
        match m.shown.iter().position(|&i| m.rows[i].key() == key) {
            Some(at) => {
                m.cursor = Some(at);
                m.table.scroll_to_item(at, ScrollStrategy::Center);
                cx.notify();
            }
            None => self.manager_done(
                Some(t("The channel on screen is not in the table as it stands; clear the filters or the search to reach it.").to_owned()),
                cx,
            ),
        }
    }

    /// Plays a channel picked here via the window's row for it, searching the shown list first. An internet
    /// channel hidden from the IPTV list has no row and gets a temporary one while it plays.
    fn play_from_manager(&mut self, channel: &ManagedChannel, cx: &mut Context<Self>) {
        let lists = self.tv.lists.clone();
        let found = self
            .tv
            .all()
            .iter()
            .find(|r| r.key == channel.key)
            .or_else(|| match channel.source {
                ChannelSource::Satellite => lists.satellite.iter().find(|r| r.key == channel.key),
                ChannelSource::Iptv => lists.iptv.iter().find(|r| r.key == channel.key),
            })
            .cloned()
            .or_else(|| channel.iptv.clone().map(|iptv| Row::from_iptv(iptv, channel.number)));
        let Some(row) = found else {
            log::info!("channel manager: no row for {}", channel.key);
            return;
        };
        log::info!("channel manager: watch {}", channel.name);
        if let Some(m) = self.manager.as_mut() {
            m.playing = Some(row.key.clone());
            if m.changes != 0 {
                m.changes = 0;
                self.reload_lists(Some(row.key.clone()), cx);
            }
        }
        self.open_channel(row, "manager", cx);
    }

    // --- keyboard ---

    fn manager_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let keystroke = &event.keystroke;
        let m = &keystroke.modifiers;
        let action = self.tv.shortcuts.for_keystroke(keystroke);
        let Some(manager) = self.manager.as_mut() else { return };
        if let Some(dialog) = manager.dialog.as_ref() {
            match keystroke.key.as_str() {
                "escape" => self.close_dialog(true, window, cx),
                "enter" => {
                    let button = if dialog.enter_is_primary { Button::Primary } else { Button::Close };
                    self.dialog_button(true, button, window, cx);
                }
                _ => {}
            }
            return;
        }
        if manager.popup.is_some() {
            if keystroke.key == "escape" || action == Some(Shortcut::Back) {
                self.close_manager_popup(cx);
            }
            return;
        }
        let picking = !manager.picking.is_empty();
        match keystroke.key.as_str() {
            "up" | "down" if picking => return self.step_move_picking(if keystroke.key == "up" { -1 } else { 1 }, cx),
            "enter" if picking => return self.confirm_move_picking(cx),
            "escape" if picking => return self.cancel_move_picking(cx),
            "escape" => {
                self.close_manager(cx);
                window.focus(&self.tv.focus);
                return;
            }
            "up" | "down" if !m.control && !m.alt => return self.manager_move_cursor(if keystroke.key == "up" { -1 } else { 1 }, cx),
            "pageup" | "pagedown" => return self.manager_move_cursor(if keystroke.key == "pageup" { -10 } else { 10 }, cx),
            "home" if m.control => return self.manager_move_cursor(-(i32::MAX / 2), cx),
            "end" if m.control => return self.manager_move_cursor(i32::MAX / 2, cx),
            "space" => {
                if let Some(at) = manager.cursor {
                    self.manager_toggle_mark(at);
                    cx.notify();
                }
                return;
            }
            "enter" => {
                let selected = manager.selected();
                let cursor_row = manager.cursor.and_then(|at| manager.shown.get(at).copied());
                if selected.len() == 1 && cursor_row.is_none_or(|row| row == selected[0]) {
                    let channel = manager.rows[selected[0]].channel.clone();
                    self.play_from_manager(&channel, cx);
                } else if let Some(at) = manager.cursor {
                    self.manager_toggle_mark(at);
                    cx.notify();
                }
                return;
            }
            "delete" => {
                let selected = manager.selected();
                if !selected.is_empty() {
                    self.hide_or_remove(selected, window, cx);
                }
                return;
            }
            "f" if m.control => {
                window.focus(&manager.search.focus);
                cx.notify();
                return;
            }
            "f" if !m.alt => {
                let selected = manager.selected();
                if !selected.is_empty() {
                    let favourite = !selected.iter().all(|&i| manager.rows[i].channel.favourite);
                    self.manager_set_favourite(selected, favourite, cx);
                }
                return;
            }
            "f2" => {
                let selected = manager.selected();
                if !selected.is_empty() {
                    self.rename_quick(selected, false, window, cx);
                }
                return;
            }
            "a" if m.control => return self.manager_mark_all(cx),
            "left" if !m.control => {
                window.focus(&manager.search.focus);
                cx.notify();
                return;
            }
            _ => {}
        }
        match action {
            Some(Shortcut::Back) if picking => self.cancel_move_picking(cx),
            Some(Shortcut::Back | Shortcut::ChannelManager) => {
                self.close_manager(cx);
                window.focus(&self.tv.focus);
            }
            Some(Shortcut::VolumeUp) => self.set_volume(self.tv.settings.volume + 1, cx),
            Some(Shortcut::VolumeDown) => self.set_volume(self.tv.settings.volume - 1, cx),
            Some(Shortcut::Mute) => self.toggle_mute(cx),
            _ => {}
        }
    }

    fn manager_search_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        cx.stop_propagation();
        let Some(m) = self.manager.as_mut() else { return };
        match event.keystroke.key.as_str() {
            "escape" | "down" | "tab" => {
                window.focus(&self.tv.focus);
                cx.notify();
            }
            "enter" => {
                m.filter_serial += 1;
                self.manager_filter(None, None, false, cx);
                window.focus(&self.tv.focus);
            }
            _ => {
                if m.search.key(event, cx) {
                    m.query.text = m.search.text.clone();
                    self.manager_filter_soon(cx);
                }
            }
        }
    }

    // --- dragging ---

    fn drag_start(&mut self, at: usize, position: Point<Pixels>) {
        let Some(m) = self.manager.as_mut() else { return };
        let Some(&row) = m.shown.get(at) else { return };
        let rows = if m.marked.contains(m.rows[row].key()) { m.selected() } else { vec![row] };
        m.drag_ended = false;
        m.drag = Some(Drag { origin: position, rows, active: false, target: None });
    }

    fn drag_moved(&mut self, position: Point<Pixels>, cx: &mut Context<Self>) {
        let Some(m) = self.manager.as_mut() else { return };
        let Some(drag) = m.drag.as_mut() else { return };
        if !drag.active {
            let moved = (position.x - drag.origin.x).abs() + (position.y - drag.origin.y).abs();
            if moved < px(6.) {
                return;
            }
            // A table position means a list position only in the list's own order.
            let refusal = if m.sort != SortColumn::Number || m.descending || m.working.is_some() {
                Some("Sort by number to move channels by dragging.")
            } else if m.query.custom_list.is_none() && drag.rows.iter().any(|&i| m.rows[i].channel.pinned) {
                Some("The operator's list is on Automatic: its channels keep the operator's numbers. Other channels can go on the numbers it leaves empty.")
            } else {
                None
            };
            if let Some(why) = refusal {
                m.drag = None;
                m.drag_ended = true;
                return self.manager_done(Some(t(why).to_owned()), cx);
            }
            drag.active = true;
        }
        let state = m.table.0.borrow();
        let bounds = state.base_handle.bounds();
        let offset = state.base_handle.offset();
        drop(state);
        // Near an edge the table scrolls under the pointer.
        let edge = px(ROW_H / 2.);
        if position.y < bounds.top() + edge || position.y > bounds.bottom() - edge {
            let step = if position.y < bounds.top() + edge { px(ROW_H / 2.) } else { px(-ROW_H / 2.) };
            let lowest = px(-(m.shown.len() as f32 * ROW_H - f32::from(bounds.size.height)).max(0.));
            let y = (offset.y + step).min(px(0.)).max(lowest);
            m.table.0.borrow().base_handle.set_offset(point(offset.x, y));
        }
        let offset = m.table.0.borrow().base_handle.offset();
        let inside = f32::from(position.y - bounds.top() - offset.y) / ROW_H;
        let drag = m.drag.as_ref().expect("dragging");
        let moving: HashSet<usize> = drag.rows.iter().copied().collect();
        let mut target = None;
        if inside >= 0. && (inside as usize) < m.shown.len() {
            let at = inside as usize;
            let before = inside.fract() < 0.5;
            let row = m.shown[at];
            let anchor = if before { Some(row) } else { table::next_not_moving(&m.shown, at + 1, &moving) };
            if !moving.contains(&row) && !table::would_stay(&m.shown, &moving, anchor) {
                if let Some((place, plan_anchor)) = table::drop_plan(&m.rows, &m.shown, &m.query, &moving, anchor) {
                    target = Some(DropTarget { place, anchor: plan_anchor, follower: anchor, line: if before { at } else { at + 1 } });
                }
            }
        }
        if let Some(drag) = m.drag.as_mut() {
            drag.target = target;
        }
        cx.notify();
    }

    fn drag_released(&mut self, cx: &mut Context<Self>) {
        let Some(m) = self.manager.as_mut() else { return };
        let Some(drag) = m.drag.take() else { return };
        if !drag.active {
            return;
        }
        m.drag_ended = true;
        let Some(target) = drag.target else {
            cx.notify();
            return;
        };
        // Applied to the table now with their new numbers; saved in the background.
        let moving: HashSet<usize> = drag.rows.iter().copied().collect();
        let block: Vec<usize> = m.shown.iter().copied().filter(|i| moving.contains(i)).collect();
        let shown_before = if target.place == MovePlace::Bottom { target.follower } else { target.anchor };
        let numbers = table::context_numbers(&m.rows, &m.shown, &m.query, &block);
        m.shown = table::arranged(&m.shown, &moving, shown_before);
        if m.query.custom_list.is_none() && !m.query.mixed {
            table::preview_numbers(&mut m.rows, &m.shown, &m.query, &numbers);
        }
        self.light_landed(&block, cx);
        if let Some(m) = self.manager.as_mut() {
            m.moved_in_table = true;
        }
        self.manager_move_rows(block, target.place, target.anchor, None, cx);
    }

    fn light_landed(&mut self, rows: &[usize], cx: &mut Context<Self>) {
        let Some(m) = self.manager.as_mut() else { return };
        m.landed = rows.iter().map(|&i| m.rows[i].key().to_owned()).collect();
        m.landed_serial += 1;
        let serial = m.landed_serial;
        tv::after(cx, Duration::from_millis(2500), move |app, cx| {
            if let Some(m) = app.manager.as_mut().filter(|m| m.landed_serial == serial) {
                m.landed.clear();
                cx.notify();
            }
        });
    }

    // --- remote move picking ---

    fn begin_move_picking(&mut self, rows: Vec<usize>, cx: &mut Context<Self>) {
        let Some(m) = self.manager.as_mut() else { return };
        if rows.is_empty() {
            return;
        }
        m.popup = None;
        if m.sort != SortColumn::Number || m.descending {
            return self.manager_done(Some(t("Sort by number to move channels to a spot in the table.").to_owned()), cx);
        }
        let set: HashSet<usize> = rows.into_iter().collect();
        m.picking = m.shown.iter().copied().filter(|i| set.contains(i)).collect();
        m.context_numbers = table::context_numbers(&m.rows, &m.shown, &m.query, &m.picking);
        table::preview_numbers(&mut m.rows, &m.shown, &m.query, &m.context_numbers);
        self.focus_move_block(cx);
    }

    fn focus_move_block(&mut self, cx: &mut Context<Self>) {
        let Some(m) = self.manager.as_mut() else { return };
        let Some(start) = m.picking.first().and_then(|&first| m.position_in_shown(first)) else { return };
        m.cursor = Some(start);
        m.table.scroll_to_item(start, ScrollStrategy::Center);
        cx.notify();
    }

    fn step_move_picking(&mut self, delta: i32, cx: &mut Context<Self>) {
        let Some(m) = self.manager.as_mut() else { return };
        let block = m.picking.clone();
        if table::step_block(&mut m.shown, &block, delta) {
            table::preview_numbers(&mut m.rows, &m.shown, &m.query, &m.context_numbers);
            self.focus_move_block(cx);
        }
    }

    fn confirm_move_picking(&mut self, cx: &mut Context<Self>) {
        let Some(m) = self.manager.as_mut() else { return };
        let rows = std::mem::take(&mut m.picking);
        let (place, anchor) = table::block_place(&m.shown, &rows);
        m.context_numbers.clear();
        m.moved_in_table = true;
        self.manager_move_rows(rows, place, anchor, None, cx);
    }

    /// Nothing was written, so restoring the block only means re-reading.
    fn cancel_move_picking(&mut self, cx: &mut Context<Self>) {
        let Some(m) = self.manager.as_mut() else { return };
        if m.picking.is_empty() {
            return;
        }
        m.picking.clear();
        m.context_numbers.clear();
        self.manager_filter(None, None, true, cx);
    }

    // --- changes ---

    fn manager_set_favourite(&mut self, rows: Vec<usize>, favourite: bool, cx: &mut Context<Self>) {
        let Some(m) = self.manager.as_mut() else { return };
        let channels = m.channels(&rows);
        let satellite = channels.iter().any(|c| c.satellite_channel.is_some());
        let internet = channels.iter().any(|c| c.iptv.is_some());
        let changed = if satellite { changes::SATELLITE } else { 0 } | if internet { changes::IPTV } else { 0 };
        self.manager_run(t("Saving..."), changed, move || actions::set_favourite(&channels, favourite), |_, _| {}, cx);
    }

    fn manager_set_hidden(&mut self, rows: Vec<usize>, hidden: bool, cx: &mut Context<Self>) {
        let Some(m) = self.manager.as_mut() else { return };
        let internet: Vec<(i64, String)> =
            rows.iter().filter_map(|&i| m.rows[i].channel.iptv.as_ref()).map(|c| (c.source_id, c.name.clone())).collect();
        if internet.is_empty() {
            return;
        }
        self.manager_run(t("Saving..."), changes::IPTV, move || actions::set_hidden(&internet, hidden), |_, _| {}, cx);
    }

    fn manager_set_groups_hidden(&mut self, rows: Vec<usize>, hidden: bool, cx: &mut Context<Self>) {
        let Some(m) = self.manager.as_mut() else { return };
        let mut groups: Vec<(i64, String)> = Vec::new();
        for &i in &rows {
            if let Some(c) = &m.rows[i].channel.iptv {
                let group = (c.source_id, c.group.clone());
                if !groups.contains(&group) {
                    groups.push(group);
                }
            }
        }
        if groups.is_empty() {
            return;
        }
        self.manager_run(t("Saving..."), changes::IPTV, move || actions::set_groups_hidden(&groups, hidden), |_, _| {}, cx);
    }

    /// Delete: hides internet channels and removes satellite ones after confirmation.
    fn hide_or_remove(&mut self, rows: Vec<usize>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(m) = self.manager.as_ref() else { return };
        let internet = m.of_source(&rows, ChannelSource::Iptv);
        let satellite = m.of_source(&rows, ChannelSource::Satellite);
        if !satellite.is_empty() {
            // Confirmed first; the internet ones are hidden when the dialog opens.
            self.ask_remove_satellite(satellite, window, cx);
        }
        if !internet.is_empty() {
            let working = self.manager.as_ref().is_some_and(|m| m.working.is_some());
            if !working {
                self.manager_set_hidden(internet, true, cx);
            }
        }
    }

    fn ask_remove_satellite(&mut self, rows: Vec<usize>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(m) = self.manager.as_ref() else { return };
        let satellite: Vec<usize> = rows.into_iter().filter(|&i| m.rows[i].channel.satellite_channel.is_some()).collect();
        if satellite.is_empty() || m.working.is_some() {
            return;
        }
        let title = if satellite.len() == 1 {
            f("Remove {0}?", &[&m.rows[satellite[0]].channel.name])
        } else {
            f("Remove {0} channels?", &[&satellite.len()])
        };
        let keys = satellite.iter().map(|&i| m.rows[i].key().to_owned()).collect();
        let dialog = Dialog::confirm(
            title,
            t("It leaves the list but stays known to the receiver; a later list update or scan can bring it back."),
            t("Remove"),
            Purpose::RemoveSatellite(keys),
        );
        self.show_dialog(dialog, true, window, cx);
    }

    fn manager_set_category(&mut self, keys: &[String], code: i32, file: bool, cx: &mut Context<Self>) {
        let Some(m) = self.manager.as_ref() else { return };
        let channels: Vec<_> = keys
            .iter()
            .filter_map(|k| m.find(k))
            .map(|i| &m.rows[i].channel)
            .filter(|c| c.categories.contains(&code) != file)
            .filter_map(|c| c.satellite_channel.clone())
            .collect();
        if channels.is_empty() {
            return self.manager_done(Some(t("Nothing to change.").to_owned()), cx);
        }
        self.manager_run(
            t("Saving..."),
            changes::SATELLITE | changes::CATEGORIES,
            move || actions::set_category(&channels, code, file),
            |_, _| {},
            cx,
        );
    }

    fn manager_move_rows(&mut self, rows: Vec<usize>, place: MovePlace, anchor: Option<usize>, number: Option<i32>, cx: &mut Context<Self>) {
        let Some(m) = self.manager.as_mut() else { return };
        if rows.is_empty() {
            return;
        }
        m.popup = None;
        m.reveal = Some(m.rows[rows[0]].key().to_owned());
        let landed_already = rows.iter().all(|&i| m.landed.contains(m.rows[i].key()));
        if !landed_already {
            self.light_landed(&rows, cx);
        }
        let Some(m) = self.manager.as_mut() else { return };
        if let Some(list) = m.query.custom_list {
            return self.manager_move_in_list(rows, list, place, anchor, number, cx);
        }
        if m.query.mixed {
            return self.manager_move_in_mixed(rows, place, anchor, number, cx);
        }
        let satellite: Vec<ManagedChannel> =
            rows.iter().map(|&i| &m.rows[i].channel).filter(|c| c.satellite_channel.is_some()).cloned().collect();
        let internet: Vec<ManagedChannel> =
            rows.iter().map(|&i| &m.rows[i].channel).filter(|c| c.iptv.is_some()).cloned().collect();
        let mut visible: Vec<(i32, Option<IptvChannel>)> = m
            .rows
            .iter()
            .filter(|e| e.channel.iptv.is_some() && e.channel.number > 0)
            .map(|e| (e.channel.number, e.channel.iptv.clone()))
            .collect();
        visible.sort_by_key(|(n, _)| *n);
        let mut numbers_before: HashMap<String, i32> = HashMap::new();
        for e in m.rows.iter().filter(|e| e.channel.iptv.is_some()) {
            numbers_before.entry(e.key().to_owned()).or_insert(e.channel.number);
        }
        let anchor_channel = anchor.map(|i| m.rows[i].channel.clone());
        let changed = if satellite.is_empty() { 0 } else { changes::SATELLITE } | if internet.is_empty() { 0 } else { changes::IPTV };
        self.manager_run(
            t("Moving..."),
            changed,
            move || {
                let mut outcome = Outcome::default();
                let mut said = Vec::new();
                let mut complete = true;
                if !satellite.is_empty() {
                    let (text, all) = actions::move_satellite(&satellite, place, anchor_channel.as_ref(), number, &mut outcome)?;
                    said.push(text);
                    complete &= all;
                }
                if !internet.is_empty() {
                    let (text, all) = actions::move_internet(
                        &internet,
                        &visible,
                        &numbers_before,
                        place,
                        anchor_channel.as_ref(),
                        number,
                        &mut outcome,
                    )?;
                    said.push(text);
                    complete &= all;
                }
                outcome.said = said.join(" ");
                outcome.complete = complete;
                Ok(outcome)
            },
            apply_move_places,
            cx,
        );
    }

    /// Moves within the mixed list with its own numbers: computed here, shown immediately, saved in the background.
    fn manager_move_in_mixed(&mut self, rows: Vec<usize>, place: MovePlace, anchor: Option<usize>, number: Option<i32>, cx: &mut Context<Self>) {
        let Some(m) = self.manager.as_mut() else { return };
        // Every channel is an entry; those not yet in the list have no number and get one when moved.
        let mut entries: Vec<number_plan::Entry> = Vec::new();
        let mut seen: HashSet<&str> = HashSet::new();
        for e in &m.rows {
            if (!e.channel.out_of_list() || e.channel.mixed_number.is_some()) && seen.insert(e.key()) {
                entries.push(number_plan::Entry::new(e.key(), e.channel.mixed_number.unwrap_or(0), e.channel.pinned));
            }
        }
        let by_key: HashMap<&str, &number_plan::Entry> = entries.iter().map(|e| (e.key.as_str(), e)).collect();
        let mut keys: Vec<String> = Vec::new();
        for &i in &rows {
            let key = m.rows[i].key();
            if by_key.get(key).is_some_and(|e| !e.pinned) && !keys.iter().any(|k| k == key) {
                keys.push(key.to_owned());
            }
        }
        let stayed = rows.len() - keys.len();
        if keys.is_empty() {
            let pinned = rows.iter().any(|&i| m.rows[i].channel.pinned);
            let moved_in_table = std::mem::take(&mut m.moved_in_table);
            self.manager_done(
                Some(
                    t(if pinned {
                        "The operator's list is on Automatic: its channels keep the operator's numbers. Other channels can go on the numbers it leaves empty."
                    } else {
                        "A channel hidden from the list has no place in it; show it first."
                    })
                    .to_owned(),
                ),
                cx,
            );
            if moved_in_table {
                self.manager_filter(None, None, true, cx);
            }
            return;
        }
        let before: Option<String> = match place {
            MovePlace::Top => entries.iter().min_by_key(|e| (if e.number > 0 { 0 } else { 1 }, e.number)).map(|e| e.key.clone()),
            MovePlace::BeforeRow => anchor.map(|i| m.rows[i].key().to_owned()),
            _ => None,
        };
        let at_number = if place == MovePlace::BeforeNumber { number } else { None };
        let numbers = number_plan::place(&entries, &keys, before.as_deref(), at_number);
        let changed: Vec<(String, i32)> = numbers
            .iter()
            .filter(|(k, v)| by_key[k.as_str()].number != **v && **v > 0)
            .map(|(k, v)| (k.clone(), *v))
            .collect();
        let every_own: Vec<(String, i32)> =
            numbers.iter().filter(|(k, v)| !by_key[k.as_str()].pinned && **v > 0).map(|(k, v)| (k.clone(), *v)).collect();
        let changed_own: Vec<(String, i32)> = changed.iter().filter(|(k, _)| !by_key[k.as_str()].pinned).cloned().collect();
        drop(by_key);
        // Applied to the table now, in the order of the new numbers.
        let given: HashMap<&str, i32> = changed.iter().map(|(k, v)| (k.as_str(), *v)).collect();
        for e in m.rows.iter_mut() {
            if let Some(&number) = given.get(e.key()) {
                e.channel.mixed_number = Some(number);
                e.use_list_number(&m.query);
            }
        }
        m.shown = table::sorted(&m.rows, m.shown.clone(), m.sort, m.descending, &m.query);
        m.moved_in_table = true;
        let moved = keys.len();
        self.manager_run(
            t("Moving..."),
            changes::MIXED,
            move || actions::save_mixed(every_own, changed_own, moved, stayed),
            |_, _| {},
            cx,
        );
    }

    fn manager_move_in_list(&mut self, rows: Vec<usize>, list: i64, place: MovePlace, anchor: Option<usize>, number: Option<i32>, cx: &mut Context<Self>) {
        let Some(m) = self.manager.as_mut() else { return };
        let mut ordered = rows.clone();
        ordered.sort_by_key(|&i| m.rows[i].channel.lists.get(&list).copied().unwrap_or(0));
        let keys: Vec<String> = ordered.iter().map(|&i| m.rows[i].key().to_owned()).collect();
        let anchor_key: Option<String> = match place {
            MovePlace::BeforeRow => anchor.map(|i| m.rows[i].key().to_owned()),
            MovePlace::BeforeNumber => {
                m.rows.iter().find(|e| e.channel.lists.get(&list).copied() == number).map(|e| e.key().to_owned())
            }
            _ => None,
        };
        let at = match place {
            MovePlace::Top => IptvPlace::Top,
            MovePlace::Bottom => IptvPlace::Bottom,
            _ if anchor_key.is_none() => IptvPlace::Bottom,
            _ => IptvPlace::Before,
        };
        let previous: HashMap<String, i32> =
            m.rows.iter().filter_map(|e| e.channel.lists.get(&list).map(|n| (e.key().to_owned(), *n))).collect();
        self.manager_run(
            t("Moving..."),
            changes::LISTS,
            move || actions::move_in_list(list, &keys, at, anchor_key.as_deref(), &previous),
            move |m, outcome| {
                for e in m.rows.iter_mut() {
                    if let Some(&at) = outcome.list_places.get(e.key()) {
                        e.channel.lists.insert(list, at);
                        e.use_list_number(&m.query);
                    }
                }
                m.shown = table::sorted(&m.rows, m.shown.clone(), m.sort, m.descending, &m.query);
            },
            cx,
        );
    }

    /// Adds internet channels to the end of the mixed list, or removes them.
    fn manager_set_in_mixed(&mut self, rows: Vec<usize>, inside: bool, cx: &mut Context<Self>) {
        let Some(m) = self.manager.as_ref() else { return };
        if rows.is_empty() {
            return self.manager_done(Some(t("Nothing to change.").to_owned()), cx);
        }
        let mut keys: Vec<String> = Vec::new();
        for &i in &rows {
            let key = m.rows[i].key().to_owned();
            if !keys.contains(&key) {
                keys.push(key);
            }
        }
        let mut numbers: Vec<(String, i32)> = Vec::new();
        let mut seen = HashSet::new();
        for e in &m.rows {
            if let Some(n) = e.channel.mixed_number.filter(|&n| n > 0 && !e.channel.pinned) {
                if seen.insert(e.key().to_owned()) {
                    numbers.push((e.key().to_owned(), n));
                }
            }
        }
        let mut end = m.rows.iter().filter_map(|e| e.channel.mixed_number).max().unwrap_or(0).max(0);
        let added: Vec<(String, i32)> = keys
            .iter()
            .map(|k| {
                end += 1;
                (k.clone(), end)
            })
            .collect();
        self.manager_run(t("Saving..."), changes::MIXED, move || actions::set_in_mixed(&keys, inside, numbers, added), |_, _| {}, cx);
    }

    fn ask_reset_order(&mut self, mixed: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.manager.as_ref().is_none_or(|m| m.working.is_some()) {
            return;
        }
        let (title, body) = if mixed {
            (
                "Put the list together by itself again?",
                "The order you gave it is forgotten: the satellite channels take their own numbers and the internet channels follow them.",
            )
        } else {
            (
                "Back to the playlists' order?",
                "The order you gave the IPTV list is forgotten: its channels go back to their playlists and groups, in the order arranged there.",
            )
        };
        let dialog = Dialog::confirm(t(title).to_owned(), t(body), t("Reset"), Purpose::ResetOrder(mixed));
        self.show_dialog(dialog, true, window, cx);
    }

    fn manager_set_in_list(&mut self, rows: Vec<usize>, list: CustomList, add: bool, cx: &mut Context<Self>) {
        let Some(m) = self.manager.as_ref() else { return };
        let keys: Vec<String> = rows.iter().map(|&i| m.rows[i].key().to_owned()).collect();
        self.manager_run(t("Saving..."), changes::LISTS, move || actions::set_in_list(list.id, &list.name, &keys, add), |_, _| {}, cx);
    }

    fn ask_new_list(&mut self, rows: Vec<usize>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(m) = self.manager.as_ref() else { return };
        let keys = rows.iter().map(|&i| m.rows[i].key().to_owned()).collect();
        let mut dialog = Dialog::new(t("New list").to_owned(), Purpose::NewList(keys));
        let mut field = Field::new(cx);
        field.placeholder = "A name for the list";
        dialog.fields.push(field);
        dialog.primary = Some(t("Save").to_owned());
        self.show_dialog(dialog, true, window, cx);
    }

    fn ask_categories(&mut self, rows: Vec<usize>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(m) = self.manager.as_ref() else { return };
        let satellite = m.of_source(&rows, ChannelSource::Satellite);
        let ticks = m
            .categories
            .iter()
            .map(|c| (c.name.clone(), satellite.iter().filter(|&&i| m.rows[i].channel.categories.contains(&c.code)).count()))
            .collect();
        let keys = satellite.iter().map(|&i| m.rows[i].key().to_owned()).collect();
        let mut dialog = Dialog::new(t("Satellite categories").to_owned(), Purpose::Categories(keys));
        dialog.ticks = ticks;
        dialog.chosen = satellite.len();
        dialog.close = t("Close").to_owned();
        dialog.enter_is_primary = false;
        self.show_dialog(dialog, true, window, cx);
    }

    fn ask_number(&mut self, rows: Vec<usize>, from_menu: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(m) = self.manager.as_ref() else { return };
        let keys = rows.iter().map(|&i| m.rows[i].key().to_owned()).collect();
        let title = if from_menu { t("Move before a number") } else { t("Move to a number") };
        let mut dialog = Dialog::new(title.to_owned(), Purpose::MoveToNumber(keys));
        let mut field = Field::labelled("Number", "", cx);
        field.digits_only = true;
        dialog.fields.push(field);
        if !from_menu {
            dialog.note = Some(
                t(if m.query.mixed {
                    "In the All list a channel can go on any number; the operator's channels on Automatic keep theirs."
                } else {
                    "Satellite channels move within their satellite's list, television and radio together; internet channels anywhere in the IPTV list."
                })
                .to_owned(),
            );
        }
        dialog.primary = Some(t("Move").to_owned());
        self.show_dialog(dialog, true, window, cx);
    }

    /// One name for a single row, or find and replace for several; the provider's name, when known, is the
    /// secondary button.
    fn rename_quick(&mut self, rows: Vec<usize>, from_menu: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(m) = self.manager.as_ref() else { return };
        if rows.len() == 1 {
            let entry = &m.rows[rows[0]];
            let has_alias = entry.channel.iptv.as_ref().is_some_and(|c| !c.alias.is_empty());
            let title = if from_menu { f("Rename {0}", &[&entry.channel.name]) } else { t("Rename").to_owned() };
            let mut dialog = Dialog::new(title, Purpose::RenameOne(entry.key().to_owned()));
            let label = if from_menu { None } else { Some("Name") };
            let mut field = Field::labelled("Name", &entry.channel.name, cx);
            field.label = label;
            dialog.fields.push(field);
            dialog.primary = Some(t("Save").to_owned());
            if has_alias && !from_menu {
                dialog.secondary = Some(t("The provider's name").to_owned());
            }
            return self.show_dialog(dialog, true, window, cx);
        }
        let has_aliases = rows.iter().any(|&i| m.rows[i].channel.iptv.as_ref().is_some_and(|c| !c.alias.is_empty()));
        let keys = rows.iter().map(|&i| m.rows[i].key().to_owned()).collect();
        let title = if from_menu { f("Replace in {0} names", &[&rows.len()]) } else { t("Replace in names").to_owned() };
        let mut dialog = Dialog::new(title, Purpose::Replace(keys));
        dialog.fields.push(Field::labelled("Find", "", cx));
        dialog.fields.push(Field::labelled("Replace with", "", cx));
        dialog.primary = Some(t("Replace").to_owned());
        if has_aliases && !from_menu {
            dialog.secondary = Some(t("The providers' names").to_owned());
        }
        self.show_dialog(dialog, true, window, cx);
    }

    fn manager_rename_channel(&mut self, key: &str, name: &str, cx: &mut Context<Self>) {
        let Some(m) = self.manager.as_ref() else { return };
        let Some(index) = m.find(key) else { return };
        let channel = m.rows[index].channel.clone();
        let name = name.trim().to_owned();
        if channel.satellite_channel.is_some() {
            if name.is_empty() || name == channel.name {
                return;
            }
            self.manager_run(t("Saving..."), changes::SATELLITE, move || actions::rename(&channel, &name), |_, _| {}, cx);
        } else if channel.iptv.is_some() {
            self.manager_run(t("Saving..."), changes::IPTV, move || actions::rename(&channel, &name), |_, _| {}, cx);
        }
    }

    fn manager_replace_in_names(&mut self, keys: &[String], find: &str, replace: &str, cx: &mut Context<Self>) {
        let Some(m) = self.manager.as_ref() else { return };
        if find.is_empty() {
            return;
        }
        let renames: Vec<(ManagedChannel, String)> = keys
            .iter()
            .filter_map(|k| m.find(k))
            .map(|i| &m.rows[i].channel)
            .map(|c| (c.clone(), replace_ignoring_case(&c.name, find, replace).trim().to_owned()))
            .filter(|(c, name)| !name.is_empty() && *name != c.name)
            .collect();
        if renames.is_empty() {
            return self.manager_done(Some(t("Nothing to change.").to_owned()), cx);
        }
        self.manager_run(
            t("Saving..."),
            changes::SATELLITE | changes::IPTV,
            move || actions::replace_in_names(&renames),
            |_, _| {},
            cx,
        );
    }

    fn manager_reset_names(&mut self, rows: Vec<usize>, cx: &mut Context<Self>) {
        let Some(m) = self.manager.as_ref() else { return };
        let internet: Vec<(i64, String)> =
            rows.iter().filter_map(|&i| m.rows[i].channel.iptv.as_ref()).map(|c| (c.source_id, c.name.clone())).collect();
        self.manager_run(t("Saving..."), changes::IPTV, move || actions::reset_names(&internet), |_, _| {}, cx);
    }

    fn manager_set_backup(&mut self, rows: Vec<usize>, variant: Option<IptvChannel>, none: bool, cx: &mut Context<Self>) {
        let Some(m) = self.manager.as_ref() else { return };
        let keys: Vec<String> = m.of_source(&rows, ChannelSource::Satellite).iter().map(|&i| m.rows[i].key().to_owned()).collect();
        self.manager_run(
            t("Saving..."),
            changes::IPTV,
            move || actions::set_backup(&keys, variant.as_ref(), none),
            |_, _| {},
            cx,
        );
    }

    fn ask_backup(&mut self, rows: Vec<usize>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(m) = self.manager.as_ref() else { return };
        let Some(&first) = rows.first() else { return };
        let keys = rows.iter().map(|&i| m.rows[i].key().to_owned()).collect();
        let mut dialog = Dialog::new(f("Internet source for {0}", &[&m.rows[first].channel.name]), Purpose::BackupSearch(keys));
        dialog.body = Some(t("Type part of the name, then choose the channel.").to_owned());
        let mut field = Field::new(cx);
        field.placeholder = "Search the IPTV list";
        dialog.fields.push(field);
        self.show_dialog(dialog, true, window, cx);
    }

    fn search_internet(&mut self, in_manager: bool, _: &mut Context<Self>) {
        if !in_manager {
            let text = self.list_dialog.as_ref().map(|d| d.text(0).trim().to_owned()).unwrap_or_default();
            let home = self.tv.lists.preferred_country.clone();
            let channels = self.tv.lists.iptv.iter().filter_map(|r| r.iptv.as_ref());
            let found = if text.chars().count() >= 2 { dialogs::find_internet(channels, &text, &home, 40) } else { Vec::new() };
            if let Some(dialog) = self.list_dialog.as_mut() {
                dialog.found = found;
            }
            return;
        }
        let Some(m) = self.manager.as_mut() else { return };
        let home = m.mixed.as_ref().map(|x| x.home_country().to_owned()).unwrap_or_default();
        let text = m.dialog.as_ref().map(|d| d.text(0).trim().to_owned()).unwrap_or_default();
        let found =
            if text.chars().count() >= 2 { dialogs::find_internet(m.visible_internet(), &text, &home, 40) } else { Vec::new() };
        if let Some(dialog) = m.dialog.as_mut() {
            dialog.found = found;
        }
    }

    fn backup_picked(&mut self, in_manager: bool, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        if !in_manager {
            let Some(dialog) = self.list_dialog.take() else { return };
            window.focus(&self.tv.focus);
            cx.notify();
            let Some(channel) = dialog.found.get(index).cloned() else { return };
            match dialog.purpose {
                Purpose::WatchSearch(row) => self.watch_over_internet(row, Some(channel), cx),
                Purpose::BackupSearch(keys) => {
                    let row = keys.first().and_then(|k| self.tv.all().iter().find(|r| &r.key == k).cloned());
                    if let Some(row) = row {
                        self.choose_backup(row, Some(channel), false, cx);
                    }
                }
                _ => {}
            }
            return;
        }
        let Some(m) = self.manager.as_mut() else { return };
        let Some(dialog) = m.dialog.take() else { return };
        let (Purpose::BackupSearch(keys), Some(channel)) = (dialog.purpose, dialog.found.get(index).cloned()) else { return };
        let rows: Vec<usize> = keys.iter().filter_map(|k| m.find(k)).collect();
        window.focus(&self.tv.focus);
        self.manager_set_backup(rows, Some(channel), false, cx);
    }

    fn dialog_tick(&mut self, in_manager: bool, index: usize, set: bool, cx: &mut Context<Self>) {
        if !in_manager {
            return;
        }
        let Some(m) = self.manager.as_mut() else { return };
        let Some(dialog) = m.dialog.as_mut() else { return };
        let Purpose::Categories(keys) = dialog.purpose.clone() else { return };
        let Some(code) = m.categories.get(index).map(|c| c.code) else { return };
        if let Some(tick) = dialog.ticks.get_mut(index) {
            tick.1 = if set { dialog.chosen } else { 0 };
        }
        self.manager_set_category(&keys, code, set, cx);
    }

    /// Handles a dialog button with what was typed.
    fn dialog_button(&mut self, in_manager: bool, button: Button, window: &mut Window, cx: &mut Context<Self>) {
        let Some(dialog) = self.dialog_of(in_manager) else { return };
        if dialog.purpose.searches() && button == Button::Primary {
            // Enter on the only match takes it.
            if dialog.found.len() == 1 {
                return self.backup_picked(in_manager, 0, window, cx);
            }
            return;
        }
        let purpose = dialog.purpose.clone();
        let texts: Vec<String> = dialog.fields.iter().map(|f| f.text.clone()).collect();
        self.close_dialog(in_manager, window, cx);
        let text = texts.first().cloned().unwrap_or_default();
        if !in_manager {
            if button == Button::Primary {
                self.list_dialog_done(purpose, text, cx);
            }
            return;
        }
        let rows_of = |app: &AlptraApp, keys: &[String]| -> Vec<usize> {
            app.manager.as_ref().map(|m| keys.iter().filter_map(|k| m.find(k)).collect()).unwrap_or_default()
        };
        match (purpose, button) {
            (Purpose::RemoveSatellite(keys), Button::Primary) => remove_when_idle(self, keys.into_iter().collect(), cx),
            (Purpose::ResetOrder(mixed), Button::Primary) => {
                let changed = if mixed { changes::MIXED } else { changes::IPTV };
                self.manager_run(t("Saving..."), changed, move || actions::reset_order(mixed), |_, _| {}, cx);
            }
            (Purpose::NewList(keys), Button::Primary) => {
                let name = text.trim().to_owned();
                if !name.is_empty() {
                    self.manager_run(t("Saving..."), changes::LISTS, move || actions::new_list(&name, &keys), |_, _| {}, cx);
                }
            }
            (Purpose::MoveToNumber(keys), Button::Primary) => {
                if let Ok(number) = text.trim().parse::<i32>() {
                    let rows = rows_of(self, &keys);
                    self.manager_move_rows(rows, MovePlace::BeforeNumber, None, Some(number.max(1)), cx);
                }
            }
            (Purpose::RenameOne(key), Button::Primary) => self.manager_rename_channel(&key, &text, cx),
            (Purpose::RenameOne(key), Button::Secondary) => self.manager_rename_channel(&key, "", cx),
            (Purpose::Replace(keys), Button::Primary) => {
                let replace = texts.get(1).cloned().unwrap_or_default();
                self.manager_replace_in_names(&keys, &text, &replace, cx);
            }
            (Purpose::Replace(keys), Button::Secondary) => {
                let rows = rows_of(self, &keys);
                let internet = self.manager.as_ref().map(|m| m.of_source(&rows, ChannelSource::Iptv)).unwrap_or_default();
                self.manager_reset_names(internet, cx);
            }
            (Purpose::SaveFilter, Button::Primary) => {
                let name = text.trim().to_owned();
                let Some(json) = self.manager.as_ref().map(|m| m.query.to_json()) else { return };
                if name.is_empty() {
                    return;
                }
                tv::work(
                    cx,
                    {
                        let (name, json) = (name.clone(), json.clone());
                        move || actions::save_filter(&name, &json)
                    },
                    move |app, saved, cx| match saved {
                        Ok(()) => {
                            log::info!("channel manager: filter {name} saved: {json}");
                            app.manager_done(Some(f("Filter {0} saved.", &[&name])), cx);
                        }
                        Err(e) => {
                            log::warn!("channel manager: filter not saved: {e:#}");
                            app.manager_done(Some(t("The change could not be saved.").to_owned()), cx);
                        }
                    },
                );
            }
            _ => {}
        }
    }
}

/// Removes satellite channels once the preceding work (Delete hides internet ones first) is done.
fn remove_when_idle(app: &mut AlptraApp, keys: HashSet<String>, cx: &mut Context<AlptraApp>) {
    let Some(m) = app.manager.as_ref() else { return };
    if m.working.is_some() {
        tv::after(cx, Duration::from_millis(100), move |app, cx| remove_when_idle(app, keys, cx));
        return;
    }
    app.manager_run(t("Removing..."), changes::SATELLITE, move || actions::remove_satellite(keys), |_, _| {}, cx);
}

/// Shows a message once the table reload after a change is in.
fn wait_for_read(cx: &mut Context<AlptraApp>, serial: u64, said: String) {
    tv::after(cx, Duration::from_millis(50), move |app, cx| {
        let Some(m) = app.manager.as_ref().filter(|m| m.read_serial == serial) else { return };
        if m.working.is_some() {
            wait_for_read(cx, serial, said);
        } else {
            app.manager_done(Some(said), cx);
        }
    });
}

/// Applies a move's new places to the table rows; the table follows the numbers.
fn apply_move_places(m: &mut Manager, outcome: &Outcome) {
    for e in m.rows.iter_mut() {
        if let Some(channel) = outcome.satellite_places.get(e.key()) {
            e.channel.number = channel.number;
            e.channel.satellite_channel = Some(channel.clone());
        } else if let Some(&number) = outcome.internet_places.get(e.key()) {
            e.channel.number = number;
        }
    }
    for &i in &m.shown {
        m.rows[i].use_list_number(&m.query);
    }
    m.shown = table::sorted(&m.rows, m.shown.clone(), m.sort, m.descending, &m.query);
}

/// Replaces every case-insensitive occurrence of `find` in `text`.
fn replace_ignoring_case(text: &str, find: &str, replace: &str) -> String {
    let lower = |s: &str| -> Vec<char> { s.chars().map(|c| c.to_lowercase().next().unwrap_or(c)).collect() };
    let chars: Vec<char> = text.chars().collect();
    let hay = lower(text);
    let needle = lower(find);
    if needle.is_empty() {
        return text.to_owned();
    }
    let mut out = String::with_capacity(text.len());
    let mut i = 0;
    while i < chars.len() {
        if hay[i..].starts_with(&needle) {
            out.push_str(replace);
            i += needle.len();
        } else {
            out.push(chars[i]);
            i += 1;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::replace_ignoring_case;

    #[test]
    fn replacing_ignores_case() {
        assert_eq!(replace_ignoring_case("TRT 1 HD", "hd", "").trim(), "TRT 1");
        assert_eq!(replace_ignoring_case("Show tv", "TV", "TV"), "Show TV");
        assert_eq!(replace_ignoring_case("abc", "x", "y"), "abc");
    }
}
