//! The window's side of the lists: loading them off the window's thread, the source and the filters,
//! favourites, the highlighted row and stepping through the channels.

use std::rc::Rc;

use alptra_engine::catalog::category_codes;
use alptra_engine::catalog::writer::CatalogWriter;
use alptra_engine::iptv::store::IptvStore;
use futures::StreamExt;
use gpui::{Context, ScrollStrategy};

use super::rows::{self, KindFilter, ListSource, ListView, Lists, Row};
use super::tv::{self, Severity, Startup};
use super::AlptraApp;
use crate::i18n::t;

impl AlptraApp {
    /// Once, as the program starts: the receiver claimed, the settings and the lists read, the last channel.
    pub(super) fn start_tv(&mut self, cx: &mut Context<Self>) {
        if let Some(results) = self.tv.logos.start() {
            self.pump_logos(results, cx);
        }
        // Owned by the window's thread: the claim is a mutex the thread holding it must keep.
        match alptra_engine::daemon::TunerOwnership::try_acquire() {
            Ok(ownership) => {
                log::info!("receiver claimed");
                self.tv.ownership = Some(ownership);
            }
            Err(reason) => {
                log::info!("receiver refused: {reason}");
                self.tv.receiver_text = reason.clone();
                self.tv.receiver_busy = true;
                self.refusal = Some(reason);
            }
        }
        tv::work(cx, tv::read_startup, |app, startup, cx| app.started(startup, cx));
        self.start_recordings(cx);
    }

    fn started(&mut self, startup: Startup, cx: &mut Context<Self>) {
        let Startup { settings, source, custom_list, view, last_channel, sound_leads, shortcuts } = startup;
        self.tv.panel_width = settings.panel_width;
        self.subtitles.style = settings.subtitle_style;
        self.subtitles.audio_languages = settings.audio_languages.clone();
        self.subtitles.languages = settings.subtitle_languages.clone();
        self.ambient.on = settings.ambient_light;
        self.ambient.dim = settings.ambient_dim as f32 / 100.;
        self.start_ambient(cx);
        self.configure_discord(cx);
        self.set_copyright_stored(settings.copyright_mode, cx);
        self.start_copyright(cx);
        let (font_scale, transparency) = (settings.font_scale, settings.transparency);
        self.tv.settings = settings;
        if font_scale != 130 {
            self.set_interface_size(font_scale, cx);
        }
        self.set_transparency(transparency, cx);
        self.tv.source = source;
        self.tv.custom_list = custom_list;
        self.tv.search_open = !view.search.is_empty();
        self.tv.view = view;
        self.tv.last_channel = last_channel;
        self.tv.sound_leads = sound_leads;
        self.tv.shortcuts = shortcuts;
        self.start_remote_input(cx);
        log::info!(
            "volume {}{}; list {:?}",
            self.tv.settings.volume,
            if self.tv.settings.muted { " muted" } else { "" },
            self.tv.source
        );
        if let Some(reason) = self.refusal.clone() {
            if self.tv.source == ListSource::Satellite {
                self.show_message(t("Receiver unavailable"), &crate::i18n::t_owned(&reason), cx);
            } else {
                self.notify_user(crate::i18n::t_owned(&reason), Severity::Warning, false, cx);
            }
        }
        self.reload_lists(None, cx);
        if self.tv.ownership.is_some() {
            self.warm_up_receiver(cx);
        }
        self.start_sync(cx);
        self.start_tuner_share(cx);
        self.start_iptv_updates(cx);
    }

    /// Reads the lists again and shows them, the highlight kept on `keep` or the channel on screen.
    pub(super) fn reload_lists(&mut self, keep: Option<String>, cx: &mut Context<Self>) {
        let source = self.tv.source;
        let custom = self.tv.custom_list;
        let list_server = self.network_list_server();
        tv::work(
            cx,
            move || rows::load(source, custom, list_server, chrono::Utc::now()),
            move |app, lists, cx| {
                // The source changed while this was being read: read it again for the new one.
                if app.tv.source != source || app.tv.custom_list != custom {
                    app.reload_lists(keep, cx);
                    return;
                }
                app.apply_lists(lists, keep, cx);
            },
        );
    }

