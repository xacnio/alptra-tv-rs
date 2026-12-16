//! Standalone refresh of the operator's channel list, weekly for the satellite set to Automatic. Reading
//! retunes the receiver across carriers, so it waits until the receiver is idle (no satellite channel, search,
//! recording or shared viewer). Choosing a satellite channel mid-read stops it; it is retried later.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use alptra_engine::catalog::tkgs_store::{TkgsChangeSet, TkgsUpdateReport};
use alptra_engine::catalog::writer::CatalogWriter;
use alptra_engine::catalog::{ChannelCatalog, Satellite, TkgsMode};
use alptra_engine::daemon::receiver::{self, ReceiverState};
use futures::StreamExt;
use gpui::Context;

use super::tkgs_update::{self, TkgsStop};
use crate::app::rows::Row;
use crate::app::tv;
use crate::app::AlptraApp;
use crate::i18n::{f, t};

const LAST_READ_KEY: &str = "tkgs_last_read";
const REFRESH_EVERY: Duration = Duration::from_secs(7 * 24 * 60 * 60);
/// Interval at which a due read checks for an idle receiver, and the consecutive idle checks it needs.
const LOOK_EVERY: Duration = Duration::from_secs(30);
const FREE_LOOKS_NEEDED: u32 = 2;

#[derive(Default)]
pub struct ListRefresh {
    due: Option<Satellite>,
    looking: bool,
    free_looks: u32,
    /// Set while a read runs; setting it stops the read.
    running: Option<Arc<AtomicBool>>,
    /// Satellite channel chosen during the read, opened once it finishes.
    waiting: Option<Row>,
}

enum Ended {
    NotDue,
    NoSignal,
    NoList,
    Unchanged,
    Saved(TkgsUpdateReport, TkgsChangeSet),
}

fn now_secs() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

fn due_since(last: i32) -> Option<u64> {
    let since = now_secs().saturating_sub(last.max(0) as u64);
    (since >= REFRESH_EVERY.as_secs()).then_some(since)
}

impl AlptraApp {
    /// Called once the receiver is up: notes a due read and starts waiting for an idle receiver.
    pub(in crate::app) fn schedule_list_refresh(&mut self, cx: &mut Context<Self>) {
        if self.settings_host.refresh.due.is_some() || self.settings_host.refresh.running.is_some() {
            return;
        }
        tv::work(
            cx,
            || -> Option<Satellite> {
                let catalog = ChannelCatalog::open(None).ok()?;
                let satellite = catalog
                    .satellites()
                    .ok()?
                    .into_iter()
                    .find(|dish| dish.tkgs_mode == TkgsMode::Automatic)?;
                let last = catalog.setting_int(LAST_READ_KEY, 0);
                match due_since(last) {
                    None => {
                        let days = now_secs().saturating_sub(last.max(0) as u64) as f64 / 86_400.;
                        log::info!("tkgs refresh: not due, last read {days:.1} days ago");
                        None
                    }
                    Some(since) => {
                        let when = if last <= 0 { "never".to_owned() } else { format!("{:.1} days ago", since as f64 / 86_400.) };
                        log::info!("tkgs refresh: due, last read {when}, waiting for a free receiver");
                        Some(satellite)
                    }
                }
            },
            |app, due, cx| {
                let Some(satellite) = due else { return };
                let refresh = &mut app.settings_host.refresh;
                refresh.due = Some(satellite);
                refresh.free_looks = 0;
                if !refresh.looking {
                    refresh.looking = true;
                    tv::after(cx, LOOK_EVERY, |app, cx| app.list_refresh_look(cx));
                }
            },
        );
    }

    /// A list read from the carrier is running or waiting for the receiver.
    pub(in crate::app) fn list_refresh_busy(&self) -> bool {
        let refresh = &self.settings_host.refresh;
        refresh.running.is_some() || refresh.due.is_some()
    }

