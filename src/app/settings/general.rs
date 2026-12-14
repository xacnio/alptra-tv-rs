//! General page extras beyond stored rows: the app lock card, the usage choice and re-entry into setup.

use std::rc::Rc;

use alptra_engine::iptv::store::{IptvKeys, IptvStore};
use gpui::{div, prelude::*, px, AnyElement, Context, FontWeight, Window};

use super::app_lock;
use super::widgets::{self, DialogButton};
use super::{Dialog, DialogBody, SettingsEvent, SettingsView, Usage};
use crate::app::ui::icon;
use crate::i18n::t;
use crate::theme::Palette;

#[derive(Default)]
pub struct GeneralState {
    /// Whether a password is set, read off the UI thread; None until read.
    pub lock: Option<bool>,
    pub hello: bool,
    pub lock_error: Option<&'static str>,
    pub lock_saving: bool,
}

const LOCK_INPUTS: [&str; 3] = ["lock-current", "lock-new", "lock-confirm"];

impl SettingsView {
    pub(super) fn enter_general(&mut self, cx: &mut Context<Self>) {
        self.enter_generic(cx);
        self.read_lock(cx);
    }

    fn read_lock(&mut self, cx: &mut Context<Self>) {
        self.work(
            cx,
            || (app_lock::is_configured(), app_lock::windows_hello_enabled()),
            |view, (configured, hello), cx| {
                view.general.lock = Some(configured);
                view.general.hello = hello;
                cx.notify();
            },
        );
    }

    pub(super) fn render_general(&mut self, palette: &Palette, _: &mut Window, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let hidden = self.peek.is_some();
        let mut out = vec![self.lock_card(palette, cx)];
        out.push(self.usage_cards(palette, cx));
        out.push(widgets::group(
            None,
            None,
            vec![widgets::item(
                widgets::label(t("Setup wizard"), t("The first steps again: what is watched, the dish and its channels, the playlists."), palette),
                widgets::button("setup-wizard", t("Open..."), true, palette, cx, |_, _, cx| cx.emit(SettingsEvent::SetupRequested)),
            )
            .into_any_element()],
            palette,
        ));
        if hidden {
            out = out.into_iter().map(|e| div().opacity(0.).child(e).into_any_element()).collect();
        }
        out
    }

    fn lock_card(&mut self, palette: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let configured = self.general.lock.unwrap_or(false);
        let mut actions = div().flex().gap(px(8.)).child(widgets::button(
            "lock-password",
            if configured { t("Change password") } else { t("Set password") },
            self.general.lock.is_some(),
            palette,
            cx,
            move |view, _, cx| view.edit_password(configured, cx),
        ));
        if configured {
            actions = actions.child(widgets::button("lock-off", t("Turn off lock"), true, palette, cx, |view, _, cx| {
                view.work(cx, app_lock::disable, |view, _, cx| view.read_lock(cx));
            }));
        }
        let body = widgets::item(
            widgets::label(
                t("Password"),
                if configured {
                    t("A password is required before Alptra TV can be used after it opens.")
                } else {
                    t("Require a password before Alptra TV can be used after it opens.")
                },
                palette,
            ),
            actions,
        );
        let mut rows = vec![body.into_any_element()];
        if configured {
            let hello = self.general.hello;
            rows.push(
                widgets::item(
                    widgets::label(t("Use Windows Hello"), "", palette),
                    div()
                        .id("lock-hello")
                        .flex()
                        .items_center()
                        .gap(px(12.))
                        .cursor_pointer()
                        .child(div().text_size(px(12.5)).text_color(palette.text_secondary).child(if hello {
                            t("Enabled")
                        } else {
                            t("Disabled")
                        }))
                        .child(widgets::switch(hello, true, palette))
                        .on_click(cx.listener(move |view, _, _, cx| {
                            view.general.hello = !hello;
                            cx.notify();
                            view.work(cx, move || app_lock::set_windows_hello(!hello), |view, saved, cx| {
                                if !saved {
                                    view.general.hello = false;
                                }
                                cx.notify();
                            });
                        })),
                )
                .into_any_element(),
            );
        }
        widgets::group(Some(t("Application lock").into()), None, rows, palette)
    }

    fn edit_password(&mut self, changing: bool, cx: &mut Context<Self>) {
        for id in LOCK_INPUTS {
            self.drop_input(id);
        }
        self.general.lock_error = None;
        self.general.lock_saving = false;
        let dialog = self.password_dialog(changing);
        self.open_dialog(dialog, cx);
    }

