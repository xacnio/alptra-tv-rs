//! The playlists, the playlist channels and yt-dlp read again a little after start, as the settings say.

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use alptra_engine::iptv::models::IptvSourceKind;
use alptra_engine::iptv::store::IptvStore;
use alptra_engine::iptv::{refresher, youtube_channels, yt_dlp};
use chrono::{DateTime, TimeDelta, Utc};
use gpui::Context;

use super::{tv, AlptraApp};

/// Settings › IPTV playlists: 0 never, 1 every start, 2 once a day.
const AUTO_UPDATE_KEY: &str = "auto_update";

impl AlptraApp {
    pub(super) fn start_iptv_updates(&mut self, cx: &mut Context<Self>) {
        let Ok(store) = IptvStore::open(None) else { return };
        let mode = store.get_int(AUTO_UPDATE_KEY, 2).unwrap_or(2);
        let yt_dlp_auto = store.get_int(yt_dlp::AUTO_UPDATE_SETTING_KEY, 1).unwrap_or(1) != 0;
        // Local playlists are cheap and may describe a growing timeshift buffer: always reload.
        let local: Vec<i64> = store
            .sources()
            .unwrap_or_default()
            .into_iter()
            .filter(|s| s.kind == IptvSourceKind::M3u && is_loopback(&s.url))
            .map(|s| s.id)
            .collect();
        drop(store);

        if !local.is_empty() {
            tv::work(
                cx,
                move || {
                    for id in local {
                        if let Err(e) = refresher::refresh(id, None, None, &AtomicBool::new(false)) {
                            log::warn!("local iptv update {id}: {e:#}");
                        }
                    }
                },
                |app, _, cx| app.reload_lists(None, cx),
            );
        }

        // The playlist channels' guides run out two days on, so they are written again at every start.
        let youtube_age = match mode {
            0 => None,
            1 => Some(TimeDelta::zero()),
            _ => Some(youtube_channels::REFRESH_AGE),
        };
        tv::after(cx, Duration::from_secs(15), move |_, cx| {
            tv::work(
                cx,
                move || {
                    let age = youtube_age.unwrap_or(TimeDelta::MAX);
                    let log = |line: &str| log::info!("{line}");
                    if let Err(e) = youtube_channels::refresh_due(age, Some(&log), None, &AtomicBool::new(false)) {
                        log::warn!("youtube update: {e:#}");
                    }
                },
                |_, _, _| {},
            );
        });

        if yt_dlp_auto {
            tv::after(cx, Duration::from_secs(30), |_, cx| tv::work(cx, check_yt_dlp_if_due, |_, _, _| {}));
        }

        if mode == 0 {
            return;
        }
        let age = if mode == 1 { TimeDelta::zero() } else { TimeDelta::hours(20) };
        tv::after(cx, Duration::from_secs(10), move |app, cx| {
            REFRESHING.store(true, Ordering::Relaxed);
            app.vod_lists_refreshing(cx);
            tv::work(
                cx,
                move || {
                    if let Err(e) = refresher::refresh_due(age, None, &AtomicBool::new(false)) {
                        log::warn!("iptv update: {e:#}");
                    }
                },
                |app, _, cx| {
                    REFRESHING.store(false, Ordering::Relaxed);
                    log::info!("iptv update: done; the lists read again");
                    app.reload_lists(None, cx);
                    app.vod_lists_refreshed(cx);
                },
            );
        });
    }
}

/// The automatic update of the playlists is running.
static REFRESHING: AtomicBool = AtomicBool::new(false);

pub(super) fn refreshing() -> bool {
    REFRESHING.load(Ordering::Relaxed)
}

/// The automatic yt-dlp check, when a day has passed since the last one.
fn check_yt_dlp_if_due() {
    let Ok(store) = IptvStore::open(None) else { return };
    let last = store.get_text(yt_dlp::LAST_CHECK_SETTING_KEY, "").unwrap_or_default();
    if let Ok(last) = DateTime::parse_from_rfc3339(&last) {
        let since = Utc::now().signed_duration_since(last.with_timezone(&Utc));
        if since.to_std().is_ok_and(|since| since < yt_dlp::CHECK_AGE) {
            return;
        }
    }
    drop(store);
    let log: yt_dlp::LogFn = std::sync::Arc::new(|line: &str| log::info!("{line}"));
    let Ok(result) = yt_dlp::check(Some(&log), &AtomicBool::new(false)) else { return };
    if result.error.is_some() {
        return;
    }
    if let Err(e) = IptvStore::open(None).and_then(|s| s.set_text(yt_dlp::LAST_CHECK_SETTING_KEY, &super::settings::round_trip_now())) {
        log::warn!("yt-dlp check time not saved: {e}");
    }
}

fn is_loopback(url: &str) -> bool {
    url::Url::parse(url).ok().is_some_and(|u| match u.host() {
        Some(url::Host::Ipv4(ip)) => ip.is_loopback(),
        Some(url::Host::Ipv6(ip)) => ip.is_loopback(),
        Some(url::Host::Domain(d)) => d.eq_ignore_ascii_case("localhost"),
        None => false,
    })
}
