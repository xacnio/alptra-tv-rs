//! Add-satellite dialog: a catalogue entry or a manual one, plus the DiSEqC switch input the dish is on.

use std::rc::Rc;

use alptra_engine::catalog::satellites::{self, CatalogSatellite, TURKSAT_ORBITAL_TENTHS};
use alptra_engine::catalog::writer::CatalogWriter;
use alptra_engine::catalog::Satellite;
use alptra_engine::iptv::store::IptvStore;
use gpui::{div, prelude::*, px, AnyElement, Context, Window};

use super::widgets::{self, ComboItem, DialogButton};
use super::{Dialog, DialogBody, DialogContent, SettingsView};
use crate::i18n::{f, t, t_owned};
use crate::theme::Palette;

/// The positions most dishes here point at, offered first when nothing is added yet.
const USUAL: [i32; 5] = [TURKSAT_ORBITAL_TENTHS, 130, 192, 70, 160];

/// DiSEqC options by stored port: none, then the switch inputs.
pub const PORT_CHOICES: [&str; 5] = ["None (single LNB)", "LNB 1", "LNB 2", "LNB 3", "LNB 4"];

/// Offered LNBs with oscillators and band switch; the last is set manually.
pub const LNBS: [(&str, u32, u32, u32); 5] = [
    ("Universal (9750 / 10600 MHz)", 9750, 10600, 11700),
    ("Single band, 9750 MHz", 9750, 0, 0),
    ("Single band, 10600 MHz", 10600, 0, 0),
    ("Single band, 10750 MHz", 10750, 0, 0),
    ("Other: set the oscillators", 9750, 10600, 11700),
];

pub const CUSTOM_LNB: usize = LNBS.len() - 1;

/// Which `LNBS` entry matches a satellite's oscillators; the last (manual) for any other.
pub fn lnb_kind(satellite: &Satellite) -> usize {
    LNBS[..CUSTOM_LNB]
        .iter()
        .position(|(_, low, high, switch)| {
            *low == satellite.lnb_low_mhz
                && *high == satellite.lnb_high_mhz
                && (*high == 0 || *switch == satellite.lnb_switch_mhz)
        })
        .unwrap_or(CUSTOM_LNB)
}

/// Catalogue entry to offer: the country's own, then common ones, then the first not yet added.
pub fn offered(all: &[CatalogSatellite], installed: &[i32], home: Option<i32>) -> usize {
    let usual = home.into_iter().chain(USUAL);
    let found = usual
        .filter_map(|position| all.iter().position(|s| s.orbital_tenths == position))
        .find(|at| !installed.contains(&all[*at].orbital_tenths));
    found
        .or_else(|| {
            all.iter()
                .position(|s| !installed.contains(&s.orbital_tenths))
        })
        .unwrap_or(0)
}

/// None for the first satellite; later ones are offered the next input after those in use.
pub fn default_port(installed: &[Satellite]) -> usize {
    match installed.iter().map(|dish| dish.diseqc_port).max() {
        None => 0,
        Some(highest) => (highest.max(1) + 1).min(4) as usize,
    }
}

/// Most common dish position for the country chosen in setup, else for the interface language.
pub fn home_tenths(country: &str, language: i32) -> i32 {
    let code = if country.is_empty() {
        match language {
            1 => "GB",
            2 => "DE",
            _ => "TR",
        }
    } else {
        country
    };
    match code {
        "AZ" => 460,
        "DE" | "AT" | "FR" | "ES" => 192,
        "CH" | "IT" | "PL" => 130,
        "NL" | "BE" => 235,
        "GB" | "IE" => 282,
        "GR" => 390,
        "BG" => 19,
        "RO" | "DK" | "SE" | "NO" => -8,
        _ => TURKSAT_ORBITAL_TENTHS,
    }
}

/// Degrees as typed, with a point or comma; returns tenths, east positive.
pub fn tenths(typed: &str, west: bool) -> i32 {
    let degrees: f64 = typed.trim().replace(',', ".").parse().unwrap_or(0.0);
    let tenths = (degrees.clamp(0.0, 180.0) * 10.0).round() as i32;
    if west {
        -tenths
    } else {
        tenths
    }
}

fn decimal(c: char) -> bool {
    c.is_ascii_digit() || c == '.' || c == ','
}

