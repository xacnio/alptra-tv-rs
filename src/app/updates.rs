//! Updates in the window: a quiet check a little after the start, a note when there is something, and the
//! installer run once the program has closed. The settings page, Updates, is the rest.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU32};
use std::time::Duration;

use gpui::Context;

use super::settings::updates::{self, prefs, Kind};
use super::settings::UPDATES_GROUP;
use super::tv::{self, NoticeAction, Severity};
use super::{desktop, shell, AlptraApp};
use crate::i18n::{f, t};

/// What the automatic check found worth saying.
#[derive(Debug, PartialEq, Eq)]
enum Found {
    /// A newer version: the note stays, with a way to the updates page.
    Available(String),
    /// Downloaded, verified and waiting for the program to close.
    Downloaded(String),
}

/// The check itself, off the window's thread; nothing when there is nothing to say or it failed.
fn automatic_check() -> Option<Found> {
    let outcome = updates::check(true)?;
    if outcome.kind != Kind::Available {
        return None;
    }
    let update = outcome.update.clone()?;
    let auto_install = prefs::read(prefs::AUTO_INSTALL_KEY, 0) != 0;
    if auto_install && updates::can_install_itself() {
        if let Some(setup) = outcome.files().and_then(|files| files.setup.clone()) {
            if let Some(path) = updates::download(&setup, &AtomicU32::new(0), &AtomicBool::new(false)) {
                updates::schedule(path, setup.sha256.clone());
                return Some(Found::Downloaded(update.name));
            }
        }
    }
    Some(Found::Available(update.name))
}

impl AlptraApp {
    /// The last channel is opening and nothing asks first: the tour where one is due, and the update check.
    pub(super) fn first_screen_up(&mut self, cx: &mut Context<Self>) {
        self.show_tour_if_due(cx);
        self.start_update_check(cx);
        // --open-settings, with a page's name after it or not: the settings come up at once.
        let args = crate::args::get();
        if args.has("--open-settings") {
            let group = args.value("--open-settings").filter(|name| !name.starts_with("--")).and_then(super::settings::group_named);
            self.open_settings_at(group, cx);
        }
    }

    /// Called once the first screen is up. Never holds anything up; a failed check says nothing.
    pub(super) fn start_update_check(&mut self, cx: &mut Context<Self>) {
        if self.updates_started || updates::architecture().is_none() || updates::store_managed() {
            return;
        }
        self.updates_started = true;
        cx.spawn(async move |this, cx| {
            let wanted = tv::blocking(|| prefs::read(prefs::AUTO_CHECK_KEY, 1) != 0).await.unwrap_or(false);
            if !wanted {
                return;
            }
            // Not while the first channel is opening.
            cx.background_executor().timer(Duration::from_secs(20)).await;
            let Some(found) = tv::blocking(automatic_check).await.flatten() else { return };
            let _ = this.update(cx, |app, cx| app.update_found(found, cx));
        })
        .detach();
    }

    fn update_found(&mut self, found: Found, cx: &mut Context<Self>) {
        match found {
            Found::Downloaded(name) => self.notify_user(
                f("Version {0} of Alptra TV is downloaded and will be installed when you close the program.", &[&name]),
                Severity::Informational,
                false,
                cx,
            ),
            Found::Available(name) => self.notify_with_action(
                f("Version {0} of Alptra TV is available.", &[&name]),
                Severity::Informational,
                true,
                Some((t("What's new").to_owned(), NoticeAction::Settings(UPDATES_GROUP))),
                cx,
            ),
        }
    }

    /// A note's button was pressed.
    pub(super) fn notice_action(&mut self, action: NoticeAction, cx: &mut Context<Self>) {
        match action {
            NoticeAction::Settings(group) => self.open_settings_at(Some(group), cx),
        }
    }

    /// The user chose to install now: the program closes as it would from the tray, and the installer follows.
    pub(in crate::app) fn updates_install_now(&mut self, path: PathBuf, sha256: String, cx: &mut Context<Self>) {
        if self.quit_requested {
            return;
        }
        if self.recording && !desktop::ask(t("Update"), t("A recording is running. Stop it and install the update?")) {
            return;
        }
        log::info!("update: closing to install");
        updates::schedule(path, sha256);
        updates::restart_after_install();
        self.quit_requested = true;
        cx.defer(shell::quit);
    }
}
