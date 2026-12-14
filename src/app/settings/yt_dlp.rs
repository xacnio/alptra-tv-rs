//! yt-dlp on the YouTube page: version and updating.

use std::sync::atomic::AtomicBool;
use std::sync::Arc;

use alptra_engine::iptv::store::IptvStore;
use alptra_engine::iptv::yt_dlp::{self as updater, LogFn};
use chrono::Utc;
use gpui::{prelude::*, Context};

use super::widgets;
use super::SettingsView;
use crate::i18n::{f, t};
use crate::theme::Palette;

#[derive(Default)]
pub(super) struct YtDlpView {
    pub(super) auto_update: bool,
    read: bool,
    version: Option<String>,
    fetched: bool,
    checking: bool,
    /// What the last check came to, until the page is left.
    saying: Option<String>,
}

/// A moment in .NET's round-trip ("O") format, in UTC.
pub(in crate::app) fn round_trip_now() -> String {
    let now = Utc::now();
    format!("{}.{:07}+00:00", now.format("%Y-%m-%dT%H:%M:%S"), now.timestamp_subsec_nanos() / 100)
}

impl SettingsView {
    pub(super) fn read_yt_dlp(&mut self, cx: &mut Context<Self>) {
        self.youtube.yt_dlp.saying = None;
        self.work(
            cx,
            || (updater::current_version(), updater::using_fetched_copy()),
            |view, (version, fetched), cx| {
                let state = &mut view.youtube.yt_dlp;
                state.read = true;
                state.version = version;
                state.fetched = fetched;
                cx.notify();
            },
        );
    }

    fn check_yt_dlp(&mut self, cx: &mut Context<Self>) {
        if self.youtube.yt_dlp.checking {
            return;
        }
        self.youtube.yt_dlp.checking = true;
        self.youtube.yt_dlp.saying = None;
        cx.notify();
        self.work(
            cx,
            || {
                let log: LogFn = Arc::new(|line: &str| log::info!("{line}"));
                let result = updater::check(Some(&log), &AtomicBool::new(false));
                let saying = match &result {
                    Err(cancelled) => f("The update could not be done: {0}", &[cancelled]),
                    Ok(result) => match &result.error {
                        Some(error) => f("The update could not be done: {0}", &[error]),
                        None if result.updated => f("Updated to {0}.", &[&result.version]),
                        None => f("Version {0} is the latest.", &[&result.version]),
                    },
                };
                if result.as_ref().is_ok_and(|r| r.error.is_none()) {
                    let written = IptvStore::open(None).and_then(|s| s.set_text(updater::LAST_CHECK_SETTING_KEY, &round_trip_now()));
                    if let Err(e) = written {
                        log::warn!("settings: yt-dlp check time not saved: {e}");
                    }
                }
                (saying, updater::current_version(), updater::using_fetched_copy())
            },
            |view, (saying, version, fetched), cx| {
                let state = &mut view.youtube.yt_dlp;
                state.checking = false;
                state.saying = Some(saying);
                state.version = version;
                state.fetched = fetched;
                cx.notify();
            },
        );
    }

    pub(super) fn render_yt_dlp(&mut self, out: &mut widgets::Cards, palette: &Palette, cx: &mut Context<Self>) {
        out.heading("yt-dlp");
        out.push(
            widgets::note(
                t("yt-dlp reads the YouTube channels. YouTube changes often and an old yt-dlp stops working, so newer releases are fetched from its GitHub page and checked before they are used."),
                palette,
            )
            .into_any_element(),
        );
        let state = &self.youtube.yt_dlp;
        if !state.read {
            return;
        }
        let detail = state.saying.clone().unwrap_or_else(|| match &state.version {
            None => t("yt-dlp was not found.").to_owned(),
            Some(version) if state.fetched => f("Version {0}, updated", &[version]),
            Some(version) => f("Version {0}, the one the application came with", &[version]),
        });
        let checking = state.checking;
        let auto_update = state.auto_update;
        let check = widgets::button(
            "yt-dlp-check",
            t(if checking { "Checking..." } else { "Check for updates" }),
            !checking,
            palette,
            cx,
            |view, _, cx| view.check_yt_dlp(cx),
        );
        out.row(widgets::entry(widgets::label(t("Version"), detail, palette), check, palette).into_any_element());

        out.row(self.toggle_row(
            "yt-dlp-auto-update",
            t("Update automatically"),
            t("Looks for a newer release once a day and installs it in the background."),
            auto_update,
            palette,
            cx,
            |view, on, cx| {
                view.youtube.yt_dlp.auto_update = on;
                cx.notify();
                view.work(cx, move || IptvStore::open(None)?.set_int(updater::AUTO_UPDATE_SETTING_KEY, i32::from(on)), |_, saved, _| {
                    if let Err(e) = saved {
                        log::warn!("settings: yt-dlp auto update not saved: {e}");
                    }
                });
            },
        ));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn check_times_are_written_in_the_round_trip_form() {
        let text = round_trip_now();
        assert!(text.ends_with("+00:00"));
        assert_eq!(text.len(), "2026-12-10T10:00:00.1234567+00:00".len());
        assert!(chrono::DateTime::parse_from_rfc3339(&text).is_ok());
    }
}
