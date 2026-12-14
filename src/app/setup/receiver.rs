//! The receiver step: whether the USB receiver is plugged in with its driver (polled every two seconds while
//! shown), and the supported receivers, shown regardless.

use std::time::Duration;

use alptra_engine::daemon::receiver::{self, ReceiverProfile, ReceiverState, ReceiverStatus};
use gpui::{div, prelude::*, px, AnyElement, Context, Div};

use super::super::tv;
use super::super::ui::{self, icon};
use super::logic::Step;
use super::widgets::{self, act, button, Kind};
use super::{page, AlptraApp};
use crate::i18n::t;
use crate::theme::Palette;

const POLL_EVERY: Duration = Duration::from_secs(2);

fn same(a: &ReceiverStatus, b: &ReceiverStatus) -> bool {
    a.state == b.state && a.devices == b.devices && a.device_name == b.device_name && a.driver == b.driver
}

/// The daemon's hardware profiles.
pub(super) fn supported_card(palette: &Palette) -> Div {
    widgets::panel(palette)
        .flex()
        .flex_col()
        .gap(px(10.))
        .px(px(18.))
        .py(px(16.))
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(10.))
                .child(icon("hard-drive", 16.).text_color(palette.sky))
                .child(widgets::strong(t("Supported USB receivers"))),
        )
        .child(widgets::small(t("Satellite reception currently works with the receiver hardware listed below."), palette))
        .child(div().flex().flex_wrap().gap(px(8.)).children(ReceiverProfile::SUPPORTED.iter().map(|profile| {
            div()
                .flex()
                .flex_col()
                .gap(px(2.))
                .px(px(12.))
                .py(px(8.))
                .rounded(px(ui::RADIUS_ROW))
                .bg(palette.well)
                .border_1()
                .border_color(super::super::glass::hairline(palette))
                .child(div().text_size(px(13.)).font_weight(gpui::FontWeight::SEMIBOLD).child(profile.name))
                .child(ui::tabular(widgets::small(format!("USB {}", profile.usb_id()), palette)))
        })))
}

impl AlptraApp {
    /// Polls the receiver now and again every two seconds while the step is shown.
    pub(super) fn poll_receiver(&mut self, cx: &mut Context<Self>) {
        let Some(setup) = self.setup.as_mut() else { return };
        setup.receiver_polls += 1;
        let poll = setup.receiver_polls;
        self.probe_receiver(cx);
        tv::after(cx, POLL_EVERY, move |app, cx| {
            let current = app.setup.as_ref().is_some_and(|s| s.step == Step::Receiver && s.receiver_polls == poll);
            if current {
                app.poll_receiver(cx);
            }
        });
    }

    /// Installs the driver from the step as the receiver page does; the step then polls the receiver again.
    fn install_driver_from_setup(&mut self, profile: ReceiverProfile, cx: &mut Context<Self>) {
        let Some(setup) = self.setup.as_mut() else { return };
        if setup.installing {
            return;
        }
        setup.installing = true;
        setup.busy = true;
        setup.install_said = None;
        cx.notify();
        tv::work(
            cx,
            move || super::super::settings::install_driver(&profile),
            |app, result, cx| {
                let said = match result {
                    Ok(Some(0)) => None,
                    Ok(Some(code)) => Some(crate::i18n::f("The driver could not be installed (code {0}). It can be tried again.", &[&code])),
                    Ok(None) => None,
                    Err(why) => Some(why),
                };
                if let Some(setup) = app.setup.as_mut() {
                    setup.installing = false;
                    setup.busy = false;
                    setup.install_said = said;
                }
                // Plug and Play takes a moment to create the new device node.
                tv::after(cx, Duration::from_millis(1500), |app, cx| app.probe_receiver(cx));
                cx.notify();
            },
        );
    }

