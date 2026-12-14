//! SAT>IP servers at the top of the Network receivers page: try-first switch, order, per-server editor and
//! network discovery.

use std::collections::BTreeMap;
use std::rc::Rc;

use alptra_engine::share::sat_ip_discovery::{self, SatIpDevice};
use alptra_engine::share::sat_ip_receivers::{sat_ip_store_file, SatIpProfile, SatIpStore};
use gpui::{div, prelude::*, px, AnyElement, Context, SharedString, Window};

use super::widgets::{self, DialogButton};
use super::{Dialog, DialogBody, SettingsView};
use crate::app::AlptraApp;
use crate::i18n::t;
use crate::theme::Palette;

const DELIVERIES: [&str; 3] = ["auto", "dvbs2", "dvbs"];
const EDIT_INPUTS: [&str; 4] = ["satip-name", "satip-host", "satip-port", "satip-map"];

#[derive(Default)]
pub struct SatIpState {
    /// Profiles and the "first" switch as read; None until read.
    loaded: Option<(Vec<SatIpProfile>, bool)>,
    searching: bool,
    found: Option<Vec<SatIpDevice>>,
    edit: Option<SatIpEdit>,
}

struct SatIpEdit {
    profile: SatIpProfile,
    delivery: usize,
    error: bool,
}

impl AlptraApp {
    /// The window uses changed servers for the next channel it opens.
    pub(in crate::app) fn sharing_sat_ip_changed(&mut self, _: &mut Context<Self>) {
        self.sat_ip_servers_changed();
    }
}

/// A delivery system as shown to the user.
fn delivery_name(delivery: &str) -> String {
    match delivery {
        "dvbs2" => "DVB-S2".to_owned(),
        "dvbs" => "DVB-S".to_owned(),
        _ => t("Automatic (DVB-S2, then DVB-S)").to_owned(),
    }
}

/// Parses "420=1, 192=2" (orbital tenths to server inputs); None if empty or any pair is malformed or repeated.
pub fn parse_sources(text: &str) -> Option<BTreeMap<i32, i32>> {
    let mut sources = BTreeMap::new();
    for item in text.split(',') {
        let pair: Vec<&str> = item.trim().split('=').collect();
        let [orbital, input] = pair.as_slice() else { return None };
        let orbital: i32 = orbital.trim().parse().ok()?;
        let input: i32 = input.trim().parse().ok()?;
        if sources.insert(orbital, input).is_some() {
            return None;
        }
    }
    (!sources.is_empty()).then_some(sources)
}

/// The mapping as the editor shows it.
pub fn format_sources(sources: &BTreeMap<i32, i32>) -> String {
    sources.iter().map(|(k, v)| format!("{k}={v}")).collect::<Vec<_>>().join(", ")
}

/// A new random id: 32 hex digits, or 36 with hyphens.
pub(super) fn new_guid(hyphens: bool) -> String {
    let mut bytes = alptra_engine::sync::google_oauth::random_bytes(16).unwrap_or_else(|_| {
        let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_nanos();
        nanos.to_le_bytes().to_vec()
    });
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    let hex: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
    if !hyphens {
        return hex;
    }
    format!("{}-{}-{}-{}-{}", &hex[..8], &hex[8..12], &hex[12..16], &hex[16..20], &hex[20..])
}

impl SettingsView {
    pub(super) fn enter_sat_ip(&mut self, cx: &mut Context<Self>) {
        self.work(
            cx,
            || {
                let store = SatIpStore::new(sat_ip_store_file());
                if let Err(e) = store.load() {
                    log::info!("SAT>IP settings could not be read: {e}");
                }
                (store.profiles().as_ref().clone(), store.preferred())
            },
            |view, loaded, cx| {
                view.sharing.satip.loaded = Some(loaded);
                cx.notify();
            },
        );
    }

    /// Writes a validated list on the store thread.
    fn save_sat_ip(&mut self, profiles: Vec<SatIpProfile>, preferred: bool, cx: &mut Context<Self>) -> bool {
        if let Err(e) = SatIpStore::validate(&profiles) {
            log::info!("SAT>IP settings not saved: {e}");
            return false;
        }
        self.sharing.satip.loaded = Some((profiles.clone(), preferred));
        self.write(move || SatIpStore::new(sat_ip_store_file()).save(&profiles, preferred), "saving the SAT>IP servers");
        self.tell_host(cx, |app, cx| app.sharing_sat_ip_changed(cx));
        cx.notify();
        true
    }

