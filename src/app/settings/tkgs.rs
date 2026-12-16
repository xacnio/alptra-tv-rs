//! The operator's channel list. Unlike a search, it replaces the channel list with the operator's order,
//! numbers and names, after confirmation. It arrives over the air; no network is used.

use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use alptra_engine::catalog::satellites::TURKSAT_ORBITAL_TENTHS;
use alptra_engine::catalog::tkgs_store::{TkgsStoredList, TkgsUpdateReport};
use alptra_engine::catalog::writer::CatalogWriter;
use alptra_engine::catalog::{Satellite, TkgsListRow, TkgsMode};
use alptra_engine::daemon::SearchTuner;
use futures::StreamExt;
use gpui::{div, prelude::*, px, AnyElement, Context, FontWeight, Window};

use super::tkgs_update::{self, TkgsOutcome, TkgsStop};
use super::widgets::{self, ComboItem, DialogButton, Severity};
use super::{Dialog, DialogBody, DialogContent, SettingsEvent, SettingsView, NO_SATELLITE_YET};
use crate::app::tv;
use crate::i18n::{f, t};
use crate::theme::Palette;

#[derive(Default)]
pub struct TkgsState {
    loaded: bool,
    any_dish: bool,
    /// Satellite the list is broadcast from: Türksat's position, else one with the list enabled.
    satellite: Option<Satellite>,
    stored: Vec<TkgsStoredList>,
    /// List chosen in the box but not yet applied.
    pick: Option<i32>,
    /// Current reading status.
    saying: Option<String>,
    /// Result of the last action, until closed or the page is left.
    notice: Option<String>,
    /// What was just read, awaiting keep or discard.
    result: Option<TkgsOutcome>,
    /// Set while reading; setting it stops the read.
    reading: Option<Arc<AtomicBool>>,
    /// Where the "Check" button's read is, then how it ended.
    check_saying: Option<String>,
}

impl Drop for TkgsState {
    fn drop(&mut self) {
        if let Some(cancel) = &self.reading {
            cancel.store(true, Ordering::Relaxed);
        }
    }
}

/// The satellite the operator's list belongs to.
pub fn tkgs_satellite(dishes: &[Satellite]) -> Option<&Satellite> {
    dishes
        .iter()
        .find(|dish| dish.orbital_tenths == TURKSAT_ORBITAL_TENTHS)
        .or_else(|| dishes.iter().find(|dish| dish.tkgs_mode != TkgsMode::Off))
}

/// Summary of a found list: radio and scrambled service counts, and the first few names.
pub fn found_detail(list: &TkgsListRow) -> String {
    let scrambled = list.services.iter().filter(|s| s.scrambled).count();
    let radio = list.services.iter().filter(|s| s.service_type == 2).count();
    let names: Vec<&str> = list
        .services
        .iter()
        .take(4)
        .map(|s| s.name.as_str())
        .collect();
    format!(
        "{}  ·  {}  ·  {}…",
        f("{0} radio", &[&radio]),
        f("{0} scrambled", &[&scrambled]),
        names.join(", ")
    )
}

impl SettingsView {
    pub(super) fn enter_tkgs(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        self.tkgs_reload(cx);
    }

    pub(super) fn leave_tkgs(&mut self, _: &mut Context<Self>) {
        self.tkgs.notice = None;
    }

    /// Reloads the satellite and its stored lists off the UI thread.
    pub(super) fn tkgs_reload(&mut self, cx: &mut Context<Self>) {
        self.work(
            cx,
            || -> anyhow::Result<(bool, Option<Satellite>, Vec<TkgsStoredList>)> {
                let writer = CatalogWriter::open(None)?;
                let dishes = writer.satellites()?;
                let satellite = tkgs_satellite(&dishes).cloned();
                let stored = satellite
                    .as_ref()
                    .map(|s| writer.tkgs_lists(s.id))
                    .unwrap_or_default();
                Ok((!dishes.is_empty(), satellite, stored))
            },
            |view, read, cx| {
                match read {
                    Ok((any_dish, satellite, stored)) => {
                        if let Some(dish) = &satellite {
                            let lists: Vec<String> = stored
                                .iter()
                                .map(|l| format!("{}:{}:{}", l.position, l.name, l.services))
                                .collect();
                            log::info!(
                                "tkgs page: satellite {}, mode {:?}, on list {}, {} stored [{}]",
                                dish.id,
                                dish.tkgs_mode,
                                dish.selected_tkgs_list,
                                stored.len(),
                                lists.join(" | ")
                            );
                        }
                        view.tkgs.any_dish = any_dish;
                        view.tkgs.satellite = satellite;
                        view.tkgs.stored = stored;
                    }
                    Err(e) => log::warn!("operator's list not read: {e}"),
                }
                view.tkgs.loaded = true;
                cx.notify();
            },
        );
    }

