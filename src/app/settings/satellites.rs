//! The dish and its transponders. Edits the satellite and transponder tables the receiver tunes from, so
//! changes here affect what can be tuned at all. Names are not edited: stored ones may be single-byte text.

use std::collections::HashMap;
use std::rc::Rc;

use alptra_engine::catalog::tune;
use alptra_engine::catalog::writer::CatalogWriter;
use alptra_engine::catalog::{Satellite, Transponder};
use gpui::{div, prelude::*, px, AnyElement, Context, ElementId, FontWeight, Window};

use super::satellite_picker::{self, Picker, CUSTOM_LNB, LNBS};
use super::widgets::{self, ComboItem, DialogButton};
use super::{
    Dialog, DialogBody, DialogContent, SettingsEvent, SettingsView, SATELLITE_CHANGED_KEY,
};
use crate::i18n::{f, t, t_owned};
use crate::theme::Palette;

#[derive(Default)]
pub struct SatellitesState {
    loaded: bool,
    dishes: Vec<Satellite>,
    carriers: HashMap<i32, Vec<Transponder>>,
    /// The satellite whose transponders are shown.
    dish_id: Option<i32>,
    /// The satellite whose editor is open.
    editing: Option<i32>,
    /// The LNB type set to Other before its oscillators are changed.
    custom_lnb_for: Option<i32>,
    /// The polarisation chosen in the transponder dialog: 0 vertical, 1 horizontal.
    polarisation: usize,
    pub picker: Option<Picker>,
}

const VOLTAGES: [&str; 4] = [
    "Automatic (13/18 V)",
    "Off (0 V)",
    "Fixed 13 V",
    "Fixed 18 V",
];
const TONES: [&str; 3] = ["Automatic", "Always off", "Always on"];
const PROTOCOLS: [&str; 4] = [
    "None",
    "DiSEqC 1.0 (4 inputs)",
    "DiSEqC 1.1 (16 inputs)",
    "DiSEqC 1.1 + 1.0 (cascaded)",
];
const BURSTS: [&str; 3] = ["None", "Burst A", "Burst B"];
const POLARISATIONS: [&str; 2] = ["Vertical (V)", "Horizontal (H)"];

/// None, 1.0, 1.1, or both cascaded, depending on which inputs are set.
pub fn diseqc_mode(dish: &Satellite) -> usize {
    match (dish.diseqc_port != 0, dish.diseqc_uncommitted != 0) {
        (false, false) => 0,
        (true, false) => 1,
        (false, true) => 2,
        (true, true) => 3,
    }
}

fn valid_committed(port: u32) -> u32 {
    if (1..=4).contains(&port) {
        port
    } else {
        1
    }
}

fn valid_uncommitted(input: u32) -> u32 {
    if (1..=16).contains(&input) {
        input
    } else {
        1
    }
}

/// Stored power (0 off, 1 auto, 13 or 18) to the voltage choice and back.
pub fn voltage_choice(power: u32) -> usize {
    match power {
        0 => 1,
        13 => 2,
        18 => 3,
        _ => 0,
    }
}

pub fn voltage_power(choice: usize) -> u32 {
    match choice {
        1 => 0,
        2 => 13,
        3 => 18,
        _ => 1,
    }
}

/// The dish with a new switch protocol, keeping inputs that still apply.
pub fn with_protocol(dish: &Satellite, mode: usize) -> Satellite {
    let mut dish = dish.clone();
    let (port, uncommitted) = match mode {
        0 => (0, 0),
        1 => (valid_committed(dish.diseqc_port), 0),
        2 => (0, valid_uncommitted(dish.diseqc_uncommitted)),
        _ => (
            valid_committed(dish.diseqc_port),
            valid_uncommitted(dish.diseqc_uncommitted),
        ),
    };
    dish.diseqc_port = port;
    dish.diseqc_uncommitted = uncommitted;
    dish
}