    pub(super) fn render_sat_ip(&mut self, palette: &Palette, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let mut out = widgets::Cards::new(palette);
        out.heading("SAT>IP");
        let Some((profiles, preferred)) = self.sharing.satip.loaded.clone() else {
            return out.finish();
        };
        let first = {
            let profiles = profiles.clone();
            widgets::toggle("satip-first", preferred, true, palette, cx, move |view, on, _, cx| {
                view.save_sat_ip(profiles.clone(), on, cx);
            })
        };
        out.row(
            widgets::entry(
                widgets::label(
                    t("SAT>IP first"),
                    t("Off: USB, Alptra receivers, SAT>IP, then the channel's internet backup. On: SAT>IP is tried first. A working receiver stays on until a channel change or failure."),
                    palette,
                ),
                first,
                palette,
            )
            .into_any_element(),
        );
        out.row(
            div()
                .py(px(12.))
                .child(widgets::line(t("SAT>IP uses saved satellite channels. Server inputs are mapped separately from local LNB and DiSEqC settings. Encrypted channels need a server that can descramble them."), palette)),
        );

        let count = profiles.len();
        for (index, profile) in profiles.iter().enumerate() {
            let id = profile.id.clone();
            let toggle = {
                let (list, id) = (profiles.clone(), id.clone());
                widgets::toggle(SharedString::from(format!("satip-on-{index}")), profile.enabled, true, palette, cx, move |view, on, _, cx| {
                    let list = list.iter().map(|p| if p.id == id { SatIpProfile { enabled: on, ..p.clone() } } else { p.clone() }).collect();
                    view.save_sat_ip(list, preferred, cx);
                })
            };
            let mover = |delta: i32, glyph: &'static str, tip: &'static str, enabled: bool, cx: &mut Context<Self>| {
                let id = id.clone();
                widgets::icon_button(SharedString::from(format!("satip-move-{index}-{delta}")), glyph, t(tip), enabled, palette, cx, move |view, _, cx| {
                    view.move_sat_ip(&id, delta, cx)
                })
            };
            let up = mover(-1, "chevron-up", "Move up", index > 0, cx);
            let down = mover(1, "chevron-down", "Move down", index + 1 < count, cx);
            let edit = {
                let profile = profile.clone();
                widgets::button(SharedString::from(format!("satip-edit-{index}")), t("Edit..."), true, palette, cx, move |view, window, cx| {
                    view.edit_sat_ip(profile.clone(), window, cx)
                })
            };
            let forget = {
                let (list, id) = (profiles.clone(), id.clone());
                widgets::button(SharedString::from(format!("satip-forget-{index}")), t("Forget"), true, palette, cx, move |view, _, cx| {
                    let list = list.iter().filter(|p| p.id != id).cloned().collect();
                    view.save_sat_ip(list, preferred, cx);
                })
            };
            let side = div().flex().items_center().gap(px(8.)).child(toggle).child(up).child(down).child(edit).child(forget);
            let line = format!("{}:{}  ·  {}", profile.host, profile.port, delivery_name(&profile.delivery));
            out.row(widgets::entry(widgets::label(format!("{}. {}", index + 1, profile.name), line, palette), side, palette).into_any_element());
        }

        out.row(
            widgets::entry(
                widgets::label(t("Add SAT>IP server"), "RTSP / RTP", palette),
                widgets::button("satip-add", t("Add..."), true, palette, cx, |view, window, cx| {
                    let profile = SatIpProfile {
                        id: new_guid(false),
                        name: "SAT>IP".into(),
                        host: String::new(),
                        port: 554,
                        enabled: true,
                        sources: BTreeMap::new(),
                        delivery: "auto".into(),
                    };
                    view.edit_sat_ip(profile, window, cx)
                }),
                palette,
            )
            .into_any_element(),
        );
        let searching = self.sharing.satip.searching;
        out.row(
            widgets::entry(
                widgets::label(t("Find SAT>IP servers"), "SSDP", palette),
                widgets::button(
                    "satip-search",
                    if searching { t("Searching...") } else { t("Find SAT>IP servers") },
                    !searching,
                    palette,
                    cx,
                    |view, _, cx| view.discover_sat_ip(cx),
                ),
                palette,
            )
            .into_any_element(),
        );
        for (index, device) in self.sharing.satip.found.clone().unwrap_or_default().into_iter().enumerate() {
            let line = format!("{}:{} | {}", device.host, device.port, device.capabilities);
            let existing = profiles.iter().find(|p| p.host == device.host && p.port == device.port).cloned();
            let name = device.name.clone();
            out.row(
                widgets::entry(
                    widgets::label(name, line, palette),
                    widgets::button(SharedString::from(format!("satip-found-{index}")), t("Add..."), true, palette, cx, move |view, window, cx| {
                        let profile = existing.clone().unwrap_or_else(|| SatIpProfile {
                            id: new_guid(false),
                            name: device.name.clone(),
                            host: device.host.clone(),
                            port: device.port,
                            enabled: true,
                            sources: BTreeMap::new(),
                            delivery: "auto".into(),
                        });
                        view.edit_sat_ip(profile, window, cx)
                    }),
                    palette,
                )
                .into_any_element(),
            );
        }
        if self.sharing.satip.found.as_ref().is_some_and(Vec::is_empty) {
            out.push(div().text_size(px(14.)).child(t("No receiver answered.")).into_any_element());
        }
        out.finish()
    }

