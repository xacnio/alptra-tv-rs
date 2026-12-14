//! The application lock at start: nothing is read, shared or played until the password or Windows Hello lets
//! the user in. A forgotten password is only a factory reset, confirmed by the Windows account.

use gpui::{div, prelude::*, px, AnyElement, Context, Entity, FontWeight, Subscription, Window};

use super::settings::app_lock;
use super::text_input::{self, TextInput, TextInputEvent};
use super::ui::{self, icon, ButtonKind};
use super::{glass, shell, tv, AlptraApp};
use crate::i18n::t;
use crate::theme::Palette;

#[derive(Default)]
pub struct LockScreen {
    input: Option<(Entity<TextInput>, Subscription)>,
    error: Option<&'static str>,
    /// A password or Windows Hello is being checked.
    checking: bool,
    /// Windows Hello is to be asked once the window is in front.
    hello_due: bool,
    /// Windows Hello is on: asked again on request after a failed try.
    hello: bool,
    /// The reset question in place of the password.
    forgot: bool,
    focused: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Consent {
    Verified,
    Declined,
    Unavailable,
}

impl LockScreen {
    /// The lock when a password is set; none otherwise.
    pub fn at_start() -> Option<Self> {
        if !app_lock::is_configured() {
            return None;
        }
        let hello = app_lock::windows_hello_enabled();
        Some(Self { hello, hello_due: hello, ..Default::default() })
    }
}

/// The signed-in Windows user's consent: Windows Hello, a fingerprint or the Windows PIN, over `hwnd`.
#[cfg(windows)]
fn ask_windows_user(hwnd: Option<isize>, message: &str) -> Consent {
    use windows::core::HSTRING;
    use windows::Security::Credentials::UI::{UserConsentVerificationResult, UserConsentVerifier, UserConsentVerifierAvailability};
    use windows::Win32::Foundation::HWND;
    use windows::Win32::System::WinRT::IUserConsentVerifierInterop;

    let run = || -> windows::core::Result<Consent> {
        if UserConsentVerifier::CheckAvailabilityAsync()?.get()? != UserConsentVerifierAvailability::Available {
            return Ok(Consent::Unavailable);
        }
        let message = HSTRING::from(message);
        // Over the window it is for, so the sheet comes in front of it.
        let asked: windows_future::IAsyncOperation<UserConsentVerificationResult> = match hwnd {
            Some(hwnd) => unsafe {
                windows::core::factory::<UserConsentVerifier, IUserConsentVerifierInterop>()?
                    .RequestVerificationForWindowAsync(HWND(hwnd as *mut _), &message)?
            },
            None => UserConsentVerifier::RequestVerificationAsync(&message)?,
        };
        Ok(if asked.get()? == UserConsentVerificationResult::Verified { Consent::Verified } else { Consent::Declined })
    };
    run().unwrap_or_else(|e| {
        log::warn!("app lock: Windows Hello failed: {e}");
        Consent::Unavailable
    })
}

#[cfg(not(windows))]
fn ask_windows_user(_: Option<isize>, _: &str) -> Consent {
    Consent::Unavailable
}

#[cfg(windows)]
fn hwnd_of(window: &Window) -> Option<isize> {
    glass::hwnd(window).map(|hwnd| hwnd.0 as isize)
}

#[cfg(not(windows))]
fn hwnd_of(_: &Window) -> Option<isize> {
    None
}

impl AlptraApp {
    pub(super) fn locked(&self) -> bool {
        self.lock.is_some()
    }

