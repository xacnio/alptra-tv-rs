//! Renaming, removing and moving channels of the main window's list from its menu or keyboard.
//! Lists that cannot be edited here show the reason once, pointing to where they can be.

use alptra_engine::catalog::editor::ChannelEditor;
use alptra_engine::catalog::{ChannelCatalog, EditResult, TkgsMode};
use alptra_engine::iptv::store::IptvStore;
use alptra_engine::iptv::IptvMove;
use alptra_engine::lists::number_plan;
use gpui::{Context, KeyDownEvent, Window};

use super::dialogs::{Dialog, Field, Purpose};
use crate::app::rows::{ListSource, Row};
use crate::app::tv::{self, Severity};
use crate::app::AlptraApp;
use crate::i18n::{f, t};

impl AlptraApp {
    fn list_is_theirs(&self, row: &Row) -> bool {
        row.iptv.is_none()
            && row
                .satellite
                .as_ref()
                .and_then(|c| self.tv.lists.satellites.get(&c.satellite_id))
                .is_some_and(|s| s.tkgs_mode == TkgsMode::Automatic)
    }

    /// Shows why the list cannot be edited here, if so. Returns whether it can.
    fn may_edit_list(&mut self, row: &Row, cx: &mut Context<Self>) -> bool {
        let why = match self.tv.source {
            ListSource::Iptv => "An internet channel keeps its playlist's name; move or hide it from its menu.",
            ListSource::Mixed => "This list keeps the channels' names from their own lists; rename them there. Here channels are moved with Ctrl+Up and Ctrl+Down, an internet channel can be hidden, and a satellite channel given another internet source.",
            ListSource::Custom => "A list of your own keeps the channels' names; rename them in their own list, or give an internet channel a name of its own in the channel manager.",
            ListSource::Satellite if self.list_is_theirs(row) => "This is the operator's list, kept as it is sent. To arrange it yourself, set the operator's list to Customisable in Settings, TKGS.",
            ListSource::Satellite => return true,
        };
        self.notify_user(t(why).to_owned(), Severity::Informational, false, cx);
        false
    }

    pub(in crate::app) fn rename_list_channel(&mut self, row: Row, window: &mut Window, cx: &mut Context<Self>) {
        if !self.may_edit_list(&row, cx) {
            return;
        }
        let mut dialog = Dialog::new(t("Rename channel").to_owned(), Purpose::RenameListChannel(row.clone()));
        let mut field = Field::new(cx);
        field.text = row.name.clone();
        field.selected = true;
        dialog.fields.push(field);
        dialog.primary = Some(t("Rename").to_owned());
        self.show_dialog(dialog, false, window, cx);
    }

    pub(in crate::app) fn remove_list_channel(&mut self, row: Row, window: &mut Window, cx: &mut Context<Self>) {
        if self.tv.source == ListSource::Custom {
            return self.remove_from_custom_list(row, cx);
        }
        if row.iptv.is_some() {
            return self.hide_iptv_channel(row, cx);
        }
        if !self.may_edit_list(&row, cx) {
            return;
        }
        let dialog = Dialog::confirm(
            f("Remove {0}?", &[&row.name]),
            t("It leaves the list but stays known to the receiver; a later list update or scan can bring it back."),
            t("Remove"),
            Purpose::RemoveListChannel(row),
        );
        self.show_dialog(dialog, false, window, cx);
    }

    /// Ctrl+Up / Ctrl+Down: moves within the whole list, not just the filtered view.
    pub(in crate::app) fn move_list_channel(&mut self, delta: i32, cx: &mut Context<Self>) {
        let Some(row) = self.selected_row() else { return };
        self.move_row_by(row, delta, cx);
    }

    /// Moves a channel one step in the shown list, as Ctrl+Up / Ctrl+Down do for the highlighted one.
    pub(in crate::app) fn move_row_by(&mut self, row: Row, delta: i32, cx: &mut Context<Self>) {
        let how = if delta < 0 { IptvMove::Up } else { IptvMove::Down };
        match self.tv.source {
            ListSource::Custom => {
                let list = self.tv.custom_list;
                let key = row.key.clone();
                let name = row.name.clone();
                tv::work(
                    cx,
                    move || IptvStore::open(None).and_then(|s| s.move_in_custom_list(list, &key, how)),
                    move |app, moved, cx| match moved {
                        Ok(true) => {
                            log::info!("list {list}: {name} moved {how:?}");
                            app.reload_lists(Some(row.key.clone()), cx);
                        }
                        Ok(false) => {}
                        Err(e) => log::warn!("list move failed: {e}"),
                    },
                );
            }
            ListSource::Mixed => self.move_in_mixed_list(row, how, cx),
            _ if row.iptv.is_some() => self.move_iptv_channel(row, how, cx),
            _ => {
                if !self.may_edit_list(&row, cx) {
                    return;
                }
                let all = self.tv.all();
                let Some(index) = all.iter().position(|r| r.key == row.key) else { return };
                let target = index as i32 + delta;
                if target < 0 || target >= all.len() as i32 {
                    return;
                }
                let (Some(moved), Some(neighbour)) = (row.satellite.clone(), all[target as usize].satellite.clone()) else {
                    return;
                };
                self.apply_list_edit(row, move |editor| editor.move_channel(&moved, &neighbour), cx);
            }
        }
    }

