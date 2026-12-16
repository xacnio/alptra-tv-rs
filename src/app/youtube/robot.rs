//! Google's robot check and YouTube sign-in in the app's built-in browser. When YouTube flags this connection,
//! yt-dlp cannot pass the check; the user solves it here and the visitor cookies (never an account's) are saved
//! for yt-dlp's anonymous requests. Sign-in saves the chosen account's cookies the same way.

use alptra_engine::iptv::store::IptvStore;
use alptra_engine::iptv::youtube;
use futures::StreamExt;
use gpui::{Context, Window};

use super::media;
use super::AlptraApp;
use crate::app::web_window::{netscape_cookies, Options, WebCookie, WebEvent, WebWindow};
#[cfg(windows)]
use crate::app::glass;
use crate::app::tv;
use crate::i18n::t;
use crate::theme;

const SIGN_IN_ADDRESS: &str =
    "https://accounts.google.com/AccountChooser?service=youtube&continue=https%3A%2F%2Fwww.youtube.com%2F";
const COOKIE_SITES: [&str; 2] = ["https://www.youtube.com", "https://www.google.com"];
const SESSION_COOKIES: [&str; 7] = ["SID", "HSID", "SSID", "APISID", "SAPISID", "__Secure-1PSID", "__Secure-3PSID"];

#[derive(Clone, Copy, PartialEq, Eq)]
enum Purpose {
    RobotCheck,
    SignIn,
}

struct Browser {
    window: WebWindow,
    purpose: Purpose,
    /// Robot check: Google's check is shown; kept: YouTube opened and its cookies were written.
    saw_check: bool,
    kept: bool,
    /// Sign-in: Google's account chooser is shown; saving: the cookies are being written.
    chooser_shown: bool,
    saving: bool,
}

#[derive(Default)]
pub struct RobotCheck {
    /// The video the check is offered for, with its switch generation.
    pub offered: Option<(Option<String>, u64)>,
    browser: Option<Browser>,
}

fn host_and_path(address: &str) -> Option<(String, String)> {
    let url = url::Url::parse(address).ok()?;
    Some((url.host_str()?.to_ascii_lowercase(), url.path().to_owned()))
}

fn is_youtube(host: &str) -> bool {
    host == "youtube.com" || host.ends_with(".youtube.com")
}

/// The URL without its query, for logging: the chooser's return URL carries the account's email.
fn label(address: &str) -> String {
    host_and_path(address).map_or_else(|| "(invalid address)".to_owned(), |(host, path)| host + &path)
}

/// The account the chooser returned with, if present.
fn chosen_email(address: &str) -> Option<String> {
    let url = url::Url::parse(address).ok()?;
    url.query_pairs().find(|(k, _)| k.eq_ignore_ascii_case("Email")).map(|(_, v)| v.into_owned()).filter(|v| !v.is_empty())
}

impl AlptraApp {
    /// Shows a button to pass the check next to the message that YouTube is rate-limiting this connection.
    pub(super) fn offer_robot_check(&mut self, video_id: Option<String>, cx: &mut Context<Self>) {
        self.youtube.robot.offered = Some((video_id, self.tv.generation()));
        cx.notify();
    }

    pub(super) fn pass_robot_check(&mut self, cx: &mut Context<Self>) {
        let Some((video, _)) = self.youtube.robot.offered.take() else { return };
        let address = match video.as_deref() {
            Some(id) => media::watch_address(id, None, 0),
            None => "https://www.youtube.com/".to_owned(),
        };
        self.open_browser(Purpose::RobotCheck, address, cx);
        cx.notify();
    }

    /// Settings' Sign in: Google's account chooser, always from a fresh session so only the chosen account is kept.
    pub(in crate::app) fn youtube_sign_in(&mut self, cx: &mut Context<Self>) {
        self.open_browser(Purpose::SignIn, SIGN_IN_ADDRESS.to_owned(), cx);
    }

    fn open_browser(&mut self, purpose: Purpose, address: String, cx: &mut Context<Self>) {
        if self.youtube.robot.browser.as_ref().is_some_and(|b| b.window.is_open()) {
            return;
        }
        // Deferred: the window takes the app, which is being updated here.
        cx.defer(move |cx| {
            crate::app::shell::with_window(cx, move |app, window, cx| app.open_browser_in(purpose, address, window, cx))
        });
    }