    fn probe_receiver(&mut self, cx: &mut Context<Self>) {
        tv::work(cx, receiver::probe, |app, now, cx| {
            let Some(setup) = app.setup.as_mut() else { return };
            let before = setup.receiver.as_ref().map(|s| s.state);
            let became_ready = now.state == ReceiverState::Ready && before != Some(ReceiverState::Ready);
            if setup.receiver.as_ref().is_none_or(|old| !same(old, &now)) {
                if before.is_some_and(|b| b != now.state) {
                    log::info!(
                        "receiver: {:?} ({} node, driver {})",
                        now.state,
                        now.devices,
                        now.driver.as_deref().unwrap_or("none")
                    );
                }
                setup.receiver = Some(now);
                cx.notify();
            }
            if became_ready {
                app.on_receiver_ready(cx);
            }
        });
    }

    pub(super) fn receiver_page(&mut self, palette: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let status = self.setup.as_ref().and_then(|s| s.receiver.clone());
        let mut body = div().flex().flex_col().gap(px(8.));
        if let Some(status) = status {
            body = body.child(supported_card(palette)).child(self.status_card(&status, palette, cx));
            if status.state == ReceiverState::DriverRequired {
                body = body.child(widgets::small(
                    t(crate::app::settings::INSTALL_NOTE),
                    palette,
                ));
            }
            if let Some(said) = self.setup.as_ref().and_then(|s| s.install_said.clone()) {
                body = body.child(widgets::small(said, palette).text_color(ui::caution(palette)));
            }
        }
        body = body.child(widgets::note(
            t("Without the receiver the setup can go on; the dish is set up now and the channels are found once it is plugged in."),
            palette,
        ));
        page(
            "hard-drive",
            "The receiver",
            "The USB satellite receiver, and the driver Windows reaches it through.",
            body.into_any_element(),
            palette,
        )
    }

    fn status_card(&mut self, status: &ReceiverStatus, palette: &Palette, cx: &mut Context<Self>) -> Div {
        let (glyph, colour, title, text) = match status.state {
            ReceiverState::Ready => {
                ("check", ui::success(palette), "Receiver ready", "The USB receiver is plugged in and its driver is there.")
            }
            ReceiverState::DriverRequired => (
                "warning",
                ui::caution(palette),
                "Driver required",
                crate::app::settings::DRIVER_MISSING,
            ),
            ReceiverState::NotFound => (
                "x",
                ui::critical(palette),
                "Receiver not found",
                "No USB satellite receiver is plugged into this computer.",
            ),
        };
        let node = match status.device_name.as_deref().filter(|n| !n.is_empty()) {
            Some(node) => format!("{}  ·  {node}", status.profile.name),
            None => status.profile.name.to_owned(),
        };
        let usb = match status.driver.as_deref().filter(|d| !d.is_empty()) {
            Some(driver) => format!("USB {}  ·  {driver}", status.profile.usb_id()),
            None => format!("USB {}", status.profile.usb_id()),
        };
        let action = match status.state {
            ReceiverState::DriverRequired => {
                let installing = self.setup.as_ref().is_some_and(|s| s.installing);
                let label = if installing { t("Installing the driver...") } else { t("Install the driver") };
                let profile = status.profile;
                Some(button("setup-driver", label, Kind::Accent, !installing, palette, cx, act(move |app, cx| {
                    app.install_driver_from_setup(profile, cx)
                })))
            }
            ReceiverState::NotFound => {
                Some(button("setup-look-again", t("Look again"), Kind::Plain, true, palette, cx, act(|app, cx| {
                    app.probe_receiver(cx)
                })))
            }
            ReceiverState::Ready => None,
        };
        div()
            .flex()
            .items_center()
            .gap(px(16.))
            .px(px(18.))
            .py(px(16.))
            .rounded(px(ui::RADIUS_CARD))
            .bg(colour.opacity(0.08))
            .border_1()
            .border_color(colour.opacity(0.3))
            .child(widgets::status_plate(glyph, colour, 48.))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap(px(3.))
                    .child(widgets::strong(t(title)))
                    .child(widgets::small(t(text), palette))
                    .child(widgets::small(node, palette))
                    .child(widgets::small(usb, palette)),
            )
            .children(action)
    }
}