    fn apply_lists(&mut self, lists: Lists, keep: Option<String>, cx: &mut Context<Self>) {
        let first = !self.tv.loaded;
        // A removed user list falls back to the satellite list.
        if self.tv.source == ListSource::Custom && lists.custom_lists.iter().all(|l| l.id != self.tv.custom_list) {
            if let Some(list) = lists.custom_lists.first() {
                self.tv.custom_list = list.id;
            } else {
                self.tv.source = ListSource::Satellite;
            }
            self.tv.lists = Rc::new(lists);
            self.reload_lists(keep, cx);
            return;
        }
        if self.tv.view.category != category_codes::ALL && lists.categories.iter().all(|c| c.code != self.tv.view.category)
        {
            self.tv.view.category = category_codes::ALL;
        }
        if let Some(id) = self.tv.view.iptv_source {
            if lists.sources.iter().all(|s| s.id != id) {
                self.tv.view.iptv_source = None;
            }
        }
        self.tv.lists = Rc::new(lists);
        self.tv.loaded = true;
        self.refresh_share_list();
        self.start_vod_metadata_cache(false, cx);

        // The channel on screen is the same channel in the new rows, whichever row it is there.
        if let Some(current) = &self.tv.current {
            if let Some(same) = self.tv.all().iter().find(|row| row.key == current.key).cloned() {
                self.tv.current = Some(same);
            }
        }
        self.apply_filter();
        let target = keep.or_else(|| self.tv.current.as_ref().map(|row| row.key.clone()));
        if let Some(key) = target {
            self.select_key(&key, true);
        } else if first && self.tv.view.scroll_offset > 0.0 {
            let row = (self.tv.view.scroll_offset / ROW_HEIGHT as f64) as usize;
            self.tv.scroll.scroll_to_item(row.min(self.tv.visible.len().saturating_sub(1)), ScrollStrategy::Top);
        }
        if first {
            self.show_idle_banner();
            // The setup on a first run, else the last channel.
            self.start_initial_screen(cx);
        }
        self.refresh_open_guide(cx);
        cx.notify();
    }

    /// Narrows the list shown by the filters and the search.
    pub(super) fn apply_filter(&mut self) {
        let lists = self.tv.lists.clone();
        let mut rows = rows::filter(lists.rows(self.tv.source), &lists.iptv, self.tv.source, &self.tv.view);
        if let Some(code) = &self.tv.language {
            rows.retain(|row| row.iptv.as_ref().is_some_and(|c| c.languages().iter().any(|l| l.eq_ignore_ascii_case(code))));
        }
        // While the tiles are up the satellite channels shown are those on the carrier they share.
        if let Some(carrier) = self.multiview.carrier() {
            rows.retain(|row| super::multiview::accepts(Some(carrier), row));
        }
        self.tv.visible = Rc::new(rows);
    }

    pub(super) fn save_view(&mut self) {
        let offset = self.tv.scroll.0.borrow().base_handle.offset().y;
        self.tv.view.scroll_offset = f64::from(-f32::from(offset)).max(0.0);
        self.tv.save_iptv_text(ListView::KEY, self.tv.view.to_json());
    }

    pub(super) fn set_source(&mut self, source: ListSource, cx: &mut Context<Self>) {
        if source == self.tv.source {
            return;
        }
        self.tv.source = source;
        log::info!("channel list: {source:?}");
        self.tv.save_iptv_int("show_iptv", source.setting());
        self.tv.view.search.clear();
        self.tv.search_open = false;
        // With nothing open, the receiver's reading says nothing about the internet list.
        if source == ListSource::Iptv && self.tv.current.is_none() {
            self.tv.tuner_status = None;
        }
        self.apply_filter();
        self.reload_lists(None, cx);
        cx.notify();
    }