    fn open_browser_in(&mut self, purpose: Purpose, address: String, window: &mut Window, cx: &mut Context<Self>) {
        let (title, said, width, height) = match purpose {
            Purpose::RobotCheck => (
                t("YouTube robot check"),
                t("If Google asks whether you are a robot, answer it. The window closes by itself once YouTube opens."),
                560,
                600,
            ),
            Purpose::SignIn => (
                t("YouTube sign-in"),
                t("Sign in to the Google account you want to use (the one with YouTube Premium, if you have it). Only this account is kept."),
                720,
                620,
            ),
        };
        let (events, mut heard) = futures::channel::mpsc::unbounded();
        let options = Options {
            title,
            said,
            width,
            height,
            dark: theme::is_dark(self.theme_mode, window.appearance()),
            profile: alptra_engine::data_folder::root().join("webview"),
            url: address,
            fresh: purpose == Purpose::SignIn,
        };
        #[cfg(windows)]
        let owner = glass::hwnd(window);
        #[cfg(not(windows))]
        let owner = None;
        let opened = match WebWindow::open(owner, options, events) {
            Ok(opened) => opened,
            Err(e) => {
                log::warn!("youtube browser could not be opened: {e:#}");
                self.notify_user(
                    browser_missing().to_owned(),
                    tv::Severity::Error,
                    false,
                    cx,
                );
                return;
            }
        };
        self.youtube.robot.browser =
            Some(Browser { window: opened, purpose, saw_check: false, kept: false, chooser_shown: false, saving: false });
        cx.spawn(async move |this, cx| {
            while let Some(event) = heard.next().await {
                let closed = matches!(event, WebEvent::Closed);
                if this.update(cx, |app, cx| app.browser_event(event, cx)).is_err() || closed {
                    return;
                }
            }
        })
        .detach();
    }

    fn browser_event(&mut self, event: WebEvent, cx: &mut Context<Self>) {
        let Some(browser) = self.youtube.robot.browser.as_mut() else { return };
        match event {
            WebEvent::Failed(why) => {
                log::warn!("youtube browser: the browser could not be opened: {why}");
                browser.window.say(browser_missing());
                // Elsewhere the window may never have appeared: the notice says so.
                if !cfg!(windows) {
                    self.notify_user(browser_missing().to_owned(), tv::Severity::Error, false, cx);
                }
            }
            WebEvent::Closed => {
                let browser = self.youtube.robot.browser.take();
                if browser.is_some_and(|b| b.purpose == Purpose::RobotCheck && b.kept) {
                    self.robot_check_kept(cx);
                }
            }
            WebEvent::Navigated { url, ok } => match browser.purpose {
                Purpose::RobotCheck => self.robot_check_navigated(&url, cx),
                Purpose::SignIn => {
                    log::info!("youtube sign-in completed: {}, ok={ok}", label(&url));
                    if ok {
                        self.sign_in_navigated(&url, cx);
                    }
                }
            },
        }
    }

    fn robot_check_navigated(&mut self, address: &str, cx: &mut Context<Self>) {
        let Some(browser) = self.youtube.robot.browser.as_mut() else { return };
        let Some((host, path)) = host_and_path(address) else { return };
        if host.ends_with("google.com") && path.starts_with("/sorry") {
            browser.saw_check = true;
            log::info!("youtube robot check: Google's check is up");
            return;
        }
        if browser.kept || !is_youtube(&host) {
            return;
        }
        browser.kept = true;
        let window = browser.window.clone();
        let saw_check = browser.saw_check;
        let _ = cx;
        window.clone().cookies(COOKIE_SITES.iter().map(|s| s.to_string()).collect(), move |cookies| {
            let count = keep_cookies(&cookies, youtube::robot_check_cookies_file());
            if saw_check {
                log::info!("youtube robot check: passed, {count} cookies kept");
                window.close();
            } else {
                log::info!("youtube robot check: YouTube opened without one, {count} cookies kept");
                window.say(t("YouTube did not ask for a robot check on this connection just now. Its visitor cookies were kept for yt-dlp; you can close this window."));
            }
        });
    }

    /// The check's cookies are saved: what was taken for a rate limit is retried from the start.
    fn robot_check_kept(&mut self, cx: &mut Context<Self>) {
        self.youtube.limited_until = None;
        tv::detach("worker", youtube::forget_limits);
        let current = self.tv.current.clone().filter(|row| {
            row.iptv.as_ref().is_some_and(|channel| youtube::stream_playlist(&channel.stream_url).is_some())
        });
        if let Some(row) = current {
            self.open_channel(row, "robot check", cx);
        }
        cx.notify();
    }

