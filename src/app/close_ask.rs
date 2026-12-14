//! The close prompt: shown when a recording is running or planned, or when the receiver is shared and the
//! setting says to ask.

use std::time::Duration;

use alptra_engine::share::share_stores::ShareCloseAction;
use gpui::{div, prelude::*, px, AnyElement, Context, FontWeight};

use super::settings::sharing::share_server_store;
use super::ui::{self, ButtonKind};
use super::{rows, shell, tv, AlptraApp};
use crate::i18n::{f, t};
use crate::theme::Palette;

/// The question on screen.
pub struct CloseAsk {
    kind: Kind,
    /// "Don't ask again", for sharing.
    pub remember: bool,
}

enum Kind {
    Sharing,
    /// A recording runs (true) or one is planned (false); the text names it.
    Recording { running: bool, text: String },
}

/// The answer: keep the program in the background, or leave.
#[derive(Clone, Copy, PartialEq)]
enum Choice {
    Background,
    Leave,
}

impl AlptraApp {
    /// Whether the X asks before it goes: a recording running or planned, or sharing with the setting on asking.
    pub(super) fn close_needs_asking(&self) -> bool {
        !self.quit_requested && (self.recording_question().is_some() || self.sharing_needs_asking())
    }

    fn sharing_needs_asking(&self) -> bool {
        self.sharing && self.share_service_running() && self.sharing_close_action().is_none()
    }

    /// What closing would lose: the recording running, or the next one planned.
    fn recording_question(&self) -> Option<Kind> {
        if self.recording_running() {
            let name = self
                .recording_channel_name()
                .unwrap_or_default();
            let text = f(
                "{0} is being recorded. Closing Alptra TV ends the recording here; the rest of it is not written.",
                &[&name],
            );
            return Some(Kind::Recording { running: true, text });
        }
        let plan = self.next_or_due_plan()?;
        let offset = rows::offset_of(self.tv.settings.clock_offset_minutes);
        let at = plan.start_utc.with_timezone(&offset).format("%H:%M").to_string();
        let text = f("The next recording is {0} at {1}. Closing Alptra TV means it is not recorded.", &[&plan.channel_name, &at]);
        Some(Kind::Recording { running: false, text })
    }

    pub(super) fn ask_on_close(&mut self, cx: &mut Context<Self>) {
        if self.close_ask.is_some() {
            return;
        }
        let kind = match self.recording_question() {
            Some(kind) => kind,
            None if self.sharing_needs_asking() => Kind::Sharing,
            None => return,
        };
        log::info!(
            "closing: asking {}",
            if matches!(kind, Kind::Sharing) { "whether to keep sharing" } else { "about the recordings" }
        );
        self.close_ask = Some(CloseAsk { kind, remember: false });
        cx.notify();
    }

    fn answer_close(&mut self, choice: Option<Choice>, cx: &mut Context<Self>) {
        let Some(ask) = self.close_ask.take() else { return };
        cx.notify();
        let Some(choice) = choice else { return };
        match ask.kind {
            Kind::Sharing => {
                let action = if choice == Choice::Leave { ShareCloseAction::Quit } else { ShareCloseAction::KeepInBackground };
                if ask.remember {
                    share_server_store().set_close_action(action);
                    log::info!(
                        "share: closing will {} from now on",
                        if choice == Choice::Leave { "quit" } else { "keep sharing in the background" }
                    );
                }
                if choice == Choice::Leave {
                    self.quit_now(cx);
                } else {
                    let balloon = t("The satellite receiver is still shared. Click the icon to bring the window back.");
                    cx.defer(move |cx| shell::close_to_background(balloon, cx));
                }
            }
            Kind::Recording { running, .. } => {
                if choice == Choice::Background {
                    let balloon = if self.sharing {
                        t("The satellite receiver is still shared. Click the icon to bring the window back.")
                    } else {
                        t("Recording goes on in the background. Click the icon to bring the window back.")
                    };
                    cx.defer(move |cx| shell::close_to_background(balloon, cx));
                } else if running {
                    log::info!("closing: the recording stopped to exit");
                    self.stop_any_recording(cx);
                    // The stopped recording's history is written before the program goes.
                    tv::after(cx, Duration::from_millis(600), |app, cx| app.quit_now(cx));
                } else {
                    self.quit_now(cx);
                }
            }
        }
    }

    fn quit_now(&mut self, cx: &mut Context<Self>) {
        self.quit_requested = true;
        log::info!("closing: quit chosen");
        cx.defer(shell::quit);
    }