    pub(super) fn show_custom_list(&mut self, id: i64, cx: &mut Context<Self>) {
        self.tv.custom_list = id;
        self.tv.save_iptv_int("custom_list", id as i32);
        if self.tv.source == ListSource::Custom {
            self.reload_lists(None, cx);
        } else {
            self.set_source(ListSource::Custom, cx);
        }
    }

    pub(super) fn set_kind_filter(&mut self, filter: KindFilter, cx: &mut Context<Self>) {
        self.tv.view.filter = filter;
        self.filter_changed(cx);
    }

    pub(super) fn set_category(&mut self, code: i32, cx: &mut Context<Self>) {
        self.tv.view.category = code;
        if self.tv.source.combined() {
            self.tv.view.iptv_group = None;
            self.tv.view.iptv_source = None;
        }
        self.filter_changed(cx);
    }

    pub(super) fn set_iptv_source(&mut self, source: Option<i64>, cx: &mut Context<Self>) {
        self.tv.view.iptv_source = source;
        if self.tv.source.combined() {
            self.tv.view.category = category_codes::ALL;
        }
        if let Some(group) = self.tv.view.iptv_group.clone() {
            let still = self.tv.lists.iptv.iter().filter_map(|r| r.iptv.as_ref()).any(|c| {
                c.group == group && source.is_none_or(|id| c.source_id == id)
            });
            if !still {
                self.tv.view.iptv_group = None;
            }
        }
        self.filter_changed(cx);
    }

    pub(super) fn set_iptv_group(&mut self, group: Option<String>, cx: &mut Context<Self>) {
        self.tv.view.iptv_group = group;
        if self.tv.source.combined() {
            self.tv.view.category = category_codes::ALL;
        }
        self.filter_changed(cx);
    }

    pub(super) fn clear_filters(&mut self, cx: &mut Context<Self>) {
        let metadata = !self.tv.view.countries.is_empty() || !self.tv.view.languages.is_empty();
        self.tv.view = ListView { scroll_offset: self.tv.view.scroll_offset, ..Default::default() };
        if metadata {
            self.tv.save_metadata_filters();
        }
        self.tv.language = None;
        self.tv.search_open = false;
        self.filter_changed(cx);
    }

    /// The internet channels the country and language pages count: every one of the list's internet side.
    pub(super) fn internet_rows_shown(&self) -> impl Iterator<Item = &Row> {
        let lists = &self.tv.lists;
        let rows: &[Row] = match self.tv.source {
            ListSource::Iptv | ListSource::Mixed => &lists.iptv,
            ListSource::Custom => &lists.custom,
            _ => &[],
        };
        rows.iter().filter(|row| row.iptv.is_some())
    }

    /// A country or language ticked or unticked in the filters.
    pub(super) fn toggle_metadata_filter(&mut self, language: bool, code: String, cx: &mut Context<Self>) {
        let view = &mut self.tv.view;
        let set = if language { &mut view.languages } else { &mut view.countries };
        if !set.remove(&code) {
            set.insert(code);
        }
        log::info!("country/language filter: {}/{}", view.countries.len(), view.languages.len());
        // A group with nothing left in it is let go.
        if let Some(group) = view.iptv_group.clone() {
            let left = self.tv.lists.iptv.iter().any(|row| {
                row.iptv.as_ref().is_some_and(|c| c.group == group && view.iptv_source.is_none_or(|id| c.source_id == id))
                    && view.metadata_accepts(row)
            });
            if !left {
                view.iptv_group = None;
            }
        }
        self.tv.save_metadata_filters();
        self.filter_changed(cx);
    }

    pub(super) fn filter_changed(&mut self, cx: &mut Context<Self>) {
        self.apply_filter();
        self.save_view();
        cx.notify();
    }