    /// Internet channel menu move: within the mixed list there, otherwise across the IPTV list's groups.
    pub(in crate::app) fn move_iptv_row(&mut self, row: Row, how: IptvMove, cx: &mut Context<Self>) {
        if self.tv.source == ListSource::Mixed {
            self.move_in_mixed_list(row, how, cx);
        } else if row.iptv.is_some() {
            self.move_iptv_channel(row, how, cx);
        }
    }

    fn move_iptv_channel(&mut self, row: Row, how: IptvMove, cx: &mut Context<Self>) {
        let Some(channel) = row.iptv.clone() else { return };
        tv::work(
            cx,
            move || IptvStore::open(None).and_then(|s| s.move_channel(channel.source_id, &channel.name, how)),
            move |app, moved, cx| match moved {
                Ok(true) => {
                    log::info!("iptv: {} moved {how:?}", row.name);
                    app.reload_lists(Some(row.key.clone()), cx);
                }
                Ok(false) => {}
                Err(e) => log::warn!("iptv move failed: {e}"),
            },
        );
    }

    /// One step in the mixed list with its own numbers: a free number on the way is taken, and a channel from an
    /// operator's list on Automatic is neither moved nor pushed.
    fn move_in_mixed_list(&mut self, row: Row, how: IptvMove, cx: &mut Context<Self>) {
        let mut list: Vec<Row> = Vec::new();
        for r in &self.tv.lists.mixed {
            if !list.iter().any(|seen| seen.key == r.key) {
                list.push(r.clone());
            }
        }
        let name = row.name.clone();
        tv::work(
            cx,
            move || -> anyhow::Result<Option<i32>> {
                let kinds = match ChannelCatalog::open(None) {
                    Ok(catalog) => catalog.list_kinds()?,
                    Err(_) => Default::default(),
                };
                let pinned = |r: &Row| {
                    r.iptv.is_none()
                        && r.satellite.as_ref().is_some_and(|c| kinds.get(&c.satellite_id).is_some_and(|k| k.automatic))
                };
                if pinned(&row) {
                    return Ok(Some(-1));
                }
                let Some(at) = list.iter().position(|r| r.key == row.key) else { return Ok(None) };
                let entries: Vec<number_plan::Entry> =
                    list.iter().map(|r| number_plan::Entry::new(r.key.clone(), r.number, pinned(r))).collect();
                let now = list[at].number;
                let up = matches!(how, IptvMove::Up | IptvMove::Top);
                // Past an operator's channel with no free number next to it: the next place along.
                let anchors: Vec<usize> = match how {
                    IptvMove::Up => (0..at).rev().collect(),
                    IptvMove::Top => (0..at).collect(),
                    IptvMove::Down => (at + 2..at + 2 + list.len().saturating_sub(at + 1)).collect(),
                    IptvMove::Bottom => vec![list.len()],
                };
                let mut numbers = None;
                for anchor in anchors.into_iter().take(64) {
                    let before = list.get(anchor).map(|r| r.key.as_str());
                    let tried = number_plan::place(&entries, [row.key.as_str()], before, None);
                    let number = tried[&row.key];
                    if number > 0 && (if up { number < now } else { number > now }) {
                        numbers = Some(tried);
                        break;
                    }
                }
                let Some(numbers) = numbers else { return Ok(None) };
                let store = IptvStore::open(None)?;
                let arranged = !store.mixed_places()?.is_empty();
                let changed: Vec<(String, i32)> = numbers
                    .iter()
                    .filter(|(key, number)| {
                        let entry = entries.iter().find(|e| &e.key == *key).expect("entry");
                        !entry.pinned && (!arranged || entry.number != **number)
                    })
                    .map(|(key, number)| (key.clone(), *number))
                    .collect();
                store.set_mixed_places(changed)?;
                Ok(Some(numbers[&row.key]))
            },
            move |app, result, cx| match result {
                Ok(Some(-1)) => app.notify_user(
                    t("The operator's list is on Automatic: its channels keep the operator's numbers. Other channels can go on the numbers it leaves empty.").to_owned(),
                    Severity::Informational,
                    false,
                    cx,
                ),
                Ok(Some(number)) => {
                    log::info!("mixed list: {name} moved {how:?}, now {number}");
                    let key = app.selected_row().map(|r| r.key);
                    app.reload_lists(key, cx);
                }
                Ok(None) => {}
                Err(e) => log::warn!("mixed move failed: {e}"),
            },
        );
    }