    /// Exit from the icon: a recording running is asked about in a box of its own, the window may be away.
    pub(super) fn exit_from_tray(&mut self, cx: &mut Context<Self>) {
        let running = self.recording_running();
        if running && !super::desktop::ask(t("Exit"), t("A recording is running. Exit anyway? The rest of the recording is not written.")) {
            return;
        }
        log::info!("closing: asked from the notification area");
        if running {
            self.stop_any_recording(cx);
            tv::after(cx, Duration::from_millis(600), |app, cx| app.quit_now(cx));
        } else {
            self.quit_now(cx);
        }
    }

    /// A restart for maintenance: a recording running is asked about first.
    pub(super) fn restart_for_maintenance(&mut self, cx: &mut Context<Self>) {
        let running = self.recording_running();
        if running && !super::desktop::ask(t("Restart"), t("A recording is running. Stop it and start the program again?")) {
            alptra_engine::lists::DataMaintenance::default().cancel_pending();
            return;
        }
        self.quit_requested = true;
        if running {
            self.stop_any_recording(cx);
            tv::after(cx, Duration::from_millis(600), |_, cx| cx.defer(shell::restart));
        } else {
            cx.defer(shell::restart);
        }
    }

    pub(super) fn close_ask_layer(&mut self, palette: &Palette, cx: &mut Context<Self>) -> Option<AnyElement> {
        let ask = self.close_ask.as_ref()?;
        let answer = |choice: Option<Choice>| {
            cx.listener(move |app: &mut AlptraApp, _: &gpui::ClickEvent, _, cx| app.answer_close(choice, cx))
        };
        let (title, body, note, leave, keep) = match &ask.kind {
            Kind::Sharing => (
                t("Keep sharing the satellite receiver in the background?").to_owned(),
                t("Devices on your network can keep watching through this PC's receiver while Alptra TV waits in the notification area. Quitting stops sharing.").to_owned(),
                t("This can be changed later under Settings › Receiver sharing › When closing."),
                t("Quit"),
                t("Keep in background"),
            ),
            Kind::Recording { running, text } => (
                t(if *running { "A recording is running" } else { "A recording is planned" }).to_owned(),
                text.clone(),
                t("In the background the window closes and nothing plays, but recording goes on. The icon in the notification area brings it back."),
                t(if *running { "Stop recording and exit" } else { "Exit anyway" }),
                t(if *running { "Keep recording in the background" } else { "Wait in the background" }),
            ),
        };
        let tick = matches!(ask.kind, Kind::Sharing).then(|| {
            div()
                .id("close-remember")
                .flex()
                .items_center()
                .gap(px(10.))
                .cursor_pointer()
                .child(ui::tick_box(ask.remember, false, palette))
                .child(div().text_size(px(13.)).child(t("Don't ask again")))
                .on_click(cx.listener(|app, _, _, cx| {
                    if let Some(ask) = app.close_ask.as_mut() {
                        ask.remember = !ask.remember;
                        cx.notify();
                    }
                }))
        });
        let buttons = div()
            .flex()
            .flex_wrap()
            .justify_end()
            .gap(px(8.))
            .child(ui::button("close-cancel", t("Cancel"), ButtonKind::Ghost, None, palette).min_w(px(96.)).on_click(answer(None)))
            .child(ui::button("close-quit", leave, ButtonKind::Secondary, None, palette).min_w(px(96.)).on_click(answer(Some(Choice::Leave))))
            .child(
                ui::button("close-keep", keep, ButtonKind::Primary, None, palette)
                    .min_w(px(96.))
                    .on_click(answer(Some(Choice::Background))),
            );
        let card = ui::modal_frame("close-ask-card", 480., None, palette)
            .gap(px(14.))
            .on_key_down(cx.listener(|app, event: &gpui::KeyDownEvent, _, cx| {
                match event.keystroke.key.as_str() {
                    "escape" => app.answer_close(None, cx),
                    "enter" => app.answer_close(Some(Choice::Background), cx),
                    _ => {}
                }
                cx.stop_propagation();
            }))
            .child(div().text_size(px(17.)).font_weight(FontWeight::EXTRA_BOLD).child(title))
            .child(div().text_size(px(13.)).text_color(palette.text_secondary).child(body))
            .children(tick)
            .child(div().text_size(px(12.)).text_color(palette.text_tertiary).child(note))
            .child(buttons);
        Some(ui::scrim("close-ask", palette).child(card).into_any_element())
    }
}