    /// The search box: typed into, emptied, opened and closed.
    pub(super) fn set_search(&mut self, text: String, cx: &mut Context<Self>) {
        self.tv.view.search = text;
        self.filter_changed(cx);
    }

    pub(super) fn toggle_search(&mut self, window: &mut gpui::Window, cx: &mut Context<Self>) {
        if self.tv.search_open {
            self.tv.search_open = false;
            if !self.tv.view.search.is_empty() {
                self.tv.view.search.clear();
                self.filter_changed(cx);
            }
            window.focus(&self.tv.focus);
        } else {
            self.tv.search_open = true;
            window.focus(&self.tv.search_focus);
        }
        cx.notify();
    }

    /// The highlighted row, kept in view.
    pub(super) fn select_key(&mut self, key: &str, centre: bool) {
        self.tv.selected = Some(key.to_owned());
        if centre {
            if let Some(index) = self.tv.visible.iter().position(|row| row.key == key) {
                self.tv.scroll.scroll_to_item(index, ScrollStrategy::Center);
            }
        }
    }

    pub(super) fn selected_index(&self) -> Option<usize> {
        let key = self.tv.selected.as_ref()?;
        self.tv.visible.iter().position(|row| &row.key == key)
    }

    /// The row the edit keys act on: the highlighted one, else the one on screen.
    pub(super) fn selected_row(&self) -> Option<Row> {
        self.selected_index()
            .and_then(|i| self.tv.visible.get(i).cloned())
            .or_else(|| self.tv.current.clone())
    }

    /// Moves the highlight; the arrows in the list.
    pub(super) fn move_selection(&mut self, delta: i32, cx: &mut Context<Self>) {
        let count = self.tv.visible.len();
        if count == 0 {
            return;
        }
        let at = self.selected_index().map_or(0, |i| (i as i32 + delta).clamp(0, count as i32 - 1) as usize);
        let key = self.tv.visible[at].key.clone();
        self.tv.selected = Some(key.clone());
        self.youtube_warm_soon(Some(key), cx);
        self.tv.scroll.scroll_to_item(at, ScrollStrategy::Center);
        cx.notify();
    }

    /// Page Up and Page Down: the next channel of the list shown, round at the ends.
    pub(super) fn step_channel(&mut self, delta: i32, cx: &mut Context<Self>) {
        let count = self.tv.visible.len();
        if count == 0 {
            return;
        }
        let at = self
            .tv
            .current
            .as_ref()
            .and_then(|current| self.tv.visible.iter().position(|row| row.key == current.key));
        let index = match at {
            None => 0,
            Some(i) => (i as i32 + delta).rem_euclid(count as i32) as usize,
        };
        let next = self.tv.visible[index].clone();
        self.select_key(&next.key, true);
        self.open_channel(next, "step", cx);
    }

    pub(super) fn go_to_current(&mut self, cx: &mut Context<Self>) {
        let Some(current) = self.tv.current.clone() else {
            self.notify_user(t("No channel is on.").into(), Severity::Informational, false, cx);
            return;
        };
        if self.tv.visible.iter().all(|row| row.key != current.key) {
            self.notify_user(
                t("The channel on screen is not in the list as it stands; clear the filters or the search to reach it.")
                    .into(),
                Severity::Informational,
                false,
                cx,
            );
            return;
        }
        self.select_key(&current.key, true);
        cx.notify();
    }

    /// F: marks the highlighted channel, in the store its list keeps marks in.
    pub(super) fn toggle_favourite(&mut self, cx: &mut Context<Self>) {
        if self.tv.visible.is_empty() {
            return;
        }
        let Some(row) = self.selected_row() else { return };
        self.set_favourite(&row, !row.favourite, cx);
    }