/// Dialog choices while open.
pub struct Picker {
    pub manual: bool,
    pub satellite: usize,
    pub port: usize,
    pub west: bool,
    pub lnb: usize,
    pub problem: Option<String>,
    pub taken: Vec<i32>,
    pub done: PickedHandler,
}

/// What the page does with the chosen satellite and switch input.
pub type PickedHandler = Rc<dyn Fn(&mut SettingsView, CatalogSatellite, u32, &mut Context<SettingsView>)>;

const INPUTS: [&str; 5] = [
    "picker-name",
    "picker-degrees",
    "picker-low",
    "picker-high",
    "picker-switch",
];

impl SettingsView {
    /// Asks for a satellite to add; `done` receives it and its switch input.
    pub(super) fn ask_satellite(
        &mut self,
        manual: bool,
        cx: &mut Context<Self>,
        done: impl Fn(&mut SettingsView, CatalogSatellite, u32, &mut Context<SettingsView>) + 'static,
    ) {
        let language = crate::i18n::language();
        let done: PickedHandler =
            Rc::new(done);
        self.work(
            cx,
            move || {
                let installed = CatalogWriter::open(None)
                    .and_then(|w| w.satellites())
                    .unwrap_or_default();
                let country = IptvStore::open(None)
                    .and_then(|s| s.get_text("country", ""))
                    .unwrap_or_default();
                (installed, home_tenths(&country, language))
            },
            move |view, (installed, home), cx| {
                let taken: Vec<i32> = installed.iter().map(|dish| dish.orbital_tenths).collect();
                for id in INPUTS {
                    view.drop_input(id);
                }
                view.satellites.picker = Some(Picker {
                    manual,
                    satellite: offered(satellites::all(), &taken, Some(home)),
                    port: default_port(&installed),
                    west: false,
                    lnb: 0,
                    problem: None,
                    taken,
                    done: done.clone(),
                });
                view.open_dialog(picker_dialog(), cx);
            },
        );
    }

    fn satellite_picker_body(
        &mut self,
        palette: &Palette,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(picker) = &self.satellites.picker else {
            return div().into_any_element();
        };
        let (manual, chosen, port, west, lnb) = (
            picker.manual,
            picker.satellite,
            picker.port,
            picker.west,
            picker.lnb,
        );
        let taken = picker.taken.clone();
        let problem = picker.problem.clone();
        let header = |text: &str| div().text_size(px(14.)).child(text.to_owned());

        let kind = |id: &'static str, text: &str, on: bool, cx: &mut Context<Self>| {
            widgets::checkbox(
                id,
                on,
                text.to_owned(),
                true,
                palette,
                cx,
                move |view, _, _, cx| {
                    if let Some(picker) = &mut view.satellites.picker {
                        picker.manual = id == "picker-by-hand";
                        picker.problem = None;
                    }
                    cx.notify();
                },
            )
        };
        let mut body = div().min_w(px(420.)).flex().flex_col().gap(px(12.)).child(
            div()
                .flex()
                .gap(px(24.))
                .child(kind("picker-from-list", t("From the list"), !manual, cx))
                .child(kind("picker-by-hand", t("By hand"), manual, cx)),
        );

