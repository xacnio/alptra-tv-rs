//! Sync with the user's other devices through their own Google Drive, and the profiles whose "Continue
//! watching" it carries.

use std::rc::Rc;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex, OnceLock};

use alptra_engine::iptv::refresher::Cancelled;
use alptra_engine::iptv::store::{IptvStore, Profile, ACTIVE_PROFILE_KEY, DEFAULT_PROFILE};
use alptra_engine::sync::sync_service::{SyncLog, SyncService, SyncServiceOptions, SyncStatus};
use alptra_engine::sync::token_store::DpapiTokenVault;
use futures::StreamExt;
use gpui::{div, prelude::*, px, AnyElement, Context, SharedString, Window};

use super::sat_ip::new_guid;
use super::sharing::local_time;
use super::sync_import::SyncImportState;
use super::widgets::{self, DialogButton};
use super::{Dialog, DialogBody, SettingsEvent, SettingsView, IPTV_CHANGED_KEY, PROFILE_CHANGED_KEY, SYNC_GROUP};
use crate::i18n::{f, t, t_owned};
use crate::theme::Palette;

const PROFILE_INPUT: &str = "profile-name";

#[derive(Default)]
pub struct SyncState {
    status: Option<SyncStatus>,
    profiles: Option<(Vec<Profile>, String)>,
    signing_in: bool,
    pub import: SyncImportState,
}

/// Where the page hears status changes; set while the page is shown.
static LISTENER: Mutex<Option<futures::channel::mpsc::UnboundedSender<()>>> = Mutex::new(None);

/// The program's single sync instance, created on first use. Blocking: call it off the UI thread.
pub(in crate::app) fn sync_service() -> &'static SyncService {
    static SERVICE: OnceLock<SyncService> = OnceLock::new();
    SERVICE.get_or_init(|| {
        let log: SyncLog = Arc::new(|line: &str| log::info!("{line}"));
        let vault = DpapiTokenVault::new(None, log.clone());
        let options = SyncServiceOptions {
            device_name: std::env::var("COMPUTERNAME").unwrap_or_default(),
            app_version: env!("CARGO_PKG_VERSION").to_owned(),
            default_profile_name: t("Default").to_owned(),
            ..Default::default()
        };
        let service = SyncService::new(Box::new(vault), options, log);
        service.on_status_changed(|| {
            if let Some(listener) = LISTENER.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
                let _ = listener.unbounded_send(());
            }
        });
        service
    })
}

fn profile_name(profile: &Profile) -> String {
    if profile.name.is_empty() { t("Default").to_owned() } else { profile.name.clone() }
}

/// Sign-in failure as the page phrases it.
fn sign_in_failure(error: &anyhow::Error) -> String {
    let timed_out = error.downcast_ref::<std::io::Error>().is_some_and(|e| e.kind() == std::io::ErrorKind::TimedOut);
    if error.is::<Cancelled>() || timed_out {
        t("The browser did not come back in time.").to_owned()
    } else {
        t_owned(&error.to_string())
    }
}

impl SettingsView {
    pub(super) fn enter_sync(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        let (sender, mut heard) = futures::channel::mpsc::unbounded::<()>();
        *LISTENER.lock().unwrap_or_else(|e| e.into_inner()) = Some(sender);
        cx.spawn(async move |this, cx| {
            while heard.next().await.is_some() {
                let shown = this.update(cx, |view, cx| {
                    if view.group() == SYNC_GROUP {
                        view.read_sync_status(cx);
                    }
                });
                if shown.is_err() {
                    break;
                }
            }
        })
        .detach();
        self.read_sync_status(cx);
        self.read_profiles(cx);
    }

    pub(super) fn leave_sync(&mut self, _: &mut Context<Self>) {
        // Dropping the sender stops the page's listening.
        LISTENER.lock().unwrap_or_else(|e| e.into_inner()).take();
    }

    fn read_sync_status(&mut self, cx: &mut Context<Self>) {
        self.work(cx, || sync_service().status(), |view, status, cx| {
            view.sync.status = Some(status);
            cx.notify();
        });
    }

