//! The dish step: added satellites, a catalogue satellite with its switch input, and a manually entered one.

use std::rc::Rc;

use alptra_engine::catalog::models::Satellite;
use alptra_engine::catalog::satellites::{self, CatalogSatellite};
use alptra_engine::catalog::writer::CatalogWriter;
use gpui::{div, prelude::*, px, AnyElement, Context, Div, Window};

use super::super::{tv, ui};
use super::logic::{self, ByHand};
use super::widgets::{self, act, button, card, pick, Kind};
use super::{home, page, AlptraApp, Field, Open};
use crate::i18n::{f, t};
use crate::theme::Palette;

impl AlptraApp {
    pub(super) fn satellite_page(&mut self, palette: &Palette, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let Some(setup) = self.setup.as_ref() else { return div().into_any_element() };
        let dishes = setup.dishes.clone();
        let installed: Vec<i32> = dishes.iter().map(|d| d.orbital_tenths).collect();
        let ports: Vec<u32> = dishes.iter().map(|d| d.diseqc_port).collect();
        let all = satellites::all();
        let home = home::ALL[home::current(setup.country, crate::i18n::language())].satellite_tenths;
        let picked = setup.picked.unwrap_or_else(|| logic::offered_satellite(all, &installed, Some(home)));
        let port = setup.port.unwrap_or_else(|| logic::default_port(&ports));
        let (open, removing, by_hand) = (setup.open, setup.removing.clone(), setup.by_hand.is_some());

        let mut body = div().flex().flex_col().gap(px(6.));
        if dishes.is_empty() {
            body = body.child(widgets::note(t("No satellite has been added yet."), palette));
        }
        for (i, dish) in dishes.iter().enumerate() {
            let input = if dish.diseqc_port == 0 {
                t("Single LNB, no DiSEqC").to_owned()
            } else {
                f("DiSEqC switch, LNB {0}", &[&dish.diseqc_port])
            };
            let chosen = dish.clone();
            let actions = div()
                .flex()
                .items_center()
                .gap(px(12.))
                .child(div().text_size(px(13.)).text_color(palette.text_secondary).child(input))
                .child(button(("setup-remove", i), t("Remove"), Kind::Plain, true, palette, cx, act(move |app, cx| {
                    if let Some(s) = app.setup.as_mut() {
                        s.removing = Some(chosen.clone());
                        cx.notify();
                    }
                })));
            let name = div()
                .flex()
                .items_center()
                .gap(px(12.))
                .child(widgets::status_plate("satellite-dish", palette.sky, 34.))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .child(div().font_weight(gpui::FontWeight::SEMIBOLD).child(dish.name.clone()))
                        .child(ui::tabular(widgets::small(satellites::format_position(dish.orbital_tenths), palette))),
                );
            body = body.child(card(name, Some(actions.into_any_element()), palette));
            if removing.as_ref().is_some_and(|r| r.id == dish.id) {
                body = body.child(self.remove_confirm(dish, palette, cx));
            }
        }

        let toggle = |which: Open| {
            act(move |app, cx| {
                if let Some(s) = app.setup.as_mut() {
                    s.open = if s.open == Some(which) { None } else { Some(which) };
                    cx.notify();
                }
            })
        };
        let satellite_box = widgets::dropdown(
            "setup-satellite",
            Some(t("Satellite")),
            all.get(picked).map(|s| logic::satellite_label(s, &installed)).unwrap_or_default(),
            all.iter().map(|s| logic::satellite_label(s, &installed)).collect(),
            open == Some(Open::Satellite),
            320.,
            palette,
            cx,
            toggle(Open::Satellite),
            pick(|app, chosen, cx| {
                if let Some(s) = app.setup.as_mut() {
                    s.picked = Some(chosen);
                    s.open = None;
                    cx.notify();
                }
            }),
        );
        let port_box = port_dropdown("setup-port", port, open == Some(Open::Port), palette, cx, toggle(Open::Port), |s, p| {
            s.port = Some(p)
        });
        let add = button(
            "setup-add",
            t(if dishes.is_empty() { "Add" } else { "Add another" }),
            Kind::Plain,
            true,
            palette,
            cx,
            act(move |app, cx| app.add_satellite(picked, port, cx)),
        );
        body = body.child(
            widgets::panel(palette)
                .mt(px(14.))
                .p(px(16.))
                .flex()
                .flex_wrap()
                .items_start()
                .gap(px(12.))
                .child(satellite_box)
                .child(port_box)
                .child(div().pt(px(24.)).child(add)),
        );