        if !manual {
            let items: Vec<ComboItem> = satellites::all()
                .iter()
                .map(|s| {
                    let text = s.to_string();
                    ComboItem::new(if taken.contains(&s.orbital_tenths) {
                        format!("{text}  ✓")
                    } else {
                        text
                    })
                })
                .collect();
            let combo = widgets::combo(
                self,
                "picker-satellite",
                items,
                Some(chosen),
                360.,
                true,
                palette,
                cx,
                |view, at, _, cx| {
                    if let Some(picker) = &mut view.satellites.picker {
                        picker.satellite = at;
                    }
                    cx.notify();
                },
            );
            body = body.child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(6.))
                    .child(header(t("Satellite")))
                    .child(combo),
            );
        } else {
            let name = self.input(
                INPUTS[0],
                window,
                cx,
                |i| i.with_placeholder(t("Satellite name")),
                |_, _, _, _, _| {},
            );
            let degrees = self.input(
                INPUTS[1],
                window,
                cx,
                |i| i.with_text("0.0").accepting(decimal).max_chars(5),
                |_, _, _, _, _| {},
            );
            let direction = widgets::combo(
                self,
                "picker-direction",
                vec![t("East").into(), t("West").into()],
                Some(usize::from(west)),
                120.,
                true,
                palette,
                cx,
                |view, at, _, cx| {
                    if let Some(picker) = &mut view.satellites.picker {
                        picker.west = at == 1;
                    }
                    cx.notify();
                },
            );
            let lnbs: Vec<ComboItem> = LNBS
                .iter()
                .map(|(name, ..)| ComboItem::new(t_owned(name)))
                .collect();
            let lnb_combo = widgets::combo(
                self,
                "picker-lnb",
                lnbs,
                Some(lnb),
                280.,
                true,
                palette,
                cx,
                |view, at, _, cx| {
                    if let Some(picker) = &mut view.satellites.picker {
                        picker.lnb = at;
                    }
                    cx.notify();
                },
            );
            body = body
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(6.))
                        .child(header(t("Name")))
                        .child(widgets::field(&name, palette, window, cx)),
                )
                .child(
                    div()
                        .flex()
                        .items_end()
                        .gap(px(8.))
                        .child(
                            div()
                                .w(px(160.))
                                .flex()
                                .flex_col()
                                .gap(px(6.))
                                .child(header(t("Position (degrees)")))
                                .child(widgets::field(&degrees, palette, window, cx)),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .gap(px(6.))
                                .child(header(t("Direction")))
                                .child(direction),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(6.))
                        .child(header(t("LNB")))
                        .child(lnb_combo),
                );
            if lnb == CUSTOM_LNB {
                let mut oscillators = div().flex().gap(px(8.));
                for (id, title, value) in [
                    (INPUTS[2], "Low band (MHz)", 9750),
                    (INPUTS[3], "High band (MHz)", 10600),
                    (INPUTS[4], "Switch (MHz)", 11700),
                ] {
                    let number =
                        self.number_box(id, value, 0, 15_000, palette, window, cx, |_, _, _, _| {});
                    oscillators = oscillators.child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(6.))
                            .child(header(t_owned(title).as_str()))
                            .child(number),
                    );
                }
                body = body.child(oscillators);
            }
            body = body.child(widgets::line(
                t("A satellite entered by hand has no transponders yet: add them on the Satellite page, or find them with a blind search."),
                palette,
            ));
        }

        let ports: Vec<ComboItem> = PORT_CHOICES
            .iter()
            .map(|p| ComboItem::new(t_owned(p)))
            .collect();
        let port_combo = widgets::combo(
            self,
            "picker-port",
            ports,
            Some(port),
            180.,
            true,
            palette,
            cx,
            |view, at, _, cx| {
                if let Some(picker) = &mut view.satellites.picker {
                    picker.port = at;
                }
                cx.notify();
            },
        );
        body = body.child(
            div()
                .flex()
                .flex_col()
                .gap(px(6.))
                .child(header(t("DiSEqC switch")))
                .child(port_combo),
        );
        if let Some(problem) = problem {
            body = body.child(
                div()
                    .text_size(px(12.))
                    .text_color(crate::app::ui::critical(palette))
                    .child(problem),
            );
        }
        body.into_any_element()
    }

    /// Add pressed: validates the choice, then passes it on or reports the problem.
    fn satellite_picker_answer(&mut self, cx: &mut Context<Self>) {
        let read = |view: &Self, id: &str| {
            view.existing_input(id)
                .map(|e| e.read(cx).text().to_owned())
                .unwrap_or_default()
        };
        let name = read(self, INPUTS[0]).trim().to_owned();
        let degrees = read(self, INPUTS[1]);
        let oscillator = |view: &Self, id: &str, fallback: u32| {
            view.existing_input(id).map_or(fallback, |e| {
                e.read(cx).text().trim().parse::<u32>().unwrap_or(0)
            })
        };
        let (low_typed, high_typed, switch_typed) = (
            oscillator(self, INPUTS[2], 9750),
            oscillator(self, INPUTS[3], 10600),
            oscillator(self, INPUTS[4], 11700),
        );
        let Some(picker) = &mut self.satellites.picker else {
            return;
        };
        let mut chosen: Option<CatalogSatellite> = None;
        let mut refusal: Option<String> = None;
        if !picker.manual {
            match satellites::all().get(picker.satellite) {
                Some(entry) => chosen = Some(entry.clone()),
                None => refusal = Some(t("Choose a satellite.").to_owned()),
            }
        } else {
            let at = tenths(&degrees, picker.west);
            let (_, mut low, mut high, mut switch) = LNBS[picker.lnb.min(CUSTOM_LNB)];
            if picker.lnb == CUSTOM_LNB {
                (low, high, switch) = (low_typed, high_typed, switch_typed);
            }
            if name.is_empty() {
                refusal = Some(t("Give the satellite a name.").to_owned());
            } else if low == 0 {
                refusal = Some(t("The LNB needs a low band oscillator.").to_owned());
            } else {
                chosen = Some(CatalogSatellite {
                    name,
                    orbital_tenths: at,
                    lnb_low_mhz: low,
                    lnb_high_mhz: high,
                    lnb_switch_mhz: if high == 0 { 0 } else { switch },
                    transponders: Vec::new(),
                });
            }
        }
        if let Some(entry) = &chosen {
            if refusal.is_none() && picker.taken.contains(&entry.orbital_tenths) {
                refusal = Some(f(
                    "A satellite at {0} is already added.",
                    &[&entry.position()],
                ));
            }
        }
        match (refusal, chosen) {
            (None, Some(entry)) => {
                let port = picker.port as u32;
                let done = picker.done.clone();
                self.satellites.picker = None;
                done(self, entry, port, cx);
            }
            (refusal, _) => {
                picker.problem = refusal;
                self.open_dialog(picker_dialog(), cx);
            }
        }
    }
}