    fn move_sat_ip(&mut self, id: &str, delta: i32, cx: &mut Context<Self>) {
        let Some((mut list, preferred)) = self.sharing.satip.loaded.clone() else { return };
        let Some(at) = list.iter().position(|p| p.id == id) else { return };
        let next = at as i64 + i64::from(delta);
        if next < 0 || next >= list.len() as i64 {
            return;
        }
        list.swap(at, next as usize);
        self.save_sat_ip(list, preferred, cx);
    }

    fn discover_sat_ip(&mut self, cx: &mut Context<Self>) {
        if self.sharing.satip.searching {
            return;
        }
        self.sharing.satip.searching = true;
        cx.notify();
        self.work(
            cx,
            || sat_ip_discovery::discover(None),
            |view, found, cx| {
                view.sharing.satip.found = Some(found);
                view.sharing.satip.searching = false;
                cx.notify();
            },
        );
    }

    fn edit_sat_ip(&mut self, profile: SatIpProfile, window: &mut Window, cx: &mut Context<Self>) {
        if self.dialog.is_some() {
            return;
        }
        for id in EDIT_INPUTS {
            self.drop_input(id);
        }
        let texts = [profile.name.clone(), profile.host.clone(), profile.port.to_string(), format_sources(&profile.sources)];
        for (id, text) in EDIT_INPUTS.into_iter().zip(texts) {
            self.input(id, window, cx, move |input| input.with_text(text), |_, _, _, _, _| {});
        }
        let delivery = DELIVERIES.iter().position(|d| *d == profile.delivery).unwrap_or(0);
        self.sharing.satip.edit = Some(SatIpEdit { profile, delivery, error: false });
        let dialog = self.sat_ip_dialog();
        self.open_dialog(dialog, cx);
    }