    /// Retuning the receiver now would interrupt nothing.
    fn receiver_free_for_tkgs(&self) -> bool {
        self.tv.daemon.as_ref().is_some_and(|d| d.is_running())
            && self.setup.is_none()
            && !self.search_running()
            && self.settings_host.refresh.running.is_none()
            && self.tv.current.as_ref().is_none_or(|row| row.is_iptv())
            && !self.recording
            && !self.share_has_viewers()
    }

    fn list_refresh_look(&mut self, cx: &mut Context<Self>) {
        if self.settings_host.refresh.due.is_none() {
            self.settings_host.refresh.looking = false;
            return;
        }
        self.wake_receiver(cx);
        let free = self.receiver_free_for_tkgs();
        let refresh = &mut self.settings_host.refresh;
        refresh.free_looks = if free { refresh.free_looks + 1 } else { 0 };
        if refresh.free_looks < FREE_LOOKS_NEEDED {
            tv::after(cx, LOOK_EVERY, |app, cx| app.list_refresh_look(cx));
            return;
        }
        refresh.looking = false;
        let Some(satellite) = refresh.due.take() else { return };
        self.start_list_refresh(satellite, false, cx);
    }

    /// Settings button: reads the list now, due or not: on the receiver plugged in here, else on a SAT>IP
    /// server's or a paired device's.
    pub(in crate::app) fn check_tkgs_now(&mut self, satellite: Satellite, cx: &mut Context<Self>) {
        if self.settings_host.refresh.running.is_some() {
            return;
        }
        self.settings_host.refresh.due = None;
        cx.spawn(async move |this, cx| {
            let plugged = tv::blocking(|| receiver::probe().state == ReceiverState::Ready).await.unwrap_or(false);
            if plugged {
                let _ = crate::app::receiver::ensure_receiver(&this, cx).await;
            }
            let _ = this.update(cx, |app, cx| app.start_list_refresh(satellite, true, cx));
        })
        .detach();
    }

    /// The settings page's line under "Check for TKGS updates".
    fn check_said(&self, text: String, cx: &mut Context<Self>) {
        if let Some(view) = self.settings_view() {
            view.update(cx, |view, cx| view.tkgs_check_said(text, cx));
        }
    }

    fn start_list_refresh(&mut self, satellite: Satellite, forced: bool, cx: &mut Context<Self>) {
        if self.settings_host.refresh.running.is_some() {
            return;
        }
        // The weekly read only uses the receiver here; the button any receiver this device can reach.
        let begun = if forced { self.begin_search(&satellite, cx) } else { self.begin_local_search(cx) };
        let tuner = match begun {
            Ok(tuner) => tuner,
            Err(refusal) => {
                log::info!("tkgs refresh: {refusal}");
                if forced {
                    self.check_said(refusal, cx);
                    return;
                }
                self.settings_host.refresh.due = Some(satellite);
                self.settings_host.refresh.looking = true;
                tv::after(cx, LOOK_EVERY, |app, cx| app.list_refresh_look(cx));
                return;
            }
        };
        log::info!("tkgs refresh: the receiver is free, reading now");
        let cancel = Arc::new(AtomicBool::new(false));
        self.settings_host.refresh.running = Some(cancel.clone());
        self.set_receiver_state(true, t("Checking TKGS channel lists..."), cx);

        let again = satellite.clone();
        let (progress, mut said) = futures::channel::mpsc::unbounded::<String>();
        if forced {
            cx.spawn(async move |this, cx| {
                while let Some(text) = said.next().await {
                    if this.update(cx, |app, cx| app.check_said(text, cx)).is_err() {
                        return;
                    }
                }
            })
            .detach();
        }
        let job = tv::blocking(move || -> Result<Ended, TkgsStop> {
            let mut store = CatalogWriter::open(None)?;
            // Read meanwhile from the settings.
            if !forced && due_since(store.get_int(LAST_READ_KEY, 0)).is_none() {
                return Ok(Ended::NotDue);
            }
            let carriers = store.tkgs_carriers(satellite.id);
            let outcome = tkgs_update::run(
                tuner.as_ref(),
                &satellite,
                &carriers,
                |text| {
                    let _ = progress.unbounded_send(text);
                },
                &cancel,
            )?;
            let stamp = |store: &mut CatalogWriter| store.set_int(LAST_READ_KEY, now_secs() as i32);
            if outcome.lists.is_empty() {
                // No lock at all means no signal, not a missing list: the next start retries.
                if !outcome.locked {
                    return Ok(Ended::NoSignal);
                }
                stamp(&mut store)?;
                return Ok(Ended::NoList);
            }
            let changes = store.compare_tkgs(satellite.id, &outcome.lists, &outcome.categories)?;
            if !changes.has_changes() {
                stamp(&mut store)?;
                return Ok(Ended::Unchanged);
            }
            let report = store.save_tkgs(
                satellite.id,
                &outcome.lists,
                &outcome.categories,
                outcome.scrambled_marked,
            )?;
            stamp(&mut store)?;
            Ok(Ended::Saved(report, changes))
        });
        cx.spawn(async move |this, cx| {
            let ended = job.await;
            let _ = this.update(cx, |app, cx| app.list_refresh_over(ended, again, forced, cx));
        })
        .detach();
    }