    fn read_profiles(&mut self, cx: &mut Context<Self>) {
        let default_name = t("Default");
        self.work(
            cx,
            move || {
                let read = || -> anyhow::Result<(Vec<Profile>, String)> {
                    let store = IptvStore::open(None)?;
                    store.ensure_default_profile(default_name)?;
                    Ok((store.profiles()?, store.active_profile()?))
                };
                read().map_err(|e| log::warn!("profiles not read: {e}")).ok()
            },
            |view, profiles, cx| {
                if profiles.is_some() {
                    view.sync.profiles = profiles;
                }
                cx.notify();
            },
        );
    }

    /// Changes profiles off the UI thread; `changed` says whether the active one changed.
    fn change_profiles(&mut self, cx: &mut Context<Self>, change: impl FnOnce(&IptvStore) -> anyhow::Result<bool> + Send + 'static) {
        self.work(
            cx,
            move || IptvStore::open(None).and_then(|store| change(&store)),
            |view, result, cx| {
                match result {
                    Ok(true) => cx.emit(SettingsEvent::Changed(PROFILE_CHANGED_KEY)),
                    Ok(false) => {}
                    Err(e) => log::warn!("profile not saved: {e}"),
                }
                view.read_profiles(cx);
            },
        );
    }

    pub(super) fn render_sync(&mut self, palette: &Palette, _: &mut Window, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let mut out = vec![widgets::note(
            t("Where a film or an episode was left, the playlists, favourites and hidden channels follow you between this computer, your phone and your TV box. Each device keeps one file in your own Google Drive, in a hidden folder only Alptra TV can see."),
            palette,
        )
        .into_any_element()];

        match self.sync.status.clone() {
            None => out.push(widgets::progress_ring("sync-reading", palette)),
            Some(status) if !status.configured => out.push(
                widgets::group(
                    None,
                    None,
                    vec![widgets::item(
                        widgets::label(t("Google account"), t("Sync is not set up in this version of the program."), palette),
                        div(),
                    )
                    .into_any_element()],
                    palette,
                ),
            ),
            Some(status) if !status.signed_in => {
                let signing_in = self.sync.signing_in;
                let row = widgets::item(
                    widgets::label(
                        t("Google account"),
                        t("Signing in opens your browser. Only the program's own hidden folder in your Drive is used."),
                        palette,
                    ),
                    widgets::accent_button(
                        "sync-sign-in",
                        if signing_in { t("Waiting for the browser...") } else { t("Sign in with Google") },
                        !signing_in,
                        palette,
                        cx,
                        |view, _, cx| view.sign_in_to_sync(cx),
                    ),
                );
                out.push(widgets::group(None, None, vec![row.into_any_element()], palette));
            }
            Some(status) => {
                let now = widgets::accent_button(
                    "sync-now",
                    if status.running { t("Syncing...") } else { t("Sync now") },
                    !status.running,
                    palette,
                    cx,
                    |view, _, cx| {
                        view.work(
                            cx,
                            || {
                                if let Err(e) = sync_service().sync_now(&AtomicBool::new(false)) {
                                    log::info!("sync now failed: {e}");
                                }
                            },
                            |view, _, cx| view.read_sync_status(cx),
                        );
                    },
                );
                let sign_out = widgets::button("sync-sign-out", t("Sign out"), true, palette, cx, |view, _, cx| {
                    view.work(cx, || sync_service().sign_out(), |view, _, cx| view.read_sync_status(cx));
                });
                let email = if status.email.is_empty() { t("Signed in").to_owned() } else { status.email.clone() };
                let mut rows = vec![widgets::item(
                    widgets::label(t("Google account"), email, palette),
                    div().flex().items_center().gap(px(8.)).child(now).child(sign_out),
                )
                .into_any_element()];
                let when = match status.last_sync {
                    Some(last) => f("Last synced {0}", &[&local_time(last)]),
                    None => t("Not synced yet.").to_owned(),
                };
                let line = if status.last_error.is_empty() {
                    when
                } else {
                    format!("{when}\n{}", f("The last sync failed: {0}", &[&t_owned(&status.last_error)]))
                };
                rows.push(widgets::item(widgets::label(t("Sync"), line, palette), div()).into_any_element());
                rows.push(
                    widgets::item(
                        widgets::label(
                            t("Delete this computer's sync data"),
                            t("Deletes this computer's file from your Drive and signs out. The other devices keep theirs."),
                            palette,
                        ),
                        widgets::button("sync-delete", t("Delete..."), true, palette, cx, |view, _, cx| view.delete_sync_data(cx)),
                    )
                    .into_any_element(),
                );
                out.push(widgets::group(None, None, rows, palette));
            }
        }

        out.extend(self.render_profiles(palette, cx));
        out
    }