    fn remove_from_custom_list(&mut self, row: Row, cx: &mut Context<Self>) {
        let list = self.tv.custom_list;
        let key = row.key.clone();
        tv::work(
            cx,
            move || IptvStore::open(None).and_then(|s| s.remove_from_custom_list(list, &[key])),
            move |app, removed, cx| match removed {
                Ok(_) => {
                    app.notify_user(f("{0} taken out of the list.", &[&row.name]), Severity::Informational, false, cx);
                    app.reload_lists(None, cx);
                }
                Err(e) => log::warn!("list change failed: {e}"),
            },
        );
    }

    /// Delete on an internet channel: hides it from the list; it can be restored in the settings.
    pub(in crate::app) fn hide_iptv_channel(&mut self, row: Row, cx: &mut Context<Self>) {
        let Some(channel) = row.iptv.clone() else { return };
        let shown = channel.display_name();
        tv::work(
            cx,
            move || IptvStore::open(None).and_then(|s| s.set_channel_hidden(channel.source_id, &channel.name, true)),
            move |app, hidden, cx| match hidden {
                Ok(()) => {
                    app.notify_user(
                        f("{0} is hidden. Settings, Hidden IPTV channels brings it back.", &[&shown]),
                        Severity::Informational,
                        false,
                        cx,
                    );
                    app.reload_lists(None, cx);
                }
                Err(e) => log::warn!("iptv hide failed: {e}"),
            },
        );
    }

    /// Hides a group in each named playlist; it can be restored from the IPTV groups settings.
    pub(in crate::app) fn hide_iptv_group(&mut self, sources: Vec<i64>, group: String, cx: &mut Context<Self>) {
        let mut sources = sources;
        sources.sort_unstable();
        sources.dedup();
        let title = group.clone();
        tv::work(
            cx,
            move || -> anyhow::Result<()> {
                let store = IptvStore::open(None)?;
                for source in sources {
                    store.set_groups_hidden(source, &[title.as_str()], true)?;
                }
                Ok(())
            },
            move |app, hidden, cx| match hidden {
                Ok(()) => {
                    if app.tv.view.iptv_group.as_deref() == Some(group.as_str()) {
                        app.tv.view.iptv_group = None;
                        app.save_view();
                    }
                    app.notify_user(
                        f("Group {0} is hidden. Settings, IPTV groups brings it back.", &[&crate::app::rows::group_name(Some(&group))]),
                        Severity::Informational,
                        false,
                        cx,
                    );
                    let keep = app.tv.current.as_ref().map(|r| r.key.clone());
                    app.reload_lists(keep, cx);
                }
                Err(e) => log::warn!("iptv hide group failed: {e}"),
            },
        );
    }

    fn apply_list_edit(
        &mut self,
        row: Row,
        edit: impl FnOnce(&mut ChannelEditor) -> anyhow::Result<EditResult> + Send + 'static,
        cx: &mut Context<Self>,
    ) {
        tv::work(
            cx,
            move || ChannelEditor::open(None).and_then(|mut editor| edit(&mut editor)),
            move |app, result, cx| {
                let said = match result {
                    Ok(EditResult::Ok) => return app.reload_lists(Some(row.key.clone()), cx),
                    Ok(EditResult::NotAllowed) => {
                        "This satellite follows its TKGS list automatically. Make the list customisable to edit it."
                    }
                    Ok(EditResult::Failed) => "The change could not be made.",
                    Err(e) => {
                        log::warn!("edit failed: {e}");
                        "The change could not be saved."
                    }
                };
                app.notify_user(t(said).to_owned(), Severity::Warning, false, cx);
            },
        );
    }

    /// Handles the answer to the main window's own dialog.
    pub(super) fn list_dialog_done(&mut self, purpose: Purpose, text: String, cx: &mut Context<Self>) {
        match purpose {
            Purpose::RenameListChannel(row) => {
                let Some(channel) = row.satellite.clone() else { return };
                self.apply_list_edit(row, move |editor| editor.rename(&channel, &text), cx);
            }
            Purpose::RemoveListChannel(row) => {
                let Some(channel) = row.satellite.clone() else { return };
                self.apply_list_edit(row, move |editor| editor.remove(&channel), cx);
            }
            Purpose::TeletextPage => self.teletext_page_chosen(&text, cx),
            purpose => self.list_menu_dialog_done(purpose, text, cx),
        }
    }

    /// Keys while the window's own dialog is open without a text field. Returns true if one is open.
    pub(in crate::app) fn list_dialog_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some(dialog) = self.list_dialog.as_ref() else { return false };
        match event.keystroke.key.as_str() {
            "escape" => self.close_dialog(false, window, cx),
            "enter" => {
                let button = if dialog.enter_is_primary { super::dialogs::Button::Primary } else { super::dialogs::Button::Close };
                self.dialog_button(false, button, window, cx);
            }
            _ => {}
        }
        true
    }
}
