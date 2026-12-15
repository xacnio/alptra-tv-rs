//! The channels step: read the operator's list from the satellite, or scan the satellite's carriers.
//! Nothing is written until the result is kept.

use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use alptra_engine::catalog::models::{Satellite, TkgsMode};
use alptra_engine::catalog::satellites;
use alptra_engine::catalog::scan_merge::{ScanChannelRow, ScanMergeReport, ShownListReport};
use alptra_engine::catalog::tkgs_store::TkgsUpdateReport;
use alptra_engine::catalog::writer::CatalogWriter;
use futures::StreamExt;
use gpui::{div, prelude::*, px, AnyElement, Context, Div};

use super::super::ui::{self, icon};
use super::super::{glass, tv};
use super::logic::{self, CarrierRow, SearchOutcome, Stage, TkgsOutcome};
use super::widgets::{self, act, button, card, info_bar, Kind, Severity};
use super::work::{self, Ended, TkgsEnded};
use super::{page, AlptraApp, Method};
use crate::i18n::{f, t};
use crate::theme::Palette;

const NO_SATELLITE_YET: &str = "No satellite has been added yet. Add one on the Satellite page.";

fn dish_name(dish: &Satellite) -> String {
    format!("{}  {}", satellites::format_position(dish.orbital_tenths), dish.name)
}

impl AlptraApp {
    /// Loads the stored operator lists and the searched satellite's carriers for the step.
    pub(super) fn read_channel_step(&mut self, cx: &mut Context<Self>) {
        let Some(setup) = self.setup.as_mut() else { return };
        let turksat = logic::turksat(&setup.dishes).map(|d| d.id);
        if turksat.is_none() {
            setup.method = Some(Method::Manual);
        }
        let searched = setup
            .search
            .satellite
            .filter(|id| setup.dishes.iter().any(|d| d.id == *id))
            .or_else(|| setup.dishes.first().map(|d| d.id));
        setup.search.satellite = searched;
        tv::work(
            cx,
            move || -> anyhow::Result<_> {
                let writer = CatalogWriter::open(None)?;
                let stored = turksat.map(|id| writer.tkgs_lists(id)).unwrap_or_default();
                let carriers = match searched {
                    Some(id) => writer.transponders(id)?,
                    None => Vec::new(),
                };
                Ok((stored, carriers))
            },
            |app, read, cx| {
                let Some(setup) = app.setup.as_mut() else { return };
                match read {
                    Ok((stored, carriers)) => {
                        setup.tkgs.stored = stored;
                        setup.search.carriers = carriers;
                    }
                    Err(e) => log::warn!("setup: the channel step could not be read: {e:#}"),
                }
                cx.notify();
            },
        );
    }

    pub(super) fn channels_page(&mut self, palette: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let Some(setup) = self.setup.as_ref() else { return div().into_any_element() };
        let tkgs = logic::turksat(&setup.dishes).is_some();
        let method = if tkgs { setup.method } else { Some(Method::Manual) };
        let locked = setup.channel_work_pending();
        let mut body = div().flex().flex_col().gap(px(12.));
        if tkgs {
            let methods = [
                (
                    Method::Tkgs,
                    "list-ordered",
                    "The operator's list (TKGS)",
                    "TKGS is the channel list the operator broadcasts: its numbers, its names and its order. It comes off the satellite, not from the internet.",
                ),
                (Method::Manual, "search", "Manual search", "A search goes through the satellite's carriers and keeps the channels it finds."),
            ];
            body = body.child(div().flex().gap(px(14.)).children(methods.into_iter().enumerate().map(
                |(i, (m, glyph, title, text))| {
                    widgets::choice_card(
                        ("setup-method", i),
                        glyph,
                        22.,
                        t(title),
                        t(text),
                        method == Some(m),
                        !locked,
                        palette,
                        cx,
                        act(move |app, cx| app.choose_method(m, cx)),
                    )
                },
            )));
        }
        body = match method {
            Some(Method::Manual) => body.child(self.search_group(palette, cx)),
            Some(Method::Tkgs) => body.child(self.tkgs_group(palette, cx)),
            None => body.child(widgets::note(t("Choose TKGS or manual search to continue."), palette)),
        };
        page(
            "list",
            "Channels",
            if tkgs {
                "Türksat broadcasts its own channel list, numbered and in order: reading it is the quickest way. A search finds what the carriers send instead."
            } else {
                "A search goes through the satellite's carriers and keeps the channels it finds."
            },
            body.into_any_element(),
            palette,
        )
    }