    fn sign_in_navigated(&mut self, address: &str, cx: &mut Context<Self>) {
        let Some(browser) = self.youtube.robot.browser.as_mut() else { return };
        if browser.saving {
            return;
        }
        let Some((host, _)) = host_and_path(address) else { return };
        if host == "accounts.google.com" {
            browser.chooser_shown = true;
            // The chooser may stay on Google's return URL; the Email parameter only arrives after a choice.
            if chosen_email(address).is_some() {
                self.complete_sign_in(cx);
            }
            return;
        }
        // A saved Google session alone does not complete it: only YouTube after the chooser commits a choice.
        if browser.chooser_shown && is_youtube(&host) {
            self.complete_sign_in(cx);
        }
    }

    fn complete_sign_in(&mut self, cx: &mut Context<Self>) {
        let Some(browser) = self.youtube.robot.browser.as_mut() else { return };
        browser.saving = true;
        let window = browser.window.clone();
        // The browser answers from its own callbacks; results reach the window through a channel.
        let (answer, heard) = futures::channel::oneshot::channel::<Option<usize>>();
        window.clone().cookies(vec!["https://accounts.google.com".to_owned()], move |account| {
            if !account.iter().any(|c| SESSION_COOKIES.contains(&c.name.as_str())) {
                let _ = answer.send(None);
                return;
            }
            window.cookies(COOKIE_SITES.iter().map(|s| s.to_string()).collect(), move |cookies| {
                let _ = answer.send(Some(keep_cookies(&cookies, youtube::cookies_file())));
            });
        });
        cx.spawn(async move |this, cx| {
            let Ok(saved) = heard.await else { return };
            let _ = this.update(cx, |app, cx| match saved {
                Some(count) => app.sign_in_saved(count, cx),
                None => {
                    if let Some(browser) = app.youtube.robot.browser.as_mut() {
                        browser.saving = false;
                    }
                }
            });
        })
        .detach();
    }

    fn sign_in_saved(&mut self, count: usize, cx: &mut Context<Self>) {
        let Some(browser) = self.youtube.robot.browser.as_mut() else { return };
        if count == 0 {
            browser.saving = false;
            browser.window.say(t("The sign-in could not be saved. Sign in again and try once more."));
            return;
        }
        log::info!("youtube sign-in: {count} private WebView cookies saved");
        browser.window.close();
        tv::detach("worker", || {
            if let Ok(store) = IptvStore::open(None) {
                let _ = store.set_text(youtube::AUTHENTICATION_SETTING_KEY, youtube::COOKIES_FILE_AUTHENTICATION);
            }
        });
        youtube::set_authentication(youtube::COOKIES_FILE_AUTHENTICATION);
        youtube::forget_limits();
        if let Some(view) = self.settings_view() {
            view.update(cx, |view, cx| view.youtube_signed_in(cx));
        }
        self.youtube_quality_changed(cx);
    }
}

/// Why the browser did not open, as far as this system can tell.
fn browser_missing() -> &'static str {
    if cfg!(windows) {
        t("The browser could not be opened. The Microsoft Edge WebView2 Runtime may be missing.")
    } else if cfg!(target_os = "linux") {
        t("The browser could not be opened. It needs WebKitGTK (libwebkit2gtk-4.1), which your system's package manager can install.")
    } else {
        t("The browser could not be opened.")
    }
}

/// Writes cookies in yt-dlp's format; returns how many were written, none if the file could not be.
fn keep_cookies(cookies: &[WebCookie], file: Option<std::path::PathBuf>) -> usize {
    let Some(file) = file else { return 0 };
    if cookies.is_empty() {
        return 0;
    }
    if let Some(folder) = file.parent() {
        let _ = std::fs::create_dir_all(folder);
    }
    match std::fs::write(&file, netscape_cookies(cookies)) {
        Ok(()) => cookies.len(),
        Err(e) => {
            log::warn!("youtube cookies not written: {e}");
            0
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn addresses_are_read() {
        assert!(is_youtube("www.youtube.com") && is_youtube("youtube.com") && !is_youtube("notyoutube.com"));
        assert_eq!(chosen_email("https://accounts.google.com/x?Email=a%40b.c&y=1").as_deref(), Some("a@b.c"));
        assert_eq!(chosen_email("https://accounts.google.com/x?y=1"), None);
        assert_eq!(label("https://www.google.com/sorry/index?continue=x"), "www.google.com/sorry/index");
    }
}