    pub(super) fn render_tkgs(
        &mut self,
        palette: &Palette,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let mut out = widgets::Cards::new(palette);
        if !self.tkgs.loaded {
            return out.finish();
        }
        if !self.tkgs.any_dish {
            out.push(widgets::note(t(NO_SATELLITE_YET), palette).into_any_element());
            return out.finish();
        }
        let Some(satellite) = self.tkgs.satellite.clone() else {
            out.push(
                widgets::note(
                    t("TKGS is broadcast from Türksat at 42.0°E only. Add that satellite on the Satellite page to use it."),
                    palette,
                )
                .into_any_element(),
            );
            return out.finish();
        };
        let stored = self.tkgs.stored.clone();
        out.push(
            widgets::note(
                t("TKGS is the channel list the operator broadcasts: its numbers, its names and its order. It comes off the satellite, not from the internet."),
                palette,
            )
            .into_any_element(),
        );

        if let Some(notice) = self
            .tkgs
            .notice
            .clone()
            .filter(|_| self.tkgs.result.is_none() && self.tkgs.reading.is_none())
        {
            let close = widgets::icon_button(
                "tkgs-notice-close",
                "x",
                t("Close"),
                true,
                palette,
                cx,
                |view, _, cx| {
                    view.tkgs.notice = None;
                    cx.notify();
                },
            );
            out.push(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .child(div().flex_1().min_w_0().child(widgets::info_bar(
                        Severity::Informational,
                        None,
                        notice,
                        palette,
                    )))
                    .child(close)
                    .into_any_element(),
            );
        }

        if let Some(found) = &self.tkgs.result {
            let lists = found.lists.clone();
            out.row(self.tkgs_found_row(&satellite, &stored, palette, cx));
            for list in &lists {
                let count = div()
                    .text_size(px(14.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(list.services.len().to_string());
                out.row(
                    widgets::entry(
                        widgets::label(list.name.clone(), found_detail(list), palette),
                        count,
                        palette,
                    )
                    .into_any_element(),
                );
            }
            return out.finish();
        }

        out.heading(t("In use"));
        let base = satellite.clone();
        out.row(self.dish_choice_row(
            "tkgs-mode".to_owned(),
            t("Use the operator's list"),
            t("Off: the channel list is what a search found. Automatic: it is the operator's, kept as it is sent, and cannot be rearranged. Customisable: the operator's, but yours to change. Automatic lists are checked periodically when the application starts."),
            &["Off", "Automatic", "Customisable"],
            satellite.tkgs_mode as usize,
            palette,
            cx,
            move |view, at, cx| {
                let dish = Satellite { tkgs_mode: TkgsMode::from_i32(at as i32), ..base.clone() };
                view.tkgs.satellite = Some(dish.clone());
                view.save_dish(dish, cx);
            },
        ));
        if satellite.tkgs_mode != TkgsMode::Off {
            if stored.is_empty() {
                out.push(
                    widgets::note(t("No list is stored yet. Until one is read, the channel list is what a search found."), palette)
                        .into_any_element(),
                );
            } else {
                out.row(self.tkgs_list_row(&satellite, &stored, palette, cx));
            }
        }

        out.heading(t("Updates"));
        out.row(self.tkgs_check_row(palette, cx));
        out.heading(t("Reading a new list"));
        out.row(self.tkgs_read_row(&satellite, &stored, palette, cx));
        out.finish()
    }

    fn tkgs_list_row(
        &mut self,
        satellite: &Satellite,
        stored: &[TkgsStoredList],
        palette: &Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let in_use = satellite.selected_tkgs_list;
        let mut picked = self.tkgs.pick.unwrap_or(in_use);
        let at = match stored.iter().position(|list| list.position == picked) {
            Some(at) => at,
            None => {
                picked = stored[0].position;
                0
            }
        };
        let description = if picked == in_use {
            f(
                "{0} channels, and this is the one in use.",
                &[&stored[at].services],
            )
        } else {
            f(
                "{0} channels. Apply to make the channel list this one.",
                &[&stored[at].services],
            )
        };
        let items: Vec<ComboItem> = stored
            .iter()
            .map(|list| ComboItem::new(list.name.clone()))
            .collect();
        let positions: Vec<i32> = stored.iter().map(|list| list.position).collect();
        let combo = widgets::combo(
            self,
            "tkgs-list",
            items,
            Some(at),
            260.,
            true,
            palette,
            cx,
            move |view, chosen, _, cx| {
                // Choosing only selects; nothing is written until Apply.
                if let Some(position) = positions.get(chosen).copied().filter(|p| *p != picked) {
                    view.tkgs.pick = Some(position);
                    cx.notify();
                }
            },
        );
        let (dish_id, list) = (satellite.id, stored[at].clone());
        let apply = widgets::button(
            "tkgs-apply",
            t("Apply"),
            picked != in_use,
            palette,
            cx,
            move |view, _, cx| {
                view.tkgs_apply_list(dish_id, list.clone(), cx);
            },
        );
        widgets::entry(
            widgets::label(t("Which list"), description, palette),
            div()
                .flex()
                .items_center()
                .gap(px(8.))
                .child(combo)
                .child(apply),
            palette,
        )
        .into_any_element()
    }

    /// Makes the chosen list the channel list after a warning: every number and name becomes the operator's.
    fn tkgs_apply_list(&mut self, dish_id: i32, list: TkgsStoredList, cx: &mut Context<Self>) {
        let first = f(
            "The channel list is built again from \u{201c}{0}\u{201d}: {1} channels, in the operator's order, with the operator's numbers and names.",
            &[&list.name, &list.services],
        );
        let content: DialogContent = Rc::new(
            move |_: &mut SettingsView,
                  _: &Palette,
                  _: &mut Window,
                  _: &mut Context<SettingsView>| {
                div()
                .w(px(360.))
                .flex()
                .flex_col()
                .gap(px(10.))
                .text_size(px(14.))
                .child(first.clone())
                .child(t("Any order you arranged by hand goes with it. Favourite marks and categories are kept."))
                .into_any_element()
            },
        );
        let answer = move |view: &mut SettingsView,
                           button: DialogButton,
                           _: &mut Window,
                           cx: &mut Context<SettingsView>| {
            if button != DialogButton::Primary {
                return;
            }
            let list = list.clone();
            let position = list.position;
            view.work(
                cx,
                move || CatalogWriter::open(None)?.set_selected_tkgs_list(dish_id, position),
                move |view, applied, cx| {
                    if let Err(e) = applied {
                        log::warn!("operator's list not applied: {e}");
                        return;
                    }
                    log::info!(
                        "tkgs: \"{}\" ({} channels) is now the channel list",
                        list.name,
                        list.services
                    );
                    view.tkgs.pick = None;
                    view.tkgs.notice = Some(f("The channel list is now {0}.", &[&list.name]));
                    cx.emit(SettingsEvent::Changed("selected_tkgs"));
                    view.tell_host(cx, |app, cx| app.channels_changed(cx));
                    view.tkgs_reload(cx);
                },
            );
        };
        self.open_dialog(
            Dialog {
                title: t("Apply this list").to_owned(),
                body: DialogBody::Custom(content),
                primary: Some(t("Apply").to_owned()),
                secondary: None,
                close: Some(t("Cancel").to_owned()),
                default: DialogButton::Primary,
                primary_enabled: true,
                width: 420.,
                answer: Rc::new(answer),
            },
            cx,
        );
    }

    /// The check's progress or its end, from the window.
    pub(in crate::app) fn tkgs_check_said(&mut self, text: String, cx: &mut Context<Self>) {
        self.tkgs.check_saying = Some(text);
        cx.notify();
    }

    fn tkgs_check_row(&mut self, palette: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let checking = self
            .host
            .upgrade()
            .is_some_and(|host| host.read(cx).tkgs_check_in_progress());
        let enabled = !checking && self.tkgs.reading.is_none();
        let check = widgets::button(
            "tkgs-check",
            if checking {
                t("Checking...")
            } else {
                t("Check")
            },
            enabled,
            palette,
            cx,
            |view, _, cx| {
                let Some(satellite) = view.tkgs.satellite.clone() else { return };
                view.tkgs.check_saying = Some(t("Starting the receiver...").to_owned());
                view.tell_host(cx, move |app, cx| app.check_tkgs_now(satellite, cx));
                cx.notify();
            },
        );
        widgets::entry(
            widgets::label(
                t("Check for TKGS updates"),
                self.tkgs.check_saying.clone().unwrap_or_else(|| {
                    t("Reads the list on air and compares it with the stored one; changes are applied and shown with their list names.")
                        .to_owned()
                }),
                palette,
            ),
            check,
            palette,
        )
        .into_any_element()
    }

    fn tkgs_read_row(
        &mut self,
        satellite: &Satellite,
        stored: &[TkgsStoredList],
        palette: &Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let channels: i32 = stored.iter().map(|list| list.services).sum();
        let description = match &self.tkgs.saying {
            Some(saying) if self.tkgs.reading.is_some() => saying.clone(),
            _ if stored.is_empty() => {
                t("The carriers the operator broadcasts it on are tried in turn. Whatever is playing stops while it is read.").to_owned()
            }
            _ => f(
                "Replaces the {0} lists and {1} channels stored now. Whatever is playing stops while it is read.",
                &[&stored.len(), &channels],
            ),
        };
        let side = match &self.tkgs.reading {
            None => {
                let (dish, lists, channels) = (satellite.clone(), stored.len(), channels);
                widgets::button(
                    "tkgs-read",
                    t("Read"),
                    true,
                    palette,
                    cx,
                    move |view, _, cx| {
                        view.tkgs_confirm_read(dish.clone(), lists, channels, cx);
                    },
                )
            }
            Some(cancel) => {
                let cancel = cancel.clone();
                widgets::button("tkgs-stop", t("Stop"), true, palette, cx, move |_, _, _| {
                    cancel.store(true, Ordering::Relaxed)
                })
            }
        };
        widgets::entry(
            widgets::label(t("Read the list from the carrier"), description, palette),
            side,
            palette,
        )
        .into_any_element()
    }

    fn tkgs_found_row(
        &mut self,
        satellite: &Satellite,
        stored: &[TkgsStoredList],
        palette: &Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(found) = &self.tkgs.result else {
            return div().into_any_element();
        };
        let title = f(
            "{0} lists, {1} channels, {2} categories.",
            &[
                &found.lists.len(),
                &found.services(),
                &found.categories.len(),
            ],
        );
        let from = found
            .read_from
            .map(|c| {
                f(
                    "Read from {0}",
                    &[&format!("{} MHz {}", c.frequency_mhz, c.polarisation)],
                ) + "  ·  "
            })
            .unwrap_or_default();
        let what = if stored.is_empty() {
            t("Nothing is stored yet, so nothing is replaced.").to_owned()
        } else if satellite.tkgs_mode == TkgsMode::Customisable {
            t("Keeping this merges it into your list: the numbers and names you gave, and the channels you took out or added, stay as you left them.").to_owned()
        } else {
            f(
                "Keeping this replaces the {0} lists stored now.",
                &[&stored.len()],
            )
        };
        let buttons = div()
            .flex()
            .gap(px(8.))
            .child(widgets::button(
                "tkgs-keep",
                t("Keep"),
                true,
                palette,
                cx,
                |view, _, cx| view.tkgs_keep(cx),
            ))
            .child(widgets::button(
                "tkgs-discard",
                t("Discard"),
                true,
                palette,
                cx,
                |view, _, cx| {
                    view.tkgs.result = None;
                    view.tkgs.notice = Some(
                        t("The result was thrown away. The stored list is as it was.").to_owned(),
                    );
                    cx.notify();
                },
            ));
        widgets::entry(
            widgets::label(title, from + &what, palette),
            buttons,
            palette,
        )
        .into_any_element()
    }

    /// Explains what will happen: reading takes the receiver, and the result replaces a list.
    fn tkgs_confirm_read(
        &mut self,
        satellite: Satellite,
        lists: usize,
        channels: i32,
        cx: &mut Context<Self>,
    ) {
        let content: DialogContent = Rc::new(
            move |_: &mut SettingsView,
                  _: &Palette,
                  _: &mut Window,
                  _: &mut Context<SettingsView>| {
                div()
                .w(px(340.))
                .flex()
                .flex_col()
                .gap(px(10.))
                .text_size(px(14.))
                .child(t("The operator's list will be read off the satellite. This takes the receiver, so whatever is playing stops until it is done."))
                .when(lists > 0, |s| {
                    s.child(f(
                        "What is read replaces the {0} lists and {1} channels stored now. Nothing is written until you keep it.",
                        &[&lists, &channels],
                    ))
                })
                .into_any_element()
            },
        );
        self.open_dialog(
            Dialog {
                title: t("Read the list from the carrier").to_owned(),
                body: DialogBody::Custom(content),
                primary: Some(t("Read").to_owned()),
                secondary: None,
                close: Some(t("Cancel").to_owned()),
                default: DialogButton::Primary,
                primary_enabled: true,
                width: 400.,
                answer: Rc::new(move |view, button, _, cx| {
                    if button == DialogButton::Primary {
                        view.tkgs_read(satellite.clone(), cx);
                    }
                }),
            },
            cx,
        );
    }

    fn tkgs_read(&mut self, satellite: Satellite, cx: &mut Context<Self>) {
        let asked = satellite.clone();
        self.host_call(
            cx,
            move |app, cx| app.begin_search(&asked, cx),
            move |view, began, cx| match began {
                Err(refusal) => {
                    view.tkgs.notice = Some(refusal);
                    cx.notify();
                }
                Ok(tuner) => view.tkgs_start_reading(tuner, satellite, cx),
            },
        );
    }

    /// The page holds the receiver: carriers are tried off the UI thread, and the receiver returns to the window
    /// afterwards, whether or not the page still exists.
    fn tkgs_start_reading(
        &mut self,
        tuner: Arc<dyn SearchTuner>,
        satellite: Satellite,
        cx: &mut Context<Self>,
    ) {
        let cancel = Arc::new(AtomicBool::new(false));
        self.tkgs.reading = Some(cancel.clone());
        self.tkgs.result = None;
        self.tkgs.notice = None;
        self.tkgs.saying = Some(t("Reading...").to_owned());
        cx.notify();

        let (tell, mut heard) = futures::channel::mpsc::unbounded::<String>();
        let job = tv::blocking(move || {
            let read = CatalogWriter::open(None).map_err(TkgsStop::from).and_then(|store| {
                let carriers = store.tkgs_carriers(satellite.id);
                tkgs_update::run(tuner.as_ref(), &satellite, &carriers, |say| drop(tell.unbounded_send(say)), &cancel)
            });
            tuner.release();
            read
        });
        cx.spawn(async move |this, cx| {
            while let Some(say) = heard.next().await {
                let shown = this.update(cx, |view, cx| {
                    if view.tkgs.reading.is_some() {
                        view.tkgs.saying = Some(say);
                        cx.notify();
                    }
                });
                if shown.is_err() {
                    break;
                }
            }
        })
        .detach();
        let host = self.host.clone();
        cx.spawn(async move |this, cx| {
            let ended = job.await;
            let _ = host.update(cx, |app, cx| app.end_search(cx));
            let _ = this.update(cx, |view, cx| view.tkgs_read_over(ended, cx));
        })
        .detach();
    }

    fn tkgs_read_over(
        &mut self,
        ended: Option<Result<TkgsOutcome, TkgsStop>>,
        cx: &mut Context<Self>,
    ) {
        self.tkgs.reading = None;
        self.tkgs.saying = None;
        match ended {
            Some(Ok(outcome)) if outcome.lists.is_empty() => {
                self.tkgs.notice =
                    Some(t("No list was found on any of the carriers. The dish has to be on the operator's satellite.").to_owned());
            }
            Some(Ok(outcome)) => {
                log::info!(
                    "tkgs: {} lists from {} sections wait to be kept",
                    outcome.lists.len(),
                    outcome.sections
                );
                self.tkgs.result = Some(outcome);
            }
            Some(Err(TkgsStop::Cancelled)) => {
                log::info!("tkgs: stopped");
                self.tkgs.notice =
                    Some(t("The reading was stopped. The stored list is as it was.").to_owned());
            }
            Some(Err(TkgsStop::Failed(e))) => {
                log::warn!("tkgs failed: {e:#}");
                self.tkgs.notice = Some(t("The list could not be read.").to_owned());
            }
            None => {
                log::warn!("tkgs failed: the reading did not finish");
                self.tkgs.notice = Some(t("The list could not be read.").to_owned());
            }
        }
        cx.notify();
        self.tkgs_reload(cx);
    }

    /// Keeps what was read; restarts the automatic read timer, and a list read while the operator list was off
    /// turns it on.
    fn tkgs_keep(&mut self, cx: &mut Context<Self>) {
        let (Some(found), Some(satellite)) = (self.tkgs.result.take(), self.tkgs.satellite.clone())
        else {
            return;
        };
        cx.notify();
        self.work(
            cx,
            move || -> anyhow::Result<TkgsUpdateReport> {
                let mut writer = CatalogWriter::open(None)?;
                let report = writer.save_tkgs(
                    satellite.id,
                    &found.lists,
                    &found.categories,
                    found.scrambled_marked,
                )?;
                let now = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map_or(0, |d| d.as_secs());
                writer.set_int("tkgs_last_read", now as i32)?;
                log::info!(
                    "tkgs kept: {} lists, {} services, {} categories, {} scrambled",
                    report.lists,
                    report.services,
                    report.categories,
                    report.scrambled_marked
                );
                if satellite.tkgs_mode == TkgsMode::Off {
                    writer.save_satellite(&Satellite {
                        tkgs_mode: TkgsMode::Automatic,
                        ..satellite
                    })?;
                    log::info!("tkgs: the operator's list was switched on with the first one read");
                }
                Ok(report)
            },
            |view, kept, cx| {
                match kept {
                    Ok(report) => {
                        view.tkgs.notice = Some(f(
                            "{0} lists, {1} channels, {2} categories.",
                            &[&report.lists, &report.services, &report.categories],
                        ));
                        cx.emit(SettingsEvent::Changed("tkgs"));
                        view.tell_host(cx, |app, cx| app.channels_changed(cx));
                    }
                    Err(e) => log::warn!("operator's list not kept: {e:#}"),
                }
                view.tkgs_reload(cx);
            },
        );
    }
}

#[cfg(test)]
mod tests {
    use alptra_engine::catalog::TkgsServiceRow;

    use super::*;

    fn dish(id: i32, tenths: i32, mode: TkgsMode) -> Satellite {
        Satellite {
            id,
            name: String::new(),
            orbital_tenths: tenths,
            diseqc_port: 0,
            lnb_low_mhz: 9750,
            lnb_high_mhz: 10600,
            lnb_switch_mhz: 11700,
            diseqc_uncommitted: 0,
            tone_burst: 0,
            diseqc_repeat: 0,
            tone_mode: 0,
            lnb_power: 1,
            tkgs_mode: mode,
            selected_tkgs_list: 0,
        }
    }

    #[test]
    fn the_list_belongs_to_turksat_first() {
        let dishes = [
            dish(1, 192, TkgsMode::Automatic),
            dish(2, 420, TkgsMode::Off),
        ];
        assert_eq!(tkgs_satellite(&dishes).map(|d| d.id), Some(2));
        assert_eq!(tkgs_satellite(&dishes[..1]).map(|d| d.id), Some(1));
        assert!(tkgs_satellite(&[dish(3, 130, TkgsMode::Off)]).is_none());
    }

    #[test]
    fn found_lists_say_what_they_hold() {
        let _turn = crate::i18n::TURN.lock().unwrap_or_else(|e| e.into_inner());
        crate::i18n::set_language(crate::i18n::ENGLISH);
        let service = |name: &str, service_type: u8, scrambled: bool| TkgsServiceRow {
            service_id: 1,
            lcn: 1,
            video_pid: 0,
            audio_pid: 0,
            frequency_mhz: 0,
            symbol_rate_ksps: 0,
            polarisation: 'V',
            service_type,
            category: 0,
            scrambled,
            name: name.into(),
        };
        let list = TkgsListRow {
            list_id: 1,
            name: "L".into(),
            services: vec![
                service("A", 1, true),
                service("B", 2, false),
                service("C", 1, false),
            ],
        };
        assert_eq!(found_detail(&list), "1 radio  ·  1 scrambled  ·  A, B, C…");
    }
}