    /// Sets the method; the operator's list is turned off for a scan and on for reading it.
    fn choose_method(&mut self, method: Method, cx: &mut Context<Self>) {
        let Some(setup) = self.setup.as_mut() else { return };
        if setup.channel_work_pending() {
            return;
        }
        if setup.method != Some(method) {
            setup.completed = false;
        }
        setup.method = Some(method);
        cx.notify();
        let Some(turksat) = logic::turksat(&setup.dishes).cloned() else { return };
        let wanted = match method {
            Method::Manual => TkgsMode::Off,
            Method::Tkgs if turksat.tkgs_mode == TkgsMode::Off => TkgsMode::Automatic,
            Method::Tkgs => turksat.tkgs_mode,
        };
        if wanted == turksat.tkgs_mode {
            return;
        }
        let changed = Satellite { tkgs_mode: wanted, ..turksat };
        tv::work(
            cx,
            move || CatalogWriter::open(None).and_then(|w| w.save_satellite(&changed)),
            move |app, saved, cx| match saved {
                Ok(()) => {
                    log::info!("setup: channel method {method:?}, TKGS mode {wanted:?}");
                    app.read_dishes(cx);
                    app.reload_lists(None, cx);
                }
                Err(e) => log::warn!("setup: channel method not saved: {e:#}"),
            },
        );
    }

    fn complete_method(&mut self, method: Method) {
        if let Some(setup) = self.setup.as_mut().filter(|s| s.method == Some(method)) {
            setup.completed = true;
            log::info!("setup: channel method {method:?} completed and kept");
        }
    }

    // --- operator's list ---