fn picker_dialog() -> Dialog {
    let content: DialogContent = Rc::new(
        |view: &mut SettingsView,
         palette: &Palette,
         window: &mut Window,
         cx: &mut Context<SettingsView>| { view.satellite_picker_body(palette, window, cx) },
    );
    Dialog {
        title: t("Add a satellite").to_owned(),
        body: DialogBody::Custom(content),
        primary: Some(t("Add").to_owned()),
        secondary: None,
        close: Some(t("Cancel").to_owned()),
        default: DialogButton::Primary,
        primary_enabled: true,
        width: 480.,
        answer: Rc::new(|view, button, _, cx| {
            if button == DialogButton::Primary {
                view.satellite_picker_answer(cx);
            } else {
                view.satellites.picker = None;
            }
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dish(port: u32, low: u32, high: u32, switch: u32) -> Satellite {
        Satellite {
            id: 1,
            name: String::new(),
            orbital_tenths: 0,
            diseqc_port: port,
            lnb_low_mhz: low,
            lnb_high_mhz: high,
            lnb_switch_mhz: switch,
            diseqc_uncommitted: 0,
            tone_burst: 0,
            diseqc_repeat: 0,
            tone_mode: 0,
            lnb_power: 1,
            tkgs_mode: Default::default(),
            selected_tkgs_list: 0,
        }
    }

    #[test]
    fn lnb_kinds() {
        assert_eq!(lnb_kind(&dish(0, 9750, 10600, 11700)), 0);
        assert_eq!(lnb_kind(&dish(0, 10600, 0, 5)), 2);
        assert_eq!(lnb_kind(&dish(0, 9750, 10600, 11800)), CUSTOM_LNB);
        assert_eq!(lnb_kind(&dish(0, 5150, 0, 0)), CUSTOM_LNB);
    }

    #[test]
    fn ports_offered() {
        assert_eq!(default_port(&[]), 0);
        assert_eq!(default_port(&[dish(0, 1, 0, 0)]), 2);
        assert_eq!(default_port(&[dish(2, 1, 0, 0)]), 3);
        assert_eq!(default_port(&[dish(4, 1, 0, 0)]), 4);
    }

    #[test]
    fn offered_passes_over_what_is_added() {
        let all = satellites::all();
        let turksat = all
            .iter()
            .position(|s| s.orbital_tenths == TURKSAT_ORBITAL_TENTHS)
            .unwrap();
        assert_eq!(offered(all, &[], Some(TURKSAT_ORBITAL_TENTHS)), turksat);
        let next = offered(all, &[TURKSAT_ORBITAL_TENTHS], Some(TURKSAT_ORBITAL_TENTHS));
        assert_ne!(all[next].orbital_tenths, TURKSAT_ORBITAL_TENTHS);
    }

    #[test]
    fn positions_typed() {
        assert_eq!(tenths("42", false), 420);
        assert_eq!(tenths("0,8", true), -8);
        assert_eq!(tenths("19.2", false), 192);
        assert_eq!(tenths("x", false), 0);
        assert_eq!(home_tenths("", 2), 192);
        assert_eq!(home_tenths("GB", 0), 282);
    }
}