fn diseqc_description(dish: &Satellite) -> String {
    match diseqc_mode(dish) {
        1 => f("DiSEqC 1.0, LNB {0}", &[&dish.diseqc_port]),
        2 => f("DiSEqC 1.1, LNB {0}", &[&dish.diseqc_uncommitted]),
        3 => f(
            "DiSEqC 1.1 LNB {0} + 1.0 LNB {1}",
            &[&dish.diseqc_uncommitted, &dish.diseqc_port],
        ),
        _ => t("Single LNB, no DiSEqC").to_owned(),
    }
}

/// Satellite name (or number) and its orbital position.
pub fn dish_name(dish: &Satellite) -> String {
    let place = if dish.orbital_tenths == 0 {
        String::new()
    } else {
        format!(
            "  {:.1}°{}",
            dish.orbital_degrees().abs(),
            if dish.orbital_tenths < 0 { "W" } else { "E" }
        )
    };
    let name = if dish.name.is_empty() {
        f("Satellite {0}", &[&dish.id])
    } else {
        dish.name.clone()
    };
    name + &place
}

fn carrier_name(carrier: &Transponder) -> String {
    format!("{} MHz {}", carrier.frequency_mhz, carrier.polarisation)
}

/// Satellites with their transponders.
type Dishes = (Vec<Satellite>, HashMap<i32, Vec<Transponder>>);

impl SettingsView {
    pub(super) fn enter_satellites(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        self.satellites.editing = None;
        self.satellites.custom_lnb_for = None;
        self.satellites_reload(cx);
    }

    /// Reloads satellites and transponders off the UI thread.
    fn satellites_reload(&mut self, cx: &mut Context<Self>) {
        self.work(
            cx,
            || -> anyhow::Result<Dishes> {
                let writer = CatalogWriter::open(None)?;
                let dishes = writer.satellites()?;
                let mut carriers = HashMap::new();
                for dish in &dishes {
                    carriers.insert(dish.id, writer.transponders(dish.id)?);
                }
                Ok((dishes, carriers))
            },
            |view, read, cx| {
                match read {
                    Ok((dishes, carriers)) => {
                        view.satellites.dishes = dishes;
                        view.satellites.carriers = carriers;
                    }
                    Err(e) => log::warn!("satellites not read: {e}"),
                }
                view.satellites.loaded = true;
                cx.notify();
            },
        );
    }

    /// Writes a satellite's values; the window reloads its tuning data.
    pub(super) fn save_dish(&mut self, dish: Satellite, cx: &mut Context<Self>) {
        if let Some(shown) = self.satellites.dishes.iter_mut().find(|d| d.id == dish.id) {
            *shown = dish.clone();
        }
        log::info!(
            "satellite {}: lnb {}/{}/{}, port {}, unc {}, burst {}, repeat {}, tone {}, power {}, tkgs {:?}",
            dish.id,
            dish.lnb_low_mhz,
            dish.lnb_high_mhz,
            dish.lnb_switch_mhz,
            dish.diseqc_port,
            dish.diseqc_uncommitted,
            dish.tone_burst,
            dish.diseqc_repeat,
            dish.tone_mode,
            dish.lnb_power,
            dish.tkgs_mode
        );
        cx.notify();
        self.work(
            cx,
            move || CatalogWriter::open(None)?.save_satellite(&dish),
            |view, saved, cx| {
                if let Err(e) = saved {
                    log::warn!("satellite not saved: {e}");
                }
                cx.emit(SettingsEvent::Changed("satellite"));
                view.satellites_reload(cx);
                view.tkgs_reload(cx);
            },
        );
    }