    fn render_profiles(&mut self, palette: &Palette, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let mut rows = vec![div()
            .pt(px(14.))
            .pb(px(4.))
            .child(widgets::line(t("Each profile has its own \"Continue watching\". Which one this computer is on is not synced."), palette))
            .into_any_element()];
        let Some((profiles, active)) = self.sync.profiles.clone() else {
            return vec![widgets::group(Some(t("Profiles").into()), None, rows, palette)];
        };
        for (index, profile) in profiles.into_iter().enumerate() {
            let mut buttons = div().flex().items_center().gap(px(8.));
            if profile.id != active {
                let id = profile.id.clone();
                buttons = buttons.child(widgets::button(
                    SharedString::from(format!("profile-use-{index}")),
                    t("Switch to this profile"),
                    true,
                    palette,
                    cx,
                    move |view, _, cx| {
                        let id = id.clone();
                        view.change_profiles(cx, move |store| store.set_text(ACTIVE_PROFILE_KEY, &id).map(|_| true));
                    },
                ));
            }
            let renamed = profile.clone();
            buttons = buttons.child(widgets::icon_button(SharedString::from(format!("profile-rename-{index}")), "pencil", t("Rename"), true, palette, cx, move |view, window, cx| {
                view.rename_profile(renamed.clone(), window, cx)
            }));
            if profile.id != DEFAULT_PROFILE {
                let deleted = profile.clone();
                buttons = buttons.child(widgets::icon_button(SharedString::from(format!("profile-delete-{index}")), "trash", t("Delete"), true, palette, cx, move |view, _, cx| {
                    view.delete_profile(deleted.clone(), cx)
                }));
            }
            let line = if profile.id == active { t("On this computer") } else { "" };
            rows.push(widgets::item(widgets::label(profile_name(&profile), line, palette), buttons).into_any_element());
        }
        rows.push(
            widgets::item(
                widgets::label(t("Add a profile"), t("Someone else watching here, with their own place in every film and series."), palette),
                widgets::button("profile-add", t("Add..."), true, palette, cx, |view, window, cx| view.add_profile(window, cx)),
            )
            .into_any_element(),
        );
        vec![widgets::group(Some(t("Profiles").into()), None, rows, palette)]
    }

    fn sign_in_to_sync(&mut self, cx: &mut Context<Self>) {
        if self.sync.signing_in {
            return;
        }
        self.sync.signing_in = true;
        cx.notify();
        let done_page = t("Signed in. You can close this page and go back to Alptra TV.");
        self.work(
            cx,
            move || {
                let open = |url: &str| -> anyhow::Result<()> {
                    widgets::open_url(url);
                    Ok(())
                };
                sync_service().sign_in(done_page, &open, &AtomicBool::new(false)).map_err(|e| {
                    log::info!("sync sign-in failed: {e}");
                    sign_in_failure(&e)
                })
            },
            |view, result, cx| {
                view.sync.signing_in = false;
                match result {
                    Ok(()) => cx.emit(SettingsEvent::Changed(IPTV_CHANGED_KEY)),
                    Err(message) => view.open_dialog(Dialog::tell(t("Signing in did not work"), message), cx),
                }
                view.read_sync_status(cx);
            },
        );
    }

    fn delete_sync_data(&mut self, cx: &mut Context<Self>) {
        let dialog = Dialog::ask(
            t("Delete this computer's sync data?"),
            t("This computer's file is deleted from your Drive and this computer signs out. Nothing here and nothing on the other devices is deleted."),
            t("Delete"),
            |view, button, _, cx| {
                if button != DialogButton::Primary {
                    return;
                }
                view.work(
                    cx,
                    || sync_service().delete_own_data(&AtomicBool::new(false)).map_err(|e| e.to_string()),
                    |view, result, cx| {
                        if let Err(message) = result {
                            log::info!("sync data not deleted: {message}");
                            view.open_dialog(Dialog::tell(t("The sync data could not be deleted"), message), cx);
                        }
                        view.read_sync_status(cx);
                    },
                );
            },
        );
        self.open_dialog(dialog, cx);
    }