    fn lock_input(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Option<Entity<TextInput>> {
        let lock = self.lock.as_mut()?;
        if let Some((input, _)) = &lock.input {
            return Some(input.clone());
        }
        let selection = glass::selection();
        let input = cx.new(|cx| {
            let mut input = TextInput::new(window, cx).masked().with_placeholder(t("Password"));
            input.set_selection_color(selection);
            input
        });
        let subscription = cx.subscribe_in(&input, window, |app, _, event, _, cx| match event {
            TextInputEvent::Submitted => app.check_lock_password(cx),
            TextInputEvent::Changed => {
                if let Some(lock) = app.lock.as_mut().filter(|l| l.error.is_some()) {
                    lock.error = None;
                    cx.notify();
                }
            }
            TextInputEvent::Blurred => {}
        });
        lock.input = Some((input.clone(), subscription));
        Some(input)
    }

    fn check_lock_password(&mut self, cx: &mut Context<Self>) {
        let Some(lock) = self.lock.as_mut().filter(|l| !l.checking) else { return };
        let Some(password) = lock.input.as_ref().map(|(input, _)| input.read(cx).text().to_owned()) else { return };
        if password.is_empty() {
            return;
        }
        lock.checking = true;
        cx.notify();
        // The verifier is slow on purpose: off the window's thread.
        tv::work(cx, move || app_lock::verify(&password), |app, valid, cx| {
            let Some(lock) = app.lock.as_mut() else { return };
            lock.checking = false;
            if valid {
                app.unlock(cx);
                return;
            }
            lock.error = Some("The password is not correct.");
            if let Some((input, _)) = &lock.input {
                input.update(cx, |input, cx| input.set_text("", cx));
            }
            cx.notify();
        });
    }

    fn try_windows_hello(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(lock) = self.lock.as_mut().filter(|l| !l.checking) else { return };
        lock.checking = true;
        lock.error = None;
        let hwnd = hwnd_of(window);
        let message = t("Unlock Alptra TV").to_owned();
        cx.notify();
        tv::work(cx, move || ask_windows_user(hwnd, &message), |app, consent, cx| {
            let Some(lock) = app.lock.as_mut() else { return };
            lock.checking = false;
            match consent {
                Consent::Verified => return app.unlock(cx),
                Consent::Declined => lock.error = Some("Windows Hello was not verified. Enter the application password."),
                Consent::Unavailable => lock.error = Some("Windows Hello is unavailable. Enter the application password."),
            }
            cx.notify();
        });
    }

    /// After the Windows account confirms: removes the lock, schedules a data reset and restarts.
    fn reset_from_lock(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(lock) = self.lock.as_mut().filter(|l| !l.checking) else { return };
        lock.checking = true;
        lock.error = None;
        let hwnd = hwnd_of(window);
        let message = t("Confirm Alptra TV data reset").to_owned();
        cx.notify();
        tv::work(
            cx,
            move || {
                let consent = ask_windows_user(hwnd, &message);
                if consent != Consent::Verified {
                    return Err(consent);
                }
                use alptra_engine::lists::{data_maintenance, DataMaintenance, PendingMaintenance};
                let parts = data_maintenance::parts().iter().map(|info| info.part).collect();
                let work = PendingMaintenance { kind: "reset".into(), parts, factory: true, backup: None };
                if let Err(e) = DataMaintenance::default().schedule(&work) {
                    log::warn!("app lock: the reset could not be scheduled: {e}");
                    return Err(Consent::Declined);
                }
                app_lock::disable();
                Ok(())
            },
            |app, done, cx| {
                let Some(lock) = app.lock.as_mut() else { return };
                lock.checking = false;
                match done {
                    Ok(()) => {
                        log::info!("app lock: forgotten password, data reset at the next start");
                        cx.defer(shell::restart);
                    }
                    Err(Consent::Unavailable) => {
                        lock.error = Some(
                            "Windows account verification is required to reset application data. Set up Windows Hello or a Windows PIN first.",
                        )
                    }
                    Err(_) => lock.error = Some("Windows account verification was not completed. Application data was not reset."),
                }
                cx.notify();
            },
        );
    }

    fn unlock(&mut self, cx: &mut Context<Self>) {
        if self.lock.take().is_none() {
            return;
        }
        log::info!("app lock: unlocked");
        self.start_tv(cx);
        cx.notify();
    }

    /// The lock over the whole window, in place of everything under the title bar.
    pub(super) fn lock_layer(&mut self, palette: &Palette, window: &mut Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        self.lock.as_ref()?;
        let input = self.lock_input(window, cx)?;
        let active = window.is_window_active();
        let lock = self.lock.as_mut()?;
        if !lock.focused && active {
            lock.focused = true;
            input.read(cx).focus(window);
        }
        // Hello is asked once the window is in front, not while it waits hidden in the notification area.
        if lock.hello_due && active && !lock.forgot {
            lock.hello_due = false;
            cx.defer_in(window, |app, window, cx| app.try_windows_hello(window, cx));
        }
        let (checking, hello, forgot, error) = (lock.checking, lock.hello, lock.forgot, lock.error);
        let busy = |s: gpui::Stateful<gpui::Div>| s.when(checking, |s| s.opacity(ui::DISABLED).cursor_default());

        let mark = div()
            .size(px(56.))
            .rounded_full()
            .flex()
            .items_center()
            .justify_center()
            .bg(palette.sky.opacity(0.14))
            .border_1()
            .border_color(palette.sky.opacity(0.4))
            .shadow(glass::glow(palette.sky.opacity(0.35), 18.))
            .child(icon("lock", 24.).text_color(palette.sky));
        let heading = |title: &str, line: &str| {
            div()
                .flex()
                .flex_col()
                .items_center()
                .gap(px(6.))
                .child(div().text_size(px(22.)).font_weight(FontWeight::BOLD).child(title.to_owned()))
                .child(div().text_size(px(13.)).text_color(palette.text_secondary).text_center().child(line.to_owned()))
        };
        let error_line = error.map(|text| {
            div()
                .flex()
                .gap(px(8.))
                .text_size(px(12.5))
                .text_color(ui::critical(palette))
                .child(icon("circle-alert", 14.).flex_none().mt(px(1.)))
                .child(div().flex_1().min_w_0().child(t(text)))
        });

        let mut card = ui::panel(palette).w(px(380.)).p(px(28.)).flex().flex_col().items_center().gap(px(16.)).child(mark);
        if forgot {
            card = card
                .child(heading(t("Forgot password?"), t("The application password cannot be recovered. Resetting removes Alptra TV settings, channel data and caches, but never recorded files.")))
                .children(error_line)
                .child(
                    div()
                        .w_full()
                        .flex()
                        .gap(px(8.))
                        .child(busy(ui::secondary_button("lock-reset-cancel", t("Cancel"), palette)).flex_1().on_click(cx.listener(|app, _, _, cx| {
                            if let Some(lock) = app.lock.as_mut().filter(|l| !l.checking) {
                                lock.forgot = false;
                                lock.error = None;
                                lock.focused = false;
                                cx.notify();
                            }
                        })))
                        .child(
                            busy(ui::button("lock-reset", t("Reset application data"), ButtonKind::Danger, None, palette))
                                .flex_1()
                                .on_click(cx.listener(|app, _, window, cx| app.reset_from_lock(window, cx))),
                        ),
                );
        } else {
            card = card
                .child(heading(t("Alptra TV is locked"), t("Enter the application password to continue.")))
                .child(div().w_full().child(text_input::field(&input, palette, window, cx).px(px(10.)).text_size(px(14.))))
                .children(error_line.map(|line| line.w_full()))
                .child(
                    busy(ui::primary_button("lock-unlock", t("Unlock"), palette))
                        .w_full()
                        .h(px(36.))
                        .on_click(cx.listener(|app, _, _, cx| app.check_lock_password(cx))),
                )
                .when(hello, |s| {
                    s.child(
                        busy(ui::button("lock-hello", t("Try Windows Hello again"), ButtonKind::Secondary, None, palette))
                            .w_full()
                            .on_click(cx.listener(|app, _, window, cx| app.try_windows_hello(window, cx))),
                    )
                })
                .child(
                    div().w_full().flex().justify_start().child(
                        busy(ui::button("lock-forgot", t("Forgot password?"), ButtonKind::Ghost, None, palette)).px(px(6.)).on_click(cx.listener(
                            |app, _, _, cx| {
                                if let Some(lock) = app.lock.as_mut().filter(|l| !l.checking) {
                                    lock.forgot = true;
                                    lock.error = None;
                                    cx.notify();
                                }
                            },
                        )),
                    ),
                );
        }
        Some(
            div()
                .id("app-lock")
                .flex_1()
                .min_h_0()
                .flex()
                .items_center()
                .justify_center()
                .p(px(24.))
                .child(card)
                .into_any_element(),
        )
    }
}