    fn tkgs_group(&mut self, palette: &Palette, cx: &mut Context<Self>) -> Div {
        let Some(setup) = self.setup.as_ref() else { return div() };
        let mut group = div().flex().flex_col().gap(px(6.)).child(widgets::note(
            t("TKGS is the channel list the operator broadcasts: its numbers, its names and its order. It comes off the satellite, not from the internet."),
            palette,
        ));
        let Some(satellite) = logic::turksat(&setup.dishes).cloned() else {
            return group.child(widgets::note(
                t("TKGS is broadcast from Türksat at 42.0°E only. Add that satellite on the Satellite page to use it."),
                palette,
            ));
        };
        let stored = &setup.tkgs.stored;
        let (lists, channels) = (stored.len(), stored.iter().map(|l| l.services).sum::<i32>());
        let reading = setup.tkgs.reading.is_some();

        if let Some(found) = setup.tkgs.result.clone() {
            return group.child(self.found_row(&satellite, &found, lists, palette, cx)).children(
                found.lists.iter().map(|list| {
                    let scrambled = list.services.iter().filter(|s| s.scrambled).count();
                    let radio = list.services.iter().filter(|s| s.service_type == 2).count();
                    let names: Vec<&str> = list.services.iter().take(4).map(|s| s.name.as_str()).collect();
                    let detail = format!(
                        "{}  ·  {}  ·  {}…",
                        f("{0} radio", &[&radio]),
                        f("{0} scrambled", &[&scrambled]),
                        names.join(", ")
                    );
                    let label = div().flex().flex_col().gap(px(2.)).child(list.name.clone()).child(widgets::small(detail, palette));
                    card(label, Some(ui::big_number(list.services.len().to_string(), 22., palette).into_any_element()), palette)
                }),
            );
        }

        if let Some(saying) = setup.tkgs.saying.clone().filter(|_| !reading) {
            group = group.child(info_bar(saying, Severity::Info, palette));
        }
        let text = match setup.tkgs.saying.clone().filter(|_| reading) {
            Some(saying) => saying,
            None if lists == 0 => t("The carriers the operator broadcasts it on are tried in turn. Whatever is playing stops while it is read.").into(),
            None => f(
                "Replaces the {0} lists and {1} channels stored now. Whatever is playing stops while it is read.",
                &[&lists, &channels],
            ),
        };
        let label = div().flex().flex_col().gap(px(2.)).child(t("Read the list from the carrier")).child(widgets::small(text, palette));
        let side = if reading {
            button("setup-tkgs-stop", t("Stop"), Kind::Plain, true, palette, cx, act(|app, _| {
                if let Some(stop) = app.setup.as_ref().and_then(|s| s.tkgs.reading.clone()) {
                    stop.store(true, Ordering::Relaxed);
                }
            }))
        } else {
            button("setup-tkgs-read", t("Read"), Kind::Plain, true, palette, cx, act(|app, cx| {
                if let Some(s) = app.setup.as_mut() {
                    s.tkgs.confirming = true;
                    s.tkgs.saying = None;
                    cx.notify();
                }
            }))
        };
        group = group.child(card(label, Some(side.into_any_element()), palette));
        if setup.tkgs.confirming && !reading {
            group = group.child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(10.))
                    .p(px(18.))
                    .rounded(px(ui::RADIUS_CARD))
                    .border_1()
                    .border_color(glass::lit_edge(palette))
                    .bg(glass::lit(palette))
                    .child(widgets::strong(t("Read the list from the carrier")))
                    .child(div().text_size(px(13.)).line_height(px(20.)).child(t(
                        "The operator's list will be read off the satellite. This takes the receiver, so whatever is playing stops until it is done.",
                    )))
                    .when(lists > 0, |s| {
                        s.child(div().text_size(px(13.)).line_height(px(20.)).child(f(
                            "What is read replaces the {0} lists and {1} channels stored now. Nothing is written until you keep it.",
                            &[&lists, &channels],
                        )))
                    })
                    .child(
                        div()
                            .flex()
                            .gap(px(8.))
                            .child(button("setup-tkgs-go", t("Read"), Kind::Accent, true, palette, cx, act(move |app, cx| {
                                app.read_tkgs(satellite.clone(), cx)
                            })))
                            .child(button("setup-tkgs-cancel", t("Cancel"), Kind::Plain, true, palette, cx, act(|app, cx| {
                                if let Some(s) = app.setup.as_mut() {
                                    s.tkgs.confirming = false;
                                    cx.notify();
                                }
                            }))),
                    ),
            );
        }
        group
    }

    fn found_row(&mut self, satellite: &Satellite, found: &TkgsOutcome, stored: usize, palette: &Palette, cx: &mut Context<Self>) -> Div {
        let from = found
            .read_from
            .map(|c| f("Read from {0}", &[&format!("{} MHz {}", c.frequency_mhz, c.polarisation)]) + "  ·  ")
            .unwrap_or_default();
        let what = if stored == 0 {
            t("Nothing is stored yet, so nothing is replaced.").to_owned()
        } else if satellite.tkgs_mode == TkgsMode::Customisable {
            t("Keeping this merges it into your list: the numbers and names you gave, and the channels you took out or added, stay as you left them.").to_owned()
        } else {
            f("Keeping this replaces the {0} lists stored now.", &[&stored])
        };
        let label = div()
            .flex()
            .flex_col()
            .gap(px(2.))
            .child(f("{0} lists, {1} channels, {2} categories.", &[&found.lists.len(), &found.services(), &found.categories.len()]))
            .child(widgets::small(from + &what, palette));
        let kept = satellite.clone();
        let buttons = div()
            .flex()
            .gap(px(8.))
            .child(button("setup-tkgs-keep", t("Keep"), Kind::Accent, true, palette, cx, act(move |app, cx| {
                app.keep_tkgs(kept.clone(), cx)
            })))
            .child(button("setup-tkgs-discard", t("Discard"), Kind::Plain, true, palette, cx, act(|app, cx| {
                if let Some(s) = app.setup.as_mut() {
                    s.tkgs.result = None;
                    s.tkgs.saying = Some(t("The result was thrown away. The stored list is as it was.").into());
                    cx.notify();
                }
            })));
        card(label, Some(buttons.into_any_element()), palette)
    }

    fn read_tkgs(&mut self, satellite: Satellite, cx: &mut Context<Self>) {
        if self.setup.as_ref().is_none_or(|s| s.tkgs.reading.is_some()) {
            return;
        }
        let tuner = self.begin_search(&satellite, cx);
        let Some(setup) = self.setup.as_mut() else { return };
        setup.tkgs.confirming = false;
        let tuner = match tuner {
            Ok(tuner) => tuner,
            Err(refusal) => {
                setup.tkgs.saying = Some(refusal);
                cx.notify();
                return;
            }
        };
        let stop = Arc::new(AtomicBool::new(false));
        setup.tkgs.reading = Some(stop.clone());
        setup.tkgs.result = None;
        if setup.method == Some(Method::Tkgs) {
            setup.completed = false;
        }
        setup.tkgs.saying = Some(t("Reading...").into());
        cx.notify();

        let (say, mut said) = futures::channel::mpsc::unbounded::<String>();
        cx.spawn(async move |this, cx| {
            while let Some(text) = said.next().await {
                let alive = this.update(cx, |app, cx| {
                    if let Some(s) = app.setup.as_mut() {
                        s.tkgs.saying = Some(text);
                        cx.notify();
                    }
                });
                if alive.is_err() {
                    return;
                }
            }
        })
        .detach();
        let id = satellite.id;
        tv::work(
            cx,
            move || -> anyhow::Result<TkgsEnded> {
                let ended = CatalogWriter::open(None)
                    .map(|store| work::read_tkgs(tuner.clone(), satellite, store.tkgs_carriers(id), stop, say));
                tuner.release();
                ended
            },
            |app, ended, cx| {
                if let Some(s) = app.setup.as_mut() {
                    s.tkgs.reading = None;
                    match ended {
                        Ok(TkgsEnded::Found(found)) => {
                            log::info!("tkgs: {} sections read", found.sections);
                            s.tkgs.result = Some(found);
                            s.tkgs.saying = None;
                        }
                        Ok(TkgsEnded::Nothing) => {
                            s.tkgs.saying = Some(
                                t("No list was found on any of the carriers. The dish has to be on the operator's satellite.").into(),
                            );
                        }
                        Ok(TkgsEnded::Stopped) => {
                            log::info!("tkgs: stopped");
                            s.tkgs.saying = Some(t("The reading was stopped. The stored list is as it was.").into());
                        }
                        Err(e) => {
                            log::warn!("tkgs failed: {e:#}");
                            s.tkgs.saying = Some(t("The list could not be read.").into());
                        }
                    }
                }
                app.end_search(cx);
                cx.notify();
            },
        );
    }

    fn keep_tkgs(&mut self, satellite: Satellite, cx: &mut Context<Self>) {
        let Some(found) = self.setup.as_mut().and_then(|s| s.tkgs.result.take()) else { return };
        tv::work(
            cx,
            move || -> anyhow::Result<TkgsUpdateReport> {
                let mut writer = CatalogWriter::open(None)?;
                let report = writer.save_tkgs(satellite.id, &found.lists, &found.categories, found.scrambled_marked)?;
                // A manual read counts as fresh as a scheduled one.
                let now = chrono::Utc::now().timestamp() as i32;
                writer.set_int("tkgs_last_read", now)?;
                // A list read but never enabled would look like nothing happened.
                if satellite.tkgs_mode == TkgsMode::Off {
                    writer.save_satellite(&Satellite { tkgs_mode: TkgsMode::Automatic, ..satellite })?;
                    log::info!("tkgs: the operator's list was switched on with the first one read");
                }
                Ok(report)
            },
            |app, kept, cx| {
                match kept {
                    Ok(report) => {
                        log::info!(
                            "tkgs kept: {} lists, {} services, {} categories, {} scrambled",
                            report.lists,
                            report.services,
                            report.categories,
                            report.scrambled_marked
                        );
                        if let Some(s) = app.setup.as_mut() {
                            s.tkgs.saying = Some(f(
                                "{0} lists, {1} channels, {2} categories.",
                                &[&report.lists, &report.services, &report.categories],
                            ));
                        }
                        app.complete_method(Method::Tkgs);
                        app.read_dishes(cx);
                        app.reload_lists(None, cx);
                    }
                    Err(e) => {
                        log::warn!("tkgs not kept: {e:#}");
                        if let Some(s) = app.setup.as_mut() {
                            s.tkgs.saying = Some(t("The list could not be read.").into());
                        }
                    }
                }
                cx.notify();
            },
        );
    }

    // --- scan ---

    fn search_group(&mut self, palette: &Palette, cx: &mut Context<Self>) -> Div {
        let Some(setup) = self.setup.as_ref() else { return div() };
        let search = &setup.search;
        let Some(satellite) = setup.dishes.iter().find(|d| Some(d.id) == search.satellite).cloned() else {
            return div().child(widgets::note(t(NO_SATELLITE_YET), palette));
        };
        let idle = search.running.is_none() && search.outcome.is_none();
        let mut group = div().flex().flex_col().gap(px(6.));
        if setup.dishes.len() > 1 && idle {
            let chips = setup.dishes.iter().enumerate().map(|(i, dish)| {
                let id = dish.id;
                ui::filter_chip(("setup-search-dish", i), dish_name(dish), id == satellite.id, palette).h(px(30.)).on_click(
                    cx.listener(move |app, _, _, cx| {
                        if let Some(s) = app.setup.as_mut() {
                            s.search.satellite = Some(id);
                        }
                        app.read_channel_step(cx);
                    }),
                )
            });
            group = group
                .child(widgets::small(
                    t("The satellite searched. What it finds joins the channel list beside the other satellites' channels."),
                    palette,
                ))
                .child(div().flex().flex_wrap().gap(px(8.)).children(chips));
        }
        group = group.child(widgets::note(
            f("Searching {0}.", &[&dish_name(&satellite)])
                + " "
                + t("Nothing is written until you choose to keep the result, so a search that finds less than the list already has cannot replace it by accident."),
            palette,
        ));
        if let Some(notice) = search.notice.clone() {
            group = group.child(info_bar(notice, Severity::Info, palette));
        }
        if idle {
            return group.child(self.search_choice(&satellite, palette, cx));
        }
        let Some(outcome) = search.outcome.as_ref().and_then(|o| o.lock().ok().map(|o| o.clone())) else { return group };
        let (running, paused) = (search.running.is_some(), search.paused);
        let free_only = search.free_only;
        group = group.child(self.search_state(&outcome, running, paused, palette, cx));
        group = group.child(widgets::heading(t("Carriers"), palette)).child(
            widgets::panel(palette)
                .p(px(4.))
                .flex()
                .flex_col()
                .gap(px(2.))
                .children(outcome.rows.iter().map(|row| carrier_row(row, !running, free_only, palette))),
        );
        if !running {
            group = group.child(self.keep_row(satellite, palette, cx));
        }
        group
    }

    fn search_choice(&mut self, satellite: &Satellite, palette: &Palette, cx: &mut Context<Self>) -> Div {
        let Some(setup) = self.setup.as_ref() else { return div() };
        let search = &setup.search;
        let carriers = search.carriers.len();
        let what = if carriers == 0 {
            t("The database has no carrier for this satellite. Search one transponder typed in, or search blind.").to_owned()
        } else {
            f("{0} carriers on this satellite, searched one after another.", &[&carriers])
        };
        let start_label = div()
            .flex()
            .flex_col()
            .gap(px(2.))
            .child(t("Start the search"))
            .child(widgets::small(logic::estimate(carriers, search.network), palette));
        let id = satellite.id;
        let start = button("setup-search-start", t("Start"), Kind::Accent, carriers > 0, palette, cx, act(move |app, cx| {
            app.start_search(id, cx)
        }));
        div()
            .flex()
            .flex_col()
            .gap(px(6.))
            .child(widgets::heading(t("What to search"), palette))
            .child(widgets::small(what, palette))
            .child(widgets::heading(t("Options"), palette))
            .child(widgets::toggle_row(
                "setup-network",
                t("Network search"),
                t("Reads the network information table off the first carrier found and searches every transponder it names, including ones the database does not have yet. The first read takes about twelve seconds longer, and every additional transponder takes its own scan time. Off, only what is chosen above is searched."),
                search.network,
                palette,
                cx,
                act(|app, cx| {
                    if let Some(s) = app.setup.as_mut() {
                        s.search.network = !s.search.network;
                        cx.notify();
                    }
                }),
            ))
            .child(widgets::toggle_row(
                "setup-free-only",
                t("Free channels only"),
                t("Scrambled channels are left out of the result."),
                search.free_only,
                palette,
                cx,
                act(|app, cx| {
                    if let Some(s) = app.setup.as_mut() {
                        s.search.free_only = !s.search.free_only;
                        cx.notify();
                    }
                }),
            ))
            .child(div().mt(px(8.)).child(card(start_label, Some(start.into_any_element()), palette)))
    }

    fn search_state(&mut self, outcome: &SearchOutcome, running: bool, paused: bool, palette: &Palette, cx: &mut Context<Self>) -> Div {
        let (done, total) = (outcome.finished(), outcome.rows.len());
        let share = if total == 0 { 0. } else { done as f32 / total as f32 };
        let counters = div()
            .flex()
            .flex_wrap()
            .gap(px(10.))
            .child(widgets::stat(outcome.total().to_string(), t("Channels"), palette))
            .child(widgets::stat(outcome.television().to_string(), t("Television"), palette))
            .child(widgets::stat(outcome.radios().to_string(), t("Radio"), palette));
        let (title, colour) = if running {
            (f("Searching, {0} of {1}", &[&done, &total]), palette.focus)
        } else {
            (f("{0} channels found", &[&outcome.total()]), ui::success(palette))
        };
        let mut detail = String::new();
        if !running {
            detail = f("{0} television, {1} radio", &[&outcome.television(), &outcome.radios()]);
        }
        if outcome.added_carriers > 0 {
            detail += &format!("  ·  {}", f("{0} new carriers from the network", &[&outcome.added_carriers]));
        }
        if !outcome.network_name.is_empty() {
            detail += &format!("  ·  {}", outcome.network_name);
        }
        let side = if running {
            div().child(widgets::button_with("setup-search-pause", t("Pause"), Kind::Plain, Some("pause"), true, palette, cx, act(|app, _| {
                if let Some(stop) = app.setup.as_ref().and_then(|s| s.search.running.clone()) {
                    stop.store(true, Ordering::Relaxed);
                }
            })))
        } else {
            div()
                .flex()
                .gap(px(8.))
                .when(paused, |s| {
                    s.child(widgets::button_with("setup-search-resume", t("Resume search"), Kind::Accent, Some("play"), true, palette, cx, act(|app, cx| {
                        app.resume_search(cx)
                    })))
                })
                .child(widgets::button_with("setup-search-again", t("Search again"), Kind::Plain, Some("refresh"), true, palette, cx, act(|app, cx| {
                    app.reset_search(None, cx)
                })))
        };
        let finished = !running && done >= total;
        let ring = div()
            .relative()
            .size(px(RING))
            .flex_none()
            .flex()
            .items_center()
            .justify_center()
            .child(
                div()
                    .absolute()
                    .inset(px(RING * 0.18))
                    .rounded_full()
                    .when(running, |s| s.shadow(glass::glow(palette.accent.opacity(0.3), 22.))),
            )
            .child(div().absolute().inset_0().child(ui::signal_ring(Some(share), RING, 6., palette.sky, palette.track_strong)))
            .child(if finished {
                icon("check", 30.).text_color(palette.sky).into_any_element()
            } else {
                ui::tabular(div())
                    .text_size(px(22.))
                    .font_weight(gpui::FontWeight::EXTRA_BOLD)
                    .text_color(palette.text)
                    .child(format!("{}%", (share * 100.).round() as u32))
                    .into_any_element()
            });
        widgets::panel(palette)
            .mt(px(6.))
            .p(px(20.))
            .when(running, |s| s.border_color(glass::lit_edge(palette)))
            .flex()
            .flex_col()
            .gap(px(18.))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(20.))
                    .child(ring)
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap(px(4.))
                            .child(
                                ui::tabular(div())
                                    .text_size(px(18.))
                                    .font_weight(gpui::FontWeight::BOLD)
                                    .text_color(if running { palette.text } else { colour })
                                    .child(title),
                            )
                            .when(!detail.is_empty(), |s| s.child(widgets::small(detail, palette))),
                    )
                    .child(side),
            )
            .child(counters)
    }

    fn keep_row(&mut self, satellite: Satellite, palette: &Palette, cx: &mut Context<Self>) -> Div {
        let label = div()
            .flex()
            .flex_col()
            .gap(px(2.))
            .child(widgets::strong(t("Keep this result")).text_color(palette.focus))
            .child(widgets::small(
                t("Channels already in the list keep their place, their favourite mark and the categories they are filed under. A channel a carrier no longer has is removed."),
                palette,
            ));
        let buttons = div()
            .flex()
            .gap(px(8.))
            .child(button("setup-search-keep", t("Keep"), Kind::Accent, true, palette, cx, act(move |app, cx| {
                app.keep_search(satellite.clone(), cx)
            })))
            .child(button("setup-search-discard", t("Discard"), Kind::Plain, true, palette, cx, act(|app, cx| {
                app.reset_search(Some(t("The result was thrown away. The channel list is as it was.").into()), cx)
            })));
        div().mt(px(12.)).child(card(label, Some(buttons.into_any_element()), palette).bg(glass::lit(palette)).border_color(glass::lit_edge(palette)))
    }

    fn start_search(&mut self, satellite_id: i32, cx: &mut Context<Self>) {
        let Some(setup) = self.setup.as_mut() else { return };
        log::info!("search: asked for over {} carriers on satellite {satellite_id}", setup.search.carriers.len());
        setup.search.outcome = Some(Arc::new(Mutex::new(SearchOutcome::new(setup.search.carriers.clone()))));
        setup.search.follow_network = setup.search.network;
        setup.search.has_result = false;
        setup.search.paused = false;
        self.resume_search(cx);
    }

    /// Runs the scan, a new one or a paused one from where it stopped.
    fn resume_search(&mut self, cx: &mut Context<Self>) {
        let Some(setup) = self.setup.as_ref() else { return };
        if setup.search.running.is_some() {
            return;
        }
        let Some(outcome) = setup.search.outcome.clone() else { return };
        let Some(satellite) = setup.dishes.iter().find(|d| Some(d.id) == setup.search.satellite).cloned() else { return };
        let follow = setup.search.follow_network;
        let tuner = self.begin_search(&satellite, cx);
        let Some(setup) = self.setup.as_mut() else { return };
        let tuner = match tuner {
            Ok(tuner) => tuner,
            Err(refusal) => {
                log::info!("search: the receiver was refused: {refusal}");
                setup.search.notice = Some(refusal);
                if !setup.search.paused {
                    setup.search.outcome = None;
                }
                cx.notify();
                return;
            }
        };
        let stop = Arc::new(AtomicBool::new(false));
        setup.search.running = Some(stop.clone());
        setup.search.has_result = false;
        setup.search.paused = false;
        setup.search.notice = None;
        setup.completed = setup.completed && setup.method != Some(Method::Manual);
        cx.notify();

        let (changed, mut changes) = futures::channel::mpsc::unbounded::<()>();
        cx.spawn(async move |this, cx| {
            while changes.next().await.is_some() {
                if this.update(cx, |_, cx| cx.notify()).is_err() {
                    return;
                }
            }
        })
        .detach();
        tv::work(
            cx,
            move || {
                let ended = work::search(tuner.clone(), satellite, follow, outcome, stop, changed);
                tuner.release();
                ended
            },
            |app, ended, cx| {
                if let Some(s) = app.setup.as_mut() {
                    s.search.running = None;
                    s.search.has_result = true;
                    match ended {
                        Ended::Finished => s.search.paused = false,
                        Ended::Stopped => {
                            log::info!("search: paused");
                            s.search.paused = true;
                            s.search.notice = Some(
                                t("The search was paused. What it found so far can be kept now, or the search can continue.").into(),
                            );
                        }
                    }
                }
                app.end_search(cx);
                cx.notify();
            },
        );
    }

    fn reset_search(&mut self, notice: Option<String>, cx: &mut Context<Self>) {
        let Some(setup) = self.setup.as_mut() else { return };
        if let Some(stop) = setup.search.running.take() {
            stop.store(true, Ordering::Relaxed);
        }
        setup.search.outcome = None;
        setup.search.has_result = false;
        setup.search.paused = false;
        setup.search.notice = notice;
        cx.notify();
    }

    /// Writes what the scan kept: new carriers first, then the channels, then the shown list.
    fn keep_search(&mut self, satellite: Satellite, cx: &mut Context<Self>) {
        let Some(setup) = self.setup.as_ref() else { return };
        let Some(outcome) = setup.search.outcome.as_ref().and_then(|o| o.lock().ok().map(|o| o.clone())) else { return };
        let free_only = setup.search.free_only;
        tv::work(
            cx,
            move || -> anyhow::Result<(ScanMergeReport, ShownListReport)> {
                let mut writer = CatalogWriter::open(None)?;
                let (mut channels, mut scanned, mut entries) = (Vec::new(), Vec::new(), Vec::new());
                for row in outcome.rows.iter().filter(|r| r.stage == Stage::Done) {
                    let chosen: Vec<&ScanChannelRow> = row.channels.iter().filter(|c| logic::offered(c, free_only)).collect();
                    let mut position = row.carrier.position;
                    if position < 0 {
                        // An unknown carrier is only stored if a channel on it is kept.
                        if chosen.is_empty() {
                            continue;
                        }
                        let c = &row.carrier;
                        let written = writer.add_transponder(satellite.id, c.frequency_mhz, c.symbol_rate_ksps, c.polarisation)?;
                        position = written.position;
                        log::info!(
                            "search: carrier added at row {position}: {} MHz {} {} ksps",
                            written.frequency_mhz,
                            written.polarisation,
                            written.symbol_rate_ksps
                        );
                    }
                    scanned.push(position);
                    for channel in chosen {
                        channels.push(ScanChannelRow { transponder_position: position, ..channel.clone() });
                        entries.push(logic::shown_entry(row, channel));
                    }
                }
                // Everything the scan saw, besides what is kept: unchecked means "do not write", never "delete".
                let seen: Vec<u16> = outcome.rows.iter().flat_map(|r| &r.channels).map(|c| c.service_id).collect();
                let report = writer.merge_scan(satellite.id, &scanned, &channels, &seen)?;
                let shown = writer.apply_to_shown_list(satellite.id, &entries, &HashSet::new())?;
                Ok((report, shown))
            },
            |app, kept, cx| {
                let (report, shown) = match kept {
                    Ok(kept) => kept,
                    Err(e) => {
                        log::warn!("search not kept: {e:#}");
                        if let Some(s) = app.setup.as_mut() {
                            s.search.notice = Some(t("The search could not be finished.").into());
                        }
                        cx.notify();
                        return;
                    }
                };
                log::info!(
                    "search kept: pool {} added, {} refreshed, {} removed; list {}{}: {} appended, {} added again, {} already there",
                    report.added,
                    report.updated,
                    report.removed,
                    if shown.operator_list { "operator's" } else { "scanned" },
                    if shown.locked { " (automatic, left alone)" } else { "" },
                    shown.appended,
                    shown.readded,
                    shown.already_there
                );
                let notice = if shown.locked {
                    t("Found channels were written, but the operator's list is Automatic, so nothing was added to it. To add them, set TKGS to Customisable.").to_owned()
                } else if shown.operator_list {
                    f(
                        "{0} added to the list, {1} added again at the end, {2} were already in it.",
                        &[&shown.appended, &shown.readded, &shown.already_there],
                    )
                } else {
                    let mut text = f(
                        "{0} added, {1} already there and refreshed, {2} removed.",
                        &[&report.added, &report.updated, &report.removed],
                    );
                    if shown.readded > 0 {
                        text += &format!(" {}", f("{0} moved to the end.", &[&shown.readded]));
                    }
                    text
                };
                app.reset_search(Some(notice), cx);
                app.complete_method(Method::Manual);
                app.read_channel_step(cx);
                app.reload_lists(None, cx);
            },
        );
    }
}