    pub(super) fn set_favourite(&mut self, row: &Row, wanted: bool, cx: &mut Context<Self>) {
        if let Some(channel) = row.iptv.clone() {
            self.tv.write(
                move || IptvStore::open(None)?.set_favourite(channel.source_id, &channel.name, wanted),
                "favourite",
            );
        } else if let Some(wanted_channel) = row.network.clone() {
            // A paired server's channel: kept with that server's list.
            if let (Some(server), Some(key)) = (wanted_channel.list_server_id, wanted_channel.key) {
                super::settings::sharing::share_client_store().set_favourite(&server, &key, wanted);
            }
        } else if let Some(channel) = row.satellite.clone() {
            self.tv.write(
                move || CatalogWriter::open(None)?.set_favourite(channel.satellite_id, channel.service_id, wanted),
                "favourite",
            );
        } else {
            return;
        }
        let key = row.key.clone();
        let lists = Rc::make_mut(&mut self.tv.lists);
        for list in [&mut lists.satellite, &mut lists.iptv, &mut lists.mixed, &mut lists.custom] {
            for row in list.iter_mut().filter(|r| r.key == key) {
                row.favourite = wanted;
                if let Some(channel) = row.satellite.as_mut() {
                    channel.favourite = wanted;
                }
                if let Some(channel) = row.iptv.as_mut() {
                    channel.favourite = wanted;
                }
            }
        }
        if let Some(current) = self.tv.current.as_mut().filter(|c| c.key == key) {
            current.favourite = wanted;
        }
        self.apply_filter();
        cx.notify();
    }

    /// Numbers of the list shown: the highest, and the row a number belongs to.
    pub(super) fn highest_number(&self) -> i32 {
        self.tv.all().iter().map(|row| row.number).max().unwrap_or(0)
    }

    pub(super) fn row_by_number(&self, number: i32) -> Option<Row> {
        self.tv.all().iter().find(|row| row.number == number).cloned()
    }

    /// Opens the channel the window was showing when it was last closed.
    pub(super) fn resume_last_channel(&mut self, cx: &mut Context<Self>) {
        if self.tv.resumed || self.tv.current.is_some() || !self.tv.settings.open_last_channel {
            return;
        }
        // Started to show the settings: no channel opens behind them.
        if crate::args::get().has("--open-settings") {
            return;
        }
        if self.in_background || self.started_in_background {
            log::info!("last channel: started in the background, opened when the window comes back");
            self.tv.resume_when_shown = true;
            return;
        }
        self.tv.resumed = true;
        let key = self.tv.last_channel.clone();
        if key.is_empty() {
            return;
        }
        let Some(row) = self.tv.all().iter().find(|row| row.key == key).cloned() else {
            log::info!("last channel {key} is not in the list shown; opening none");
            return;
        };
        if self.tv.ownership.is_none() && !row.is_iptv() && !(self.tv.source.combined() && row.backup.is_some()) {
            log::info!("last channel {} needs the receiver, which is not ours; opening none", row.name);
            return;
        }
        log::info!("opening the last channel, {}", row.name);
        self.open_channel(row, "resume", cx);
    }

    /// Logos as their readers finish them.
    fn pump_logos(
        &mut self,
        mut results: futures::channel::mpsc::UnboundedReceiver<(String, Option<std::sync::Arc<gpui::Image>>)>,
        cx: &mut Context<Self>,
    ) {
        cx.spawn(async move |this, cx| {
            while let Some((key, image)) = results.next().await {
                let mut batch = vec![(key, image)];
                while let Ok(more) = results.try_recv() {
                    batch.push(more);
                }
                if this
                    .update(cx, |app, cx| {
                        for (key, image) in batch {
                            app.tv.logos.arrived(key, image);
                        }
                        cx.notify();
                    })
                    .is_err()
                {
                    return;
                }
            }
        })
        .detach();
    }
}

/// A list row's height: padding 8 above and below two lines, and a pixel of margin each side.
pub const ROW_HEIGHT: f32 = 58.;