    pub(super) fn render_satellites(
        &mut self,
        palette: &Palette,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let mut out = widgets::Cards::new(palette);
        if !self.satellites.loaded {
            return out.finish();
        }
        let dishes = self.satellites.dishes.clone();
        if dishes.is_empty() {
            self.satellites.editing = None;
            out.push(
                widgets::note(
                    t("No satellite has been added yet. Add the one the dish points at."),
                    palette,
                )
                .into_any_element(),
            );
            out.row(self.dish_add_row(palette, cx));
            return out.finish();
        }
        if !dishes.iter().any(|d| Some(d.id) == self.satellites.dish_id) {
            self.satellites.dish_id = Some(dishes[0].id);
        }
        if let Some(editing) = dishes
            .iter()
            .find(|d| Some(d.id) == self.satellites.editing)
        {
            return self.dish_editor(editing, palette, window, cx);
        }
        self.satellites.editing = None;

        out.push(
            widgets::note(t("Each satellite keeps its own LNB and DiSEqC settings. Use Edit on a satellite to change them."), palette)
                .into_any_element(),
        );
        for dish in &dishes {
            let chosen = Some(dish.id) == self.satellites.dish_id;
            out.push(self.dish_card(dish, chosen, palette, cx));
        }
        out.row(self.dish_add_row(palette, cx));
        if let Some(dish) = dishes
            .iter()
            .find(|d| Some(d.id) == self.satellites.dish_id)
        {
            self.dish_transponder_rows(dish, palette, cx, &mut out);
        }
        out.finish()
    }