    fn password_dialog(&self, changing: bool) -> Dialog {
        let content: super::DialogContent = Rc::new(move |view: &mut SettingsView, palette: &Palette, window: &mut Window, cx: &mut Context<SettingsView>| {
            let mut body = div().flex().flex_col().gap(px(10.)).child(div().text_size(px(14.)).child(t(
                "Use at least 4 characters. The password is stored only as a protected verifier on this Windows account.",
            )));
            let fields: Vec<(&str, &str)> = if changing {
                vec![(LOCK_INPUTS[0], t("Current password")), (LOCK_INPUTS[1], t("New password")), (LOCK_INPUTS[2], t("Confirm password"))]
            } else {
                vec![(LOCK_INPUTS[1], t("New password")), (LOCK_INPUTS[2], t("Confirm password"))]
            };
            for (id, header) in fields {
                let input = view.input(id, window, cx, |input| input.masked(), |_, _, _, _, _| {});
                body = body.child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(6.))
                        .child(div().text_size(px(14.)).child(header))
                        .child(widgets::field(&input, palette, window, cx)),
                );
            }
            if let Some(error) = view.general.lock_error {
                body = body.child(div().text_size(px(14.)).text_color(crate::app::ui::critical(palette)).child(error));
            }
            body.into_any_element()
        });
        Dialog {
            title: if changing { t("Change application password") } else { t("Set application password") }.to_owned(),
            body: DialogBody::Custom(content),
            primary: Some(t("Save").to_owned()),
            secondary: None,
            close: Some(t("Cancel").to_owned()),
            default: DialogButton::Primary,
            primary_enabled: !self.general.lock_saving,
            width: 440.,
            answer: Rc::new(move |view, button, _, cx| {
                if button == DialogButton::Primary {
                    view.save_password(changing, cx);
                }
            }),
        }
    }

    fn save_password(&mut self, changing: bool, cx: &mut Context<Self>) {
        let read = |view: &Self, id: &str| view.existing_input(id).map(|e| e.read(cx).text().to_owned()).unwrap_or_default();
        let current = read(self, LOCK_INPUTS[0]);
        let password = read(self, LOCK_INPUTS[1]);
        let confirmation = read(self, LOCK_INPUTS[2]);
        if password.chars().count() < 4 || password != confirmation {
            self.general.lock_error =
                Some(if password.chars().count() < 4 { t("Use at least 4 characters.") } else { t("The passwords do not match.") });
            let dialog = self.password_dialog(changing);
            self.open_dialog(dialog, cx);
            return;
        }
        self.general.lock_saving = true;
        self.general.lock_error = None;
        let dialog = self.password_dialog(changing);
        self.open_dialog(dialog, cx);
        self.work(
            cx,
            move || {
                if changing && !app_lock::verify(&current) {
                    return Err(t("The current password is not correct."));
                }
                if app_lock::set_password(&password) { Ok(()) } else { Err(t("The password could not be saved.")) }
            },
            move |view, saved, cx| {
                view.general.lock_saving = false;
                match saved {
                    Ok(()) => {
                        view.dialog = None;
                        for id in LOCK_INPUTS {
                            view.drop_input(id);
                        }
                        view.read_lock(cx);
                    }
                    Err(error) => {
                        view.general.lock_error = Some(error);
                        let dialog = view.password_dialog(changing);
                        view.open_dialog(dialog, cx);
                    }
                }
                cx.notify();
            },
        );
    }

    /// The same three-card choice as on first start.
    fn usage_cards(&mut self, palette: &Palette, cx: &mut Context<Self>) -> AnyElement {
        const CHOICES: [(Usage, &str, &str, &str); 3] = [
            (
                Usage::SATELLITE,
                "satellite-dish",
                "Satellite",
                "From the dish, through the USB satellite receiver. The channels come from the operator's list or a search.",
            ),
            (Usage::INTERNET, "globe", "Internet (IPTV)", "From M3U playlists or an Xtream Codes account. No dish and no receiver needed."),
            (
                Usage::BOTH,
                "shuffle",
                "Satellite and internet",
                "Both lists, and a mixed one that goes over the internet when the dish cannot give a channel.",
            ),
        ];
        let mut cards = div().w_full().pt(px(4.)).pb(px(18.)).flex().gap(px(12.));
        for (index, (usage, name, title, text)) in CHOICES.into_iter().enumerate() {
            let chosen = self.usage == usage;
            cards = cards.child(
                widgets::tile(("usage-card", index), chosen, palette)
                    .flex_1()
                    .min_w_0()
                    .p(px(16.))
                    .flex()
                    .flex_col()
                    .gap(px(6.))
                    .child(
                        div()
                            .mb(px(4.))
                            .flex()
                            .items_center()
                            .justify_between()
                            .child(icon(name, 22.).text_color(if chosen { palette.sky } else { palette.text_secondary }))
                            .when(chosen, |s| s.child(icon("circle-check", 16.).text_color(palette.sky))),
                    )
                    .child(div().text_size(px(14.5)).font_weight(FontWeight::BOLD).child(t(title)))
                    .child(widgets::line(t(text), palette))
                    .on_click(cx.listener(move |view, _, _, cx| {
                        if view.usage == usage {
                            return;
                        }
                        view.usage = usage;
                        view.write(move || IptvStore::open(None)?.set_int(IptvKeys::USAGE, usage.0), "keeping the usage");
                        cx.emit(SettingsEvent::UsageChanged(usage));
                        cx.notify();
                    })),
            );
        }
        let rows = vec![div()
            .pt(px(14.))
            .flex()
            .flex_col()
            .gap(px(12.))
            .child(widgets::line(t("What is not used stays out of the channel list, the menus and these settings."), palette))
            .child(cards)
            .into_any_element()];
        widgets::group(Some(t("What is watched").into()), None, rows, palette)
    }
}