    fn list_refresh_over(
        &mut self,
        ended: Option<Result<Ended, TkgsStop>>,
        satellite: Satellite,
        forced: bool,
        cx: &mut Context<Self>,
    ) {
        self.settings_host.refresh.running = None;
        let waiting = self.settings_host.refresh.waiting.take();
        self.end_search(cx);
        self.set_receiver_state(false, t("Receiver ready"), cx);
        if forced {
            let said = match &ended {
                Some(Ok(Ended::NotDue | Ended::Unchanged)) => t("The list on air is the one stored; nothing changed.").to_owned(),
                Some(Ok(Ended::NoSignal)) => t("No carrier locked: there is no signal.").to_owned(),
                Some(Ok(Ended::NoList)) => t("No list was found on any carrier.").to_owned(),
                Some(Ok(Ended::Saved(report, _))) => {
                    f("Updated: {0} lists, {1} channels.", &[&report.lists, &report.services])
                }
                Some(Err(TkgsStop::Cancelled)) => t("Stopped for a channel.").to_owned(),
                Some(Err(TkgsStop::Failed(e))) => f("The check failed: {0}", &[&format!("{e:#}")]),
                None => f("The check failed: {0}", &[&"the reading did not finish"]),
            };
            self.check_said(said, cx);
        }
        match ended {
            Some(Ok(Ended::NotDue)) => log::info!("tkgs refresh: already read"),
            Some(Ok(Ended::NoSignal)) => log::info!("tkgs refresh: no signal on any carrier, left for next time"),
            Some(Ok(Ended::NoList)) => log::info!("tkgs refresh: no list on any carrier"),
            Some(Ok(Ended::Unchanged)) => log::info!("tkgs refresh: broadcast is unchanged"),
            Some(Ok(Ended::Saved(report, changes))) => {
                log::info!(
                    "tkgs refresh: {} lists, {} channels, {} categories",
                    report.lists,
                    report.services,
                    report.categories
                );
                self.channels_changed(cx);
                self.show_tkgs_changes(&changes, cx);
            }
            Some(Err(TkgsStop::Cancelled)) if forced => log::info!("tkgs check: stopped for a channel"),
            Some(Err(TkgsStop::Cancelled)) => {
                // Not stamped: retried once the receiver is idle.
                log::info!("tkgs refresh: stopped for a channel, tried again later");
                self.settings_host.refresh.due = Some(satellite);
                self.settings_host.refresh.free_looks = 0;
                if !self.settings_host.refresh.looking {
                    self.settings_host.refresh.looking = true;
                    tv::after(cx, LOOK_EVERY, |app, cx| app.list_refresh_look(cx));
                }
            }
            Some(Err(TkgsStop::Failed(e))) => log::warn!("tkgs refresh failed: {e:#}"),
            None => log::warn!("tkgs refresh failed: the reading did not finish"),
        }
        if let Some(row) = waiting {
            let row = self.tv.all().iter().find(|r| r.key == row.key).cloned().unwrap_or(row);
            self.open_channel(row, "tkgs over", cx);
        }
    }