    /// One satellite in the list: position, how it is reached, and whether its transponders are shown.
    fn dish_card(
        &self,
        dish: &Satellite,
        chosen: bool,
        palette: &Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let kind = satellite_picker::lnb_kind(dish);
        let lnb = if kind == CUSTOM_LNB {
            let high = if dish.lnb_high_mhz > 0 {
                format!(" / {}", dish.lnb_high_mhz)
            } else {
                String::new()
            };
            format!("LNB {}{high} MHz", dish.lnb_low_mhz)
        } else {
            t_owned(LNBS[kind].0)
        };
        let carriers = self.satellites.carriers.get(&dish.id).map_or(0, Vec::len);
        let detail = format!(
            "{lnb}  ·  {}  ·  {}",
            diseqc_description(dish),
            f("{0} transponders", &[&carriers])
        );
        let id = dish.id;
        let words = div()
            .flex_1()
            .min_w_0()
            .flex()
            .flex_col()
            .gap(px(2.))
            .child(
                div()
                    .text_size(px(14.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(dish_name(dish).trim().to_owned()),
            )
            .child(widgets::line(detail, palette));
        let buttons = div()
            .flex()
            .gap(px(8.))
            .child(widgets::button(
                ElementId::Name(format!("dish-carriers-{id}").into()),
                t("Transponders"),
                !chosen,
                palette,
                cx,
                move |view, _, cx| {
                    view.satellites.dish_id = Some(id);
                    cx.notify();
                },
            ))
            .child(widgets::button(
                ElementId::Name(format!("dish-edit-{id}").into()),
                t("Edit satellite"),
                true,
                palette,
                cx,
                move |view, _, cx| {
                    view.dish_open_editor(id, cx);
                },
            ));
        widgets::panel(palette)
            .relative()
            .mb(px(8.))
            .px(px(18.))
            .py(px(14.))
            .when(chosen, |s| s.bg(crate::app::glass::lit(palette)).border_color(crate::app::glass::lit_edge(palette)))
            .flex()
            .items_center()
            .gap(px(12.))
            .child(words)
            .child(buttons)
            .into_any_element()
    }

    fn dish_open_editor(&mut self, id: i32, cx: &mut Context<Self>) {
        self.satellites.dish_id = Some(id);
        self.satellites.editing = Some(id);
        self.satellites.custom_lnb_for = None;
        if let Some(dish) = self.satellites.dishes.iter().find(|d| d.id == id) {
            if dish.diseqc_uncommitted != 0 || dish.tone_burst != 0 || dish.diseqc_repeat != 0 {
                self.expanded.insert(format!("dish-advanced-{id}").into());
            }
        }
        cx.notify();
    }

    fn dish_add_row(&mut self, palette: &Palette, cx: &mut Context<Self>) -> AnyElement {
        widgets::entry(
            widgets::label(
                t("Add a satellite"),
                t("From the list of satellites with their carriers, or entered by hand. With a DiSEqC switch, each satellite is added with the LNB it comes in on."),
                palette,
            ),
            widgets::button("dish-add", t("Add..."), true, palette, cx, |view, _, cx| view.dish_add(cx)),
            palette,
        )
        .into_any_element()
    }

    fn dish_add(&mut self, cx: &mut Context<Self>) {
        self.ask_satellite(false, cx, |view, entry, port, cx| {
            let described = format!(
                "{entry} ({} carriers), input {port}",
                entry.transponders.len()
            );
            view.work(
                cx,
                move || CatalogWriter::open(None)?.install_satellite(&entry, port),
                move |view, installed, cx| match installed {
                    Ok(id) => {
                        log::info!("satellite added: {described}, id {id}");
                        view.satellites.dish_id = Some(id);
                        cx.emit(SettingsEvent::Changed(SATELLITE_CHANGED_KEY));
                        view.satellites_reload(cx);
                    }
                    Err(e) => log::warn!("satellite not added: {e}"),
                },
            );
        });
    }

    // --- editor ---

    fn dish_editor(
        &mut self,
        dish: &Satellite,
        palette: &Palette,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let id = dish.id;
        let mut out = widgets::Cards::new(palette);
        out.row(widgets::item(
            widgets::label(
                f("Edit satellite: {0}", &[&dish_name(dish).trim()]),
                t("These settings belong to this satellite only."),
                palette,
            ),
            widgets::button("dish-back", t("Back"), true, palette, cx, |view, _, cx| {
                view.satellites.editing = None;
                view.satellites.custom_lnb_for = None;
                cx.notify();
            }),
        ));

        out.heading(t("LNB"));
        let kind = if self.satellites.custom_lnb_for == Some(id) {
            CUSTOM_LNB
        } else {
            satellite_picker::lnb_kind(dish)
        };
        let names: Vec<&str> = LNBS.iter().map(|(name, ..)| *name).collect();
        let base = dish.clone();
        out.row(self.dish_choice_row(
            format!("dish-lnb-{id}"),
            t("LNB type"),
            t("What the dish's LNB is. Almost every Ku band dish has a universal LNB."),
            &names,
            kind,
            palette,
            cx,
            move |view, at, cx| {
                if at == CUSTOM_LNB {
                    view.satellites.custom_lnb_for = Some(id);
                    cx.notify();
                    return;
                }
                view.satellites.custom_lnb_for = None;
                let (_, low, high, switch) = LNBS[at];
                view.save_dish(
                    Satellite {
                        lnb_low_mhz: low,
                        lnb_high_mhz: high,
                        lnb_switch_mhz: switch,
                        ..base.clone()
                    },
                    cx,
                );
            },
        ));
        if kind == CUSTOM_LNB {
            type Set = fn(&mut Satellite, u32);
            let oscillators: [(&str, &'static str, &'static str, u32, Set); 3] = [
                (
                    "low",
                    "Low band oscillator",
                    "Used below the band switch.",
                    dish.lnb_low_mhz,
                    |d, v| d.lnb_low_mhz = v,
                ),
                (
                    "high",
                    "High band oscillator",
                    "Used at and above the band switch. Zero leaves the dish single band.",
                    dish.lnb_high_mhz,
                    |d, v| d.lnb_high_mhz = v,
                ),
                (
                    "switch",
                    "Band switch",
                    "The carrier above which the high oscillator and the tone are used.",
                    dish.lnb_switch_mhz,
                    |d, v| d.lnb_switch_mhz = v,
                ),
            ];
            for (key, title, description, value, set) in oscillators {
                out.row(self.dish_number_row(
                    format!("dish-{key}-{id}"),
                    t_owned(title),
                    t_owned(description),
                    (value, 0, 15_000),
                    Some("MHz"),
                    id,
                    set,
                    palette,
                    window,
                    cx,
                ));
            }
        }

        let base = dish.clone();
        out.row(self.dish_choice_row(
            format!("dish-voltage-{id}"),
            t("LNB voltage"),
            t("Automatic selects 13 V for vertical and 18 V for horizontal polarisation."),
            &VOLTAGES,
            voltage_choice(dish.lnb_power),
            palette,
            cx,
            move |view, at, cx| {
                view.save_dish(
                    Satellite {
                        lnb_power: voltage_power(at),
                        ..base.clone()
                    },
                    cx,
                )
            },
        ));
        let base = dish.clone();
        out.row(self.dish_choice_row(
            format!("dish-tone-{id}"),
            t("22 kHz tone"),
            t("Automatic follows the band switch above."),
            &TONES,
            dish.tone_mode.min(2) as usize,
            palette,
            cx,
            move |view, at, cx| {
                view.save_dish(
                    Satellite {
                        tone_mode: at as u32,
                        ..base.clone()
                    },
                    cx,
                )
            },
        ));

        out.heading(t("DiSEqC"));
        let mode = diseqc_mode(dish);
        let base = dish.clone();
        out.row(self.dish_choice_row(
            format!("dish-protocol-{id}"),
            t("Switch protocol"),
            t("Which DiSEqC command reaches this satellite."),
            &PROTOCOLS,
            mode,
            palette,
            cx,
            move |view, at, cx| view.save_dish(with_protocol(&base, at), cx),
        ));
        if mode == 1 || mode == 3 {
            let base = dish.clone();
            out.row(self.dish_choice_row(
                format!("dish-committed-{id}"),
                t("DiSEqC 1.0 input"),
                t("Committed switch input, from 1 to 4."),
                &["LNB 1", "LNB 2", "LNB 3", "LNB 4"],
                valid_committed(dish.diseqc_port) as usize - 1,
                palette,
                cx,
                move |view, at, cx| {
                    view.save_dish(
                        Satellite {
                            diseqc_port: at as u32 + 1,
                            ..base.clone()
                        },
                        cx,
                    )
                },
            ));
        }
        if mode == 2 || mode == 3 {
            let inputs: Vec<String> = (1..=16).map(|n| format!("LNB {n}")).collect();
            let inputs: Vec<&str> = inputs.iter().map(String::as_str).collect();
            let base = dish.clone();
            out.row(self.dish_choice_row(
                format!("dish-uncommitted-{id}"),
                t("DiSEqC 1.1 LNB"),
                t("Uncommitted switch LNB, from 1 to 16."),
                &inputs,
                valid_uncommitted(dish.diseqc_uncommitted) as usize - 1,
                palette,
                cx,
                move |view, at, cx| {
                    view.save_dish(
                        Satellite {
                            diseqc_uncommitted: at as u32 + 1,
                            ..base.clone()
                        },
                        cx,
                    )
                },
            ));
        }

        let advanced = format!("dish-advanced-{id}");
        out.push(
            div()
                .my(px(2.))
                .child(self.expander_header(
                    advanced.clone(),
                    t("Advanced DiSEqC: tone burst and repeats"),
                    palette,
                    cx,
                ))
                .into_any_element(),
        );
        if self.expanded.contains(advanced.as_str()) {
            let base = dish.clone();
            out.row(self.dish_choice_row(
                format!("dish-burst-{id}"),
                t("Tone burst"),
                t("The older two-way selection, alongside DiSEqC."),
                &BURSTS,
                dish.tone_burst.min(2) as usize,
                palette,
                cx,
                move |view, at, cx| {
                    view.save_dish(
                        Satellite {
                            tone_burst: at as u32,
                            ..base.clone()
                        },
                        cx,
                    )
                },
            ));
            out.row(self.dish_number_row(
                format!("dish-repeat-{id}"),
                t_owned("Repeat the command"),
                t_owned("Some switches miss the first command. Two is the most any needs."),
                (dish.diseqc_repeat, 0, 2),
                None,
                id,
                |d, v| d.diseqc_repeat = v,
                palette,
                window,
                cx,
            ));
        }
        out.finish()
    }

    /// A row with a choice from a list, saved only when the choice changes.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn dish_choice_row(
        &self,
        id: String,
        title: &str,
        description: &str,
        choices: &[&str],
        selected: usize,
        palette: &Palette,
        cx: &mut Context<Self>,
        save: impl Fn(&mut SettingsView, usize, &mut Context<SettingsView>) + 'static,
    ) -> AnyElement {
        let items: Vec<ComboItem> = choices
            .iter()
            .map(|choice| ComboItem::new(t_owned(choice)))
            .collect();
        let selected = selected.min(choices.len().saturating_sub(1));
        let combo = widgets::combo(
            self,
            id,
            items,
            Some(selected),
            220.,
            true,
            palette,
            cx,
            move |view, at, _, cx| {
                if at != selected {
                    save(view, at, cx);
                }
            },
        );
        widgets::item(widgets::label(title.to_owned(), description.to_owned(), palette), combo).into_any_element()
    }

    /// A numeric row for one satellite, saved when committed with a value differing from the stored one.
    #[allow(clippy::too_many_arguments)]
    fn dish_number_row(
        &mut self,
        id: String,
        title: String,
        description: String,
        (value, minimum, maximum): (u32, i64, i64),
        unit: Option<&str>,
        dish_id: i32,
        set: fn(&mut Satellite, u32),
        palette: &Palette,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let editor = self.number_box(
            id,
            value as i64,
            minimum,
            maximum,
            palette,
            window,
            cx,
            move |view, number, _, cx| {
                let Some(mut dish) = view
                    .satellites
                    .dishes
                    .iter()
                    .find(|d| d.id == dish_id)
                    .cloned()
                else {
                    return;
                };
                let before = dish.clone();
                set(&mut dish, number as u32);
                if dish != before {
                    view.save_dish(dish, cx);
                }
            },
        );
        let side = match unit {
            Some(unit) => widgets::with_unit(editor, unit.to_owned(), palette),
            None => editor,
        };
        widgets::item(widgets::label(title, description, palette), side).into_any_element()
    }

    // --- transponders ---

    fn dish_transponder_rows(
        &mut self,
        dish: &Satellite,
        palette: &Palette,
        cx: &mut Context<Self>,
        out: &mut widgets::Cards,
    ) {
        let named = dish_name(dish).trim().to_owned();
        out.heading(f("{0} — transponders", &[&named]));
        let carriers = self
            .satellites
            .carriers
            .get(&dish.id)
            .cloned()
            .unwrap_or_default();
        out.push(
            widgets::note(
                if carriers.is_empty() {
                    t("None yet. A scan needs at least one carrier to look at.").to_owned()
                } else {
                    f("{0} carriers on this satellite.", &[&carriers.len()])
                },
                palette,
            )
            .into_any_element(),
        );
        for carrier in carriers {
            let reach = match tune::resolve(dish, &carrier) {
                Some(tuned) => format!("  ·  {} MHz L-band", tuned.lband_khz / 1000),
                None => format!("  ·  {}", t("outside what this dish can reach")),
            };
            let label = div()
                .flex()
                .flex_col()
                .gap(px(2.))
                .child(div().text_size(px(14.)).child(carrier_name(&carrier)))
                .child(widgets::line(
                    f("{0} ksps", &[&carrier.symbol_rate_ksps]) + &reach,
                    palette,
                ));
            let key = format!("{}-{}", carrier.satellite_id, carrier.position);
            let (dish_for_edit, carrier_for_edit) = (dish.clone(), carrier.clone());
            let (dish_for_remove, carrier_for_remove) = (dish.id, carrier.clone());
            let buttons = div()
                .flex()
                .gap(px(8.))
                .child(widgets::button(
                    ElementId::Name(format!("carrier-change-{key}").into()),
                    t("Change"),
                    true,
                    palette,
                    cx,
                    move |view, _, cx| {
                        view.dish_edit_transponder(dish_for_edit.id, Some(carrier_for_edit.clone()), cx);
                    },
                ))
                .child(widgets::button(
                    ElementId::Name(format!("carrier-remove-{key}").into()),
                    t("Remove"),
                    true,
                    palette,
                    cx,
                    move |view, _, cx| {
                        view.dish_remove_transponder(dish_for_remove, carrier_for_remove.clone(), cx);
                    },
                ));
            out.row(widgets::item(label, buttons));
        }
        let id = dish.id;
        out.row(
            div()
                .py(px(14.))
                .child(div().flex().child(widgets::button(
                    "carrier-add",
                    t("Add a transponder"),
                    true,
                    palette,
                    cx,
                    move |view, _, cx| {
                        view.dish_edit_transponder(id, None, cx);
                    },
                ))),
        );
    }

    fn dish_edit_transponder(
        &mut self,
        dish_id: i32,
        carrier: Option<Transponder>,
        cx: &mut Context<Self>,
    ) {
        self.drop_input("carrier-mhz");
        self.drop_input("carrier-ksps");
        self.satellites.polarisation =
            usize::from(carrier.as_ref().is_some_and(|c| c.polarisation == 'H'));
        let mhz = carrier.as_ref().map_or(11_000, |c| c.frequency_mhz) as i64;
        let ksps = carrier.as_ref().map_or(27_500, |c| c.symbol_rate_ksps) as i64;
        let content: DialogContent = Rc::new(
            move |view: &mut SettingsView,
                  palette: &Palette,
                  window: &mut Window,
                  cx: &mut Context<SettingsView>| {
                let header = |text: &str| div().text_size(px(14.)).child(text.to_owned());
                let frequency = view.number_box(
                    "carrier-mhz",
                    mhz,
                    3_000,
                    13_000,
                    palette,
                    window,
                    cx,
                    |_, _, _, _| {},
                );
                let rate = view.number_box(
                    "carrier-ksps",
                    ksps,
                    1_000,
                    60_000,
                    palette,
                    window,
                    cx,
                    |_, _, _, _| {},
                );
                let items: Vec<ComboItem> = POLARISATIONS
                    .iter()
                    .map(|p| ComboItem::new(t_owned(p)))
                    .collect();
                let chosen = view.satellites.polarisation;
                let polarisation = widgets::combo(
                    view,
                    "carrier-pol",
                    items,
                    Some(chosen),
                    300.,
                    true,
                    palette,
                    cx,
                    |view, at, _, cx| {
                        view.satellites.polarisation = at;
                        cx.notify();
                    },
                );
                div()
                    .w(px(300.))
                    .flex()
                    .flex_col()
                    .gap(px(12.))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(6.))
                            .child(header(t("Carrier")))
                            .child(frequency),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(6.))
                            .child(header(t("Symbol rate")))
                            .child(rate),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(6.))
                            .child(header(t("Polarisation")))
                            .child(polarisation),
                    )
                    .into_any_element()
            },
        );
        let title = if carrier.is_none() {
            t("Add a transponder")
        } else {
            t("Change the transponder")
        };
        self.open_dialog(
            Dialog {
                title: title.to_owned(),
                body: DialogBody::Custom(content),
                primary: Some(t("Save").to_owned()),
                secondary: None,
                close: Some(t("Cancel").to_owned()),
                default: DialogButton::Primary,
                primary_enabled: true,
                width: 360.,
                answer: Rc::new(move |view, button, _, cx| {
                    if button == DialogButton::Primary {
                        view.dish_save_transponder(dish_id, carrier.clone(), (mhz, ksps), cx);
                    }
                }),
            },
            cx,
        );
    }

    fn dish_save_transponder(
        &mut self,
        dish_id: i32,
        carrier: Option<Transponder>,
        shown: (i64, i64),
        cx: &mut Context<Self>,
    ) {
        let typed = |view: &Self, id: &str, fallback: i64, range: (i64, i64)| -> u32 {
            let text = view
                .existing_input(id)
                .map(|e| e.read(cx).text().trim().to_owned());
            match text.map(|text| text.parse::<i64>()) {
                Some(Ok(number)) => number.clamp(range.0, range.1) as u32,
                Some(Err(_)) => 0,
                None => fallback as u32,
            }
        };
        let mhz = typed(self, "carrier-mhz", shown.0, (3_000, 13_000));
        let ksps = typed(self, "carrier-ksps", shown.1, (1_000, 60_000));
        let pol = if self.satellites.polarisation == 1 {
            'H'
        } else {
            'V'
        };
        if mhz == 0 || ksps == 0 {
            return;
        }
        self.work(
            cx,
            move || -> anyhow::Result<()> {
                let writer = CatalogWriter::open(None)?;
                match carrier {
                    None => {
                        let added = writer.add_transponder(dish_id, mhz, ksps, pol)?;
                        log::info!(
                            "transponder added: {} MHz {} {} ksps",
                            added.frequency_mhz,
                            added.polarisation,
                            added.symbol_rate_ksps
                        );
                    }
                    Some(carrier) => {
                        let position = carrier.position;
                        writer.save_transponder(&Transponder {
                            frequency_mhz: mhz,
                            symbol_rate_ksps: ksps,
                            polarisation: pol,
                            ..carrier
                        })?;
                        log::info!("transponder {position} changed: {mhz} MHz {pol} {ksps} ksps");
                    }
                }
                Ok(())
            },
            |view, saved, cx| {
                if let Err(e) = saved {
                    log::warn!("transponder not saved: {e}");
                }
                cx.emit(SettingsEvent::Changed("transponder"));
                view.satellites_reload(cx);
            },
        );
    }

    fn dish_remove_transponder(&mut self, dish_id: i32, carrier: Transponder, cx: &mut Context<Self>) {
        let mut dialog = Dialog::ask(
            f("Remove {0}?", &[&carrier_name(&carrier)]),
            t("The channels found on this carrier go with it. A scan can find them again."),
            t("Remove"),
            move |view, button, _, cx| {
                if button != DialogButton::Primary {
                    return;
                }
                let position = carrier.position;
                view.work(
                    cx,
                    move || CatalogWriter::open(None)?.delete_transponder(dish_id, position),
                    move |view, removed, cx| {
                        match removed {
                            Ok(()) => log::info!(
                                "transponder {position} removed from satellite {dish_id}"
                            ),
                            Err(e) => log::warn!("transponder not removed: {e}"),
                        }
                        cx.emit(SettingsEvent::Changed("transponder"));
                        view.satellites_reload(cx);
                    },
                );
            },
        );
        dialog.default = DialogButton::Close;
        self.open_dialog(dialog, cx);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dish(port: u32, uncommitted: u32) -> Satellite {
        Satellite {
            id: 3,
            name: String::new(),
            orbital_tenths: -8,
            diseqc_port: port,
            lnb_low_mhz: 9750,
            lnb_high_mhz: 10600,
            lnb_switch_mhz: 11700,
            diseqc_uncommitted: uncommitted,
            tone_burst: 0,
            diseqc_repeat: 0,
            tone_mode: 0,
            lnb_power: 1,
            tkgs_mode: Default::default(),
            selected_tkgs_list: 0,
        }
    }

    #[test]
    fn protocols() {
        assert_eq!(diseqc_mode(&dish(0, 0)), 0);
        assert_eq!(diseqc_mode(&dish(2, 0)), 1);
        assert_eq!(diseqc_mode(&dish(0, 7)), 2);
        assert_eq!(diseqc_mode(&dish(2, 7)), 3);
        let both = with_protocol(&dish(0, 0), 3);
        assert_eq!((both.diseqc_port, both.diseqc_uncommitted), (1, 1));
        let kept = with_protocol(&dish(3, 9), 1);
        assert_eq!((kept.diseqc_port, kept.diseqc_uncommitted), (3, 0));
        let none = with_protocol(&dish(3, 9), 0);
        assert_eq!((none.diseqc_port, none.diseqc_uncommitted), (0, 0));
    }

    #[test]
    fn voltages() {
        for choice in 0..4 {
            assert_eq!(voltage_choice(voltage_power(choice)), choice);
        }
        assert_eq!(voltage_choice(7), 0);
    }

    #[test]
    fn names() {
        assert_eq!(dish_name(&dish(0, 0)), "Satellite 3  0.8°W");
        let mut named = dish(0, 0);
        named.name = "Türksat".into();
        named.orbital_tenths = 420;
        assert_eq!(dish_name(&named), "Türksat  42.0°E");
    }
}