/// Diameter of the scan's progress ring.
const RING: f32 = 96.;

/// One carrier row: its progress and, once the scan is over, the channels it found.
fn carrier_row(row: &CarrierRow, over: bool, free_only: bool, palette: &Palette) -> Div {
    let mut title = row.title();
    if row.from_network {
        title += &format!("  ·  {}", t("from the network"));
    }
    let names: Vec<&str> =
        row.channels.iter().filter(|c| logic::offered(c, free_only)).map(|c| c.name.as_str()).collect();
    let (name, colour) = match row.stage {
        Stage::Waiting => ("circle", palette.text_tertiary),
        Stage::Tuning | Stage::Reading => ("loader", palette.focus),
        Stage::Done => ("circle-check", ui::success(palette)),
        Stage::NoSignal | Stage::Unreachable => ("circle-alert", ui::caution(palette)),
        Stage::Failed => ("x", ui::critical(palette)),
    };
    let found = row.channels.len();
    let current = matches!(row.stage, Stage::Tuning | Stage::Reading);
    div()
        .relative()
        .flex()
        .items_start()
        .gap(px(12.))
        .px(px(14.))
        .py(px(10.))
        .rounded(px(ui::RADIUS_ROW))
        .when(current, |s| s.bg(glass::lit(palette)))
        .child(icon(name, 16.).mt(px(2.)).text_color(colour))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_col()
                .gap(px(2.))
                .child(ui::tabular(div()).text_size(px(13.)).font_weight(gpui::FontWeight::SEMIBOLD).child(title))
                .child(widgets::small(row.state(), palette))
                .when(over && !names.is_empty(), |s| {
                    s.child(widgets::small(names.join(", "), palette).text_color(palette.text_tertiary))
                }),
        )
        .when(found > 0, |s| {
            s.child(
                ui::tabular(div())
                    .flex_none()
                    .text_size(px(15.))
                    .font_weight(gpui::FontWeight::EXTRA_BOLD)
                    .text_color(palette.sky)
                    .child(found.to_string()),
            )
        })
}