    fn sat_ip_dialog(&self) -> Dialog {
        let content: super::DialogContent = Rc::new(|view: &mut SettingsView, palette: &Palette, window: &mut Window, cx: &mut Context<SettingsView>| {
            let headers = [t("Name"), t("Host"), t("Port"), t("Satellite to server input")];
            let mut body = div().flex().flex_col().gap(px(10.));
            for (id, header) in EDIT_INPUTS.into_iter().zip(headers) {
                let input = view.input(id, window, cx, |input| input, |_, _, _, _, _| {});
                body = body.child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(6.))
                        .child(div().text_size(px(14.)).child(header))
                        .child(widgets::field(&input, palette, window, cx)),
                );
            }
            body = body.child(div().text_size(px(14.)).child(t(
                "Orbital tenths = server input. Example: 420=1, 192=2. East is positive, west is negative. Use the server's input configuration, independently of local DiSEqC ports.",
            )));
            let chosen = view.sharing.satip.edit.as_ref().map_or(0, |edit| edit.delivery);
            let mut choices = div().flex().gap(px(8.));
            for (index, delivery) in DELIVERIES.into_iter().enumerate() {
                let text = delivery_name(delivery);
                let choose = move |view: &mut SettingsView, _: &mut Window, cx: &mut Context<SettingsView>| {
                    if let Some(edit) = view.sharing.satip.edit.as_mut() {
                        edit.delivery = index;
                    }
                    cx.notify();
                };
                let id = SharedString::from(format!("satip-delivery-{index}"));
                choices = choices.child(if index == chosen {
                    widgets::accent_button(id, text, true, palette, cx, choose)
                } else {
                    widgets::button(id, text, true, palette, cx, choose)
                });
            }
            body = body.child(
                div().flex().flex_col().gap(px(6.)).child(div().text_size(px(14.)).child("DVB-S / DVB-S2")).child(choices),
            );
            if view.sharing.satip.edit.as_ref().is_some_and(|edit| edit.error) {
                body = body.child(
                    div()
                        .text_size(px(14.))
                        .text_color(crate::app::ui::critical(palette))
                        .child(t("Check the address, port and satellite input mapping.")),
                );
            }
            body.into_any_element()
        });
        Dialog {
            title: "SAT>IP".to_owned(),
            body: DialogBody::Custom(content),
            primary: Some(t("Save").to_owned()),
            secondary: None,
            close: Some(t("Cancel").to_owned()),
            default: DialogButton::Primary,
            primary_enabled: true,
            width: 460.,
            answer: Rc::new(|view, button, _, cx| {
                if button == DialogButton::Primary {
                    view.save_sat_ip_edit(cx);
                } else {
                    view.sharing.satip.edit = None;
                }
            }),
        }
    }

    fn save_sat_ip_edit(&mut self, cx: &mut Context<Self>) {
        let read = |view: &Self, id: &str| view.existing_input(id).map(|e| e.read(cx).text().to_owned()).unwrap_or_default();
        let [name, host, port, mapping] = EDIT_INPUTS.map(|id| read(self, id));
        let Some(edit) = self.sharing.satip.edit.as_ref() else { return };
        let Some((mut list, preferred)) = self.sharing.satip.loaded.clone() else { return };
        let changed = match (parse_sources(&mapping), port.trim().parse::<i32>()) {
            (Some(sources), Ok(port)) => Some(SatIpProfile {
                name: name.trim().to_owned(),
                host: host.trim().to_owned(),
                port,
                sources,
                delivery: DELIVERIES[edit.delivery].to_owned(),
                ..edit.profile.clone()
            }),
            _ => None,
        };
        let saved = changed.is_some_and(|changed| {
            match list.iter().position(|p| p.id == changed.id) {
                Some(at) => list[at] = changed,
                None => list.push(changed),
            }
            self.save_sat_ip(list, preferred, cx)
        });
        if saved {
            self.sharing.satip.edit = None;
            return;
        }
        // The dialog stays open with the error below it.
        if let Some(edit) = self.sharing.satip.edit.as_mut() {
            edit.error = true;
        }
        let dialog = self.sat_ip_dialog();
        self.open_dialog(dialog, cx);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sat_ip_mapping_parses_as_the_editor_takes_it() {
        let sources = parse_sources(" 420=1, 192 = 2,-50=3").unwrap();
        assert_eq!(sources, BTreeMap::from([(420, 1), (192, 2), (-50, 3)]));
        assert_eq!(format_sources(&sources), "-50=3, 192=2, 420=1");
        assert_eq!(parse_sources(""), None);
        assert_eq!(parse_sources("420=1,"), None);
        assert_eq!(parse_sources("420=1, 420=2"), None);
        assert_eq!(parse_sources("420"), None);
        assert_eq!(parse_sources("420=1=2"), None);
        assert_eq!(parse_sources("east=1"), None);
    }

    #[test]
    fn sat_ip_guids_have_the_two_forms() {
        let plain = new_guid(false);
        assert_eq!(plain.len(), 32);
        assert!(plain.chars().all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase()));
        let dashed = new_guid(true);
        assert_eq!(dashed.len(), 36);
        assert_eq!(dashed.matches('-').count(), 4);
        assert_eq!(&dashed[14..15], "4");
    }
}