        if by_hand {
            body = body.child(self.by_hand_form(&installed, palette, window, cx));
        } else {
            body = body.child(widgets::link("setup-by-hand", t("Add by hand..."), palette, cx, act(|app, cx| {
                if let Some(s) = app.setup.as_mut() {
                    s.by_hand = Some(ByHand::new());
                    s.by_hand_port = None;
                    s.by_hand_problem = None;
                    s.open = None;
                    cx.notify();
                }
            })));
        }
        body = body.child(widgets::note(
            t("A universal LNB needs nothing more. The oscillators, the tone and the carriers are in Settings, Satellite."),
            palette,
        ));
        page(
            "satellite-dish",
            "The dish",
            "The satellite the dish points at. A single LNB needs no DiSEqC; with a switch, each satellite is added with the LNB it comes in on.",
            body.into_any_element(),
            palette,
        )
    }

    fn remove_confirm(&mut self, dish: &Satellite, palette: &Palette, cx: &mut Context<Self>) -> Div {
        let id = dish.id;
        let name = dish.name.clone();
        div()
            .flex()
            .flex_col()
            .gap(px(10.))
            .p(px(16.))
            .rounded(px(crate::app::ui::RADIUS_CARD))
            .border_1()
            .border_color(super::super::ui::critical(palette).opacity(0.4))
            .bg(super::super::ui::critical(palette).opacity(0.08))
            .child(widgets::strong(f("Remove {0}?", &[&dish.name])))
            .child(widgets::small(t("The satellite, its carriers and any channels found on it will be removed."), palette))
            .child(
                div()
                    .flex()
                    .gap(px(8.))
                    .child(button("setup-remove-yes", t("Remove"), Kind::Accent, true, palette, cx, act(move |app, cx| {
                        app.remove_satellite(id, name.clone(), cx)
                    })))
                    .child(button("setup-remove-no", t("Cancel"), Kind::Plain, true, palette, cx, act(|app, cx| {
                        if let Some(s) = app.setup.as_mut() {
                            s.removing = None;
                            cx.notify();
                        }
                    }))),
            )
    }

    fn by_hand_form(&mut self, installed: &[i32], palette: &Palette, window: &Window, cx: &mut Context<Self>) -> Div {
        let Some(setup) = self.setup.as_ref() else { return div() };
        let Some(form) = setup.by_hand.clone() else { return div() };
        let focus = setup.fields.clone();
        let problem = setup.by_hand_problem.clone();
        let open = setup.open;
        let ports: Vec<u32> = setup.dishes.iter().map(|d| d.diseqc_port).collect();
        let port = setup.by_hand_port.unwrap_or_else(|| logic::default_port(&ports));
        let typed = |field: Field| -> widgets::Typed {
            Rc::new(move |app, event, cx| app.setup_field_key(field, event, cx))
        };
        let toggle = |which: Open| {
            act(move |app, cx| {
                if let Some(s) = app.setup.as_mut() {
                    s.open = if s.open == Some(which) { None } else { Some(which) };
                    cx.notify();
                }
            })
        };
        let direction = |west: bool, label: &'static str, cx: &mut Context<Self>| {
            let chosen = form.west == west;
            super::super::ui::segment(("setup-direction", usize::from(west)), None, Some(t(label).into()), chosen, palette)
                .min_w(px(64.))
                .on_click(cx.listener(move |app, _, _, cx| {
                    if let Some(form) = app.setup.as_mut().and_then(|s| s.by_hand.as_mut()) {
                        form.west = west;
                        cx.notify();
                    }
                }))
        };
        let (east, west) = (direction(false, "East", cx), direction(true, "West", cx));
        let lnb = widgets::dropdown(
            "setup-lnb",
            Some(t("LNB")),
            t(logic::LNBS[form.lnb].0).to_owned(),
            logic::LNBS.iter().map(|l| t(l.0).to_owned()).collect(),
            open == Some(Open::Lnb),
            280.,
            palette,
            cx,
            toggle(Open::Lnb),
            pick(|app, chosen, cx| {
                if let Some(s) = app.setup.as_mut() {
                    s.open = None;
                    if let Some(form) = s.by_hand.as_mut() {
                        form.lnb = chosen;
                    }
                    cx.notify();
                }
            }),
        );
        let oscillators = (form.lnb == logic::LNBS.len() - 1).then(|| {
            div()
                .flex()
                .gap(px(8.))
                .child(widgets::text_field("setup-low", t("Low band (MHz)"), &form.low, "", &focus[2], 120., palette, window, cx, typed(Field::Low)))
                .child(widgets::text_field("setup-high", t("High band (MHz)"), &form.high, "", &focus[3], 120., palette, window, cx, typed(Field::High)))
                .child(widgets::text_field("setup-switch", t("Switch (MHz)"), &form.switch, "", &focus[4], 120., palette, window, cx, typed(Field::Switch)))
        });
        let port_box = port_dropdown("setup-hand-port", port, open == Some(Open::ByHandPort), palette, cx, toggle(Open::ByHandPort), |s, p| {
            s.by_hand_port = Some(p)
        });
        let taken = installed.to_vec();
        widgets::panel(palette)
            .mt(px(10.))
            .flex()
            .flex_col()
            .gap(px(12.))
            .p(px(18.))
            .border_color(super::super::glass::lit_edge(palette))
            .child(div().text_size(px(17.)).font_weight(gpui::FontWeight::BOLD).child(t("Add a satellite")))
            .child(widgets::text_field("setup-name", t("Name"), &form.name, t("Satellite name"), &focus[0], 320., palette, window, cx, typed(Field::Name)))
            .child(
                div()
                    .flex()
                    .items_end()
                    .gap(px(8.))
                    .child(widgets::text_field("setup-degrees", t("Position (degrees)"), &form.degrees, "", &focus[1], 160., palette, window, cx, typed(Field::Degrees)))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(6.))
                            .child(
                                div()
                                    .text_size(px(12.))
                                    .font_weight(gpui::FontWeight::MEDIUM)
                                    .text_color(palette.text_secondary)
                                    .child(t("Direction")),
                            )
                            .child(super::super::ui::segmented(palette).child(east).child(west)),
                    ),
            )
            .child(lnb)
            .children(oscillators)
            .child(widgets::small(
                t("A satellite entered by hand has no transponders yet: add them on the Satellite page, or find them with a blind search."),
                palette,
            ))
            .child(port_box)
            .children(problem.map(|p| div().text_size(px(12.)).text_color(super::super::ui::critical(palette)).child(p)))
            .child(
                div()
                    .flex()
                    .gap(px(8.))
                    .child(button("setup-hand-add", t("Add"), Kind::Accent, true, palette, cx, act(move |app, cx| {
                        app.add_by_hand(&taken, port, cx)
                    })))
                    .child(button("setup-hand-cancel", t("Cancel"), Kind::Plain, true, palette, cx, act(|app, cx| {
                        if let Some(s) = app.setup.as_mut() {
                            s.by_hand = None;
                            s.open = None;
                            cx.notify();
                        }
                    }))),
            )
    }

    fn add_satellite(&mut self, picked: usize, port: u32, cx: &mut Context<Self>) {
        let Some(entry) = satellites::all().get(picked) else { return };
        self.install_satellite(entry.clone(), port, "satellite", cx);
    }

    fn add_by_hand(&mut self, taken: &[i32], port: u32, cx: &mut Context<Self>) {
        let Some(setup) = self.setup.as_mut() else { return };
        let Some(form) = setup.by_hand.as_ref() else { return };
        match logic::by_hand_satellite(form, taken) {
            Ok(entry) => {
                setup.by_hand = None;
                self.install_satellite(entry, port, "satellite by hand", cx);
            }
            Err(problem) => setup.by_hand_problem = Some(problem),
        }
        cx.notify();
    }

    fn install_satellite(&mut self, entry: CatalogSatellite, port: u32, what: &'static str, cx: &mut Context<Self>) {
        tv::work(
            cx,
            move || {
                let id = CatalogWriter::open(None).and_then(|mut w| w.install_satellite(&entry, port));
                (entry.to_string(), id)
            },
            move |app, (name, id), cx| {
                match id {
                    Ok(id) => log::info!("setup: {what} {name}, input {port}, id {id}"),
                    Err(e) => {
                        log::warn!("setup: {what} not added: {e:#}");
                        return;
                    }
                }
                app.satellites_changed(cx);
            },
        );
    }

    fn remove_satellite(&mut self, id: i32, name: String, cx: &mut Context<Self>) {
        if let Some(s) = self.setup.as_mut() {
            s.removing = None;
        }
        tv::work(
            cx,
            move || CatalogWriter::open(None).and_then(|mut w| w.remove_satellite(id)),
            move |app, removed, cx| {
                match removed {
                    Ok(true) => log::info!("setup: satellite {id} {name} removed"),
                    Ok(false) => return,
                    Err(e) => {
                        log::warn!("setup: satellite not removed: {e:#}");
                        return;
                    }
                }
                app.satellites_changed(cx);
            },
        );
        cx.notify();
    }

    /// The channel list follows the satellites, and the channel method resets.
    fn satellites_changed(&mut self, cx: &mut Context<Self>) {
        if let Some(s) = self.setup.as_mut() {
            s.method = None;
            s.completed = false;
        }
        self.read_dishes(cx);
        self.reload_lists(None, cx);
    }
}

/// The DiSEqC switch dropdown; `store` saves the chosen port.
fn port_dropdown(
    id: &'static str,
    port: u32,
    open: bool,
    palette: &Palette,
    cx: &mut Context<AlptraApp>,
    toggle: widgets::Act,
    store: fn(&mut super::Setup, u32),
) -> Div {
    widgets::dropdown(
        id,
        Some(t("DiSEqC switch")),
        t(logic::PORT_CHOICES[(port as usize).min(4)]).to_owned(),
        logic::PORT_CHOICES.iter().map(|c| t(c).to_owned()).collect(),
        open,
        180.,
        palette,
        cx,
        toggle,
        pick(move |app, chosen, cx| {
            if let Some(s) = app.setup.as_mut() {
                store(s, chosen as u32);
                s.open = None;
                cx.notify();
            }
        }),
    )
}