    /// The read's changes, per list, in a dialog over the window.
    fn show_tkgs_changes(&mut self, changes: &TkgsChangeSet, cx: &mut Context<Self>) {
        let text = changes_text(changes);
        // Deferred: the window takes the app, which is being updated here.
        cx.defer(move |cx| crate::app::shell::with_window(cx, move |app, window, cx| {
            let mut dialog = crate::app::manager::Dialog::new(
                t("TKGS channel lists were updated").to_owned(),
                crate::app::manager::Purpose::Report,
            );
            dialog.body = Some(text);
            dialog.close = t("OK").to_owned();
            dialog.enter_is_primary = false;
            app.show_dialog(dialog, false, window, cx);
        }));
    }

    /// Choosing a satellite channel during a read stops it; the channel opens when the read ends.
    pub(in crate::app) fn list_refresh_holds(&mut self, row: &Row) -> bool {
        let Some(cancel) = &self.settings_host.refresh.running else { return false };
        if !cancel.swap(true, Ordering::Relaxed) {
            log::info!("tkgs refresh: {} waits for the receiver", row.name);
        }
        self.settings_host.refresh.waiting = Some(row.clone());
        true
    }

    /// Whether the window is reading the operator's list now.
    pub(in crate::app) fn tkgs_check_in_progress(&self) -> bool {
        self.settings_host.refresh.running.is_some()
    }
}

/// Names for one kind of change, the first ten.
fn names_line(format: &str, names: &[String]) -> Option<String> {
    const LIMIT: usize = 10;
    if names.is_empty() {
        return None;
    }
    let mut shown = names.iter().take(LIMIT).cloned().collect::<Vec<_>>().join(", ");
    if names.len() > LIMIT {
        shown += &f(" and {0} more", &[&(names.len() - LIMIT)]);
    }
    Some(f(format, &[&names.len(), &shown]))
}

fn changes_text(changes: &TkgsChangeSet) -> String {
    let mut groups = Vec::new();
    for list in changes.lists.iter().filter(|list| list.has_changes()) {
        let mut lines = vec![list.name.clone()];
        if list.added_list {
            lines.push(f("New list: {0} channels.", &[&list.added_channels.len()]));
        } else if list.removed_list {
            lines.push(f("List removed: {0} channels.", &[&list.removed_channels.len()]));
        }
        if let Some(old) = &list.previous_name {
            lines.push(f("List name changed: {0} \u{2192} {1}", &[old, &list.name]));
        }
        if !list.added_list {
            lines.extend(names_line("{0} channels added: {1}", &list.added_channels));
        }
        if !list.removed_list {
            lines.extend(names_line("{0} channels removed: {1}", &list.removed_channels));
        }
        lines.extend(names_line("{0} channel names changed: {1}", &list.renamed_channels));
        lines.extend(names_line("{0} channel numbers changed: {1}", &list.renumbered_channels));
        lines.extend(names_line("{0} channel tuning details changed: {1}", &list.updated_channels));
        groups.push(lines.join("\n"));
    }
    let mut categories = vec![t("Categories").to_owned()];
    categories.extend(names_line("{0} categories added: {1}", &changes.added_categories));
    categories.extend(names_line("{0} categories removed: {1}", &changes.removed_categories));
    categories.extend(names_line("{0} category names changed: {1}", &changes.renamed_categories));
    if categories.len() > 1 {
        groups.push(categories.join("\n"));
    }
    groups.join("\n\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn due_after_a_week() {
        assert!(due_since(0).is_some());
        assert!(due_since(now_secs() as i32 - 3600).is_none());
        assert!(due_since(now_secs() as i32 - 8 * 86_400).is_some());
    }
}