    fn add_profile(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.ask_profile_name(t("Add a profile"), String::new(), window, cx, |view, name, cx| {
            view.change_profiles(cx, move |store| {
                let color = (store.profiles()?.len() % 8) as i32;
                store.save_profile(&Profile { id: new_guid(true), name, color })?;
                Ok(false)
            });
        });
    }

    fn rename_profile(&mut self, profile: Profile, window: &mut Window, cx: &mut Context<Self>) {
        let name = profile_name(&profile);
        self.ask_profile_name(t("Rename the profile"), name, window, cx, move |view, name, cx| {
            let renamed = Profile { name, ..profile.clone() };
            view.change_profiles(cx, move |store| store.save_profile(&renamed).map(|_| false));
        });
    }

    fn delete_profile(&mut self, profile: Profile, cx: &mut Context<Self>) {
        let dialog = Dialog::ask(
            f("Delete the profile {0}?", &[&profile_name(&profile)]),
            t("Where it left every film and series goes with it, on every synced device."),
            t("Delete"),
            move |view, button, _, cx| {
                if button != DialogButton::Primary {
                    return;
                }
                let id = profile.id.clone();
                view.change_profiles(cx, move |store| {
                    let was_active = store.active_profile()? == id;
                    store.delete_profile(&id)?;
                    Ok(was_active)
                });
            },
        );
        self.open_dialog(dialog, cx);
    }

    /// Prompts for a name in a dialog; `then` receives it trimmed, only when non-empty.
    fn ask_profile_name(
        &mut self,
        title: &str,
        name: String,
        window: &mut Window,
        cx: &mut Context<Self>,
        then: impl Fn(&mut SettingsView, String, &mut Context<SettingsView>) + 'static,
    ) {
        if self.dialog.is_some() {
            return;
        }
        self.drop_input(PROFILE_INPUT);
        let input = self.input(
            PROFILE_INPUT,
            window,
            cx,
            move |input| input.with_text(name).with_placeholder(t("Name")).max_chars(40),
            |_, _, _, _, _| {},
        );
        input.update(cx, |input, cx| input.select_all(cx));
        input.read(cx).focus(window);
        let content: super::DialogContent = Rc::new(|view: &mut SettingsView, palette: &Palette, window: &mut Window, cx: &mut Context<SettingsView>| {
            match view.existing_input(PROFILE_INPUT) {
                Some(input) => widgets::field(&input, palette, window, cx).into_any_element(),
                None => div().into_any_element(),
            }
        });
        self.open_dialog(
            Dialog {
                title: title.to_owned(),
                body: DialogBody::Custom(content),
                primary: Some(t("Save").to_owned()),
                secondary: None,
                close: Some(t("Cancel").to_owned()),
                default: DialogButton::Primary,
                primary_enabled: true,
                width: 400.,
                answer: Rc::new(move |view, button, _, cx| {
                    if button != DialogButton::Primary {
                        return;
                    }
                    let name = view.existing_input(PROFILE_INPUT).map(|e| e.read(cx).text().trim().to_owned()).unwrap_or_default();
                    if !name.is_empty() {
                        then(view, name, cx);
                    }
                }),
            },
            cx,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn profile_without_a_name_is_the_default() {
        let _turn = crate::i18n::TURN.lock().unwrap_or_else(|e| e.into_inner());
        let unnamed = Profile { id: DEFAULT_PROFILE.into(), name: String::new(), color: 0 };
        assert_eq!(profile_name(&unnamed), t("Default"));
        let named = Profile { id: "x".into(), name: "Kid".into(), color: 1 };
        assert_eq!(profile_name(&named), "Kid");
    }

    #[test]
    fn a_browser_that_never_came_back_is_said_so() {
        let _turn = crate::i18n::TURN.lock().unwrap_or_else(|e| e.into_inner());
        let late = anyhow::Error::from(std::io::Error::from(std::io::ErrorKind::TimedOut));
        assert_eq!(sign_in_failure(&late), t("The browser did not come back in time."));
        assert_eq!(sign_in_failure(&anyhow::Error::from(Cancelled)), t("The browser did not come back in time."));
        assert_eq!(sign_in_failure(&anyhow::anyhow!("Google said no.")), "Google said no.");
    }
}
