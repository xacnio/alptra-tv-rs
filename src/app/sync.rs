//! Sync with the user's other devices: started with the session; changes from another device are applied at
//! once (playlists reread, "Continue watching" rebuilt, settings applied, the satellite list reread).

use std::time::Duration;

use alptra_engine::catalog::settings_schema::{self as schema, SettingValue};
use alptra_engine::catalog::writer::CatalogWriter;
use alptra_engine::iptv::store::IptvStore;
use alptra_engine::iptv::youtube;
use alptra_engine::sync::iptv_sync_adapter::SyncApplied;
use futures::StreamExt;
use gpui::{Context, Window};

use super::settings::sync_service;
use super::tv;
use super::AlptraApp;

/// How long closing waits for the last sync at most.
const EXIT_BOUND: Duration = Duration::from_secs(4);

/// The sync's side of the window.
#[derive(Default)]
pub struct SyncHold {
    /// The service runs: it may be asked things on the window's thread from now on.
    running: bool,
    /// The window minimised or in the tray, as sync last heard it.
    away: bool,
    /// The window reads again a satellite list sync wrote: that is not sent back as a change of this computer's.
    reading_synced_dish: bool,
}

/// A setting another device changed, as the window applies it.
#[derive(Debug, PartialEq)]
enum SyncedSetting {
    Language(i32),
    /// The YouTube quality, its mode and the codec: the player's choices set again.
    Youtube { height: i32, mode: i32, codec: String },
    /// One of the settings page's own, with its value now.
    Stored(&'static str, i32),
}

fn as_int(value: &SettingValue) -> i32 {
    match value {
        SettingValue::Bool(on) => i32::from(*on),
        SettingValue::Int(number) => *number,
        SettingValue::Text(text) => text.trim().parse().unwrap_or(0),
    }
}

fn is_youtube_quality(key: &str) -> bool {
    key == youtube::QUALITY_SETTING_KEY || key == youtube::QUALITY_MODE_SETTING_KEY || key == youtube::CODEC_SETTING_KEY
}

/// Reads what a synced key now holds; off the window's thread. Nothing for a key the window has no use for.
fn read_synced(key: &str) -> anyhow::Result<Option<SyncedSetting>> {
    if key == "language" {
        return Ok(Some(SyncedSetting::Language(CatalogWriter::open(None)?.get_int("language", 0))));
    }
    if is_youtube_quality(key) {
        let store = IptvStore::open(None)?;
        let height = store.get_int(youtube::QUALITY_SETTING_KEY, 0)?;
        let fallback = if height > 0 { youtube::MAXIMUM_QUALITY } else { youtube::AUTOMATIC_QUALITY };
        let mode = store.get_int(youtube::QUALITY_MODE_SETTING_KEY, fallback)?;
        let codec = store.get_text(youtube::CODEC_SETTING_KEY, "")?;
        return Ok(Some(SyncedSetting::Youtube { height, mode, codec }));
    }
    match schema::find(key) {
        Some(setting) => Ok(Some(SyncedSetting::Stored(setting.key, as_int(&CatalogWriter::open(None)?.read(setting))))),
        None => Ok(None),
    }
}

impl AlptraApp {
    /// Started with the session: changes from the other devices come to the window as they are applied.
    pub(super) fn start_sync(&mut self, cx: &mut Context<Self>) {
        let (sender, mut applied) = futures::channel::mpsc::unbounded::<SyncApplied>();
        cx.spawn(async move |this, cx| {
            while let Some(news) = applied.next().await {
                if this.update(cx, |app, cx| app.sync_applied(news, cx)).is_err() {
                    return;
                }
            }
        })
        .detach();
        tv::work(
            cx,
            move || {
                let service = sync_service();
                service.on_applied(move |news| {
                    let _ = sender.unbounded_send(news.clone());
                });
                service.start();
            },
            |app, (), _| {
                app.sync.running = true;
                // What the window did while the service was being made.
                if app.sync.away {
                    sync_service().set_foreground(false);
                }
            },
        );
    }

    /// Brought to the front: a sync when the last is more than a minute old.
    pub(super) fn sync_window_activated(&mut self, window: &Window) {
        if !window.is_window_active() || self.quit_requested {
            return;
        }
        self.sync.away = false;
        if self.sync.running {
            sync_service().set_foreground(true);
        }
    }

    /// Minimised or hidden in the tray, the window is in the background to sync: unsent changes go at once,
    /// then it polls every five minutes.
    pub(super) fn update_sync_away(&mut self, minimised: bool) {
        if self.quit_requested {
            return;
        }
        let away = self.in_background || minimised;
        if away == self.sync.away {
            return;
        }
        self.sync.away = away;
        if self.sync.running {
            sync_service().set_foreground(!away);
        }
    }

    fn sync_applied(&mut self, applied: SyncApplied, cx: &mut Context<Self>) {
        if self.quit_requested {
            return;
        }
        if applied.lists_changed {
            let keep = self.tv.current.as_ref().map(|row| row.key.clone());
            self.reload_lists(keep, cx);
        }
        if applied.vod_changed || applied.profiles_changed {
            self.vod_continue_watching_changed(cx);
        }
        if applied.dish_changed {
            self.sync.reading_synced_dish = true;
            self.channels_changed(cx);
            self.sync.reading_synced_dish = false;
        }
        for key in applied.settings_changed {
            self.apply_synced_setting(key, cx);
        }
    }

    /// The satellite list changed here through the receiver -- a search, a TKGS reading -- rather than through a
    /// writer of the catalogue, which would have said so itself.
    pub(in crate::app) fn notify_sync_of_channel_list(&mut self) {
        if !self.sync.reading_synced_dish && self.sync.running {
            sync_service().notify_local_change();
        }
    }

    /// A setting another device changed, applied as the settings page would. What is only read when it is used
    /// needs nothing; opening on the last channel applies at the next start.
    fn apply_synced_setting(&mut self, key: String, cx: &mut Context<Self>) {
        tv::work(
            cx,
            move || (read_synced(&key), key),
            |app, (read, key), cx| match read {
                Ok(Some(SyncedSetting::Language(language))) => {
                    crate::i18n::set_language(crate::i18n::normalize(language));
                    app.apply_setting("language", language, cx);
                }
                Ok(Some(SyncedSetting::Youtube { height, mode, codec })) => {
                    youtube::set_maximum_height(height);
                    youtube::set_preferred_codec(&youtube::normalize_codec(Some(&codec)));
                    youtube::set_quality_mode(mode.clamp(youtube::AUTOMATIC_QUALITY, youtube::FIXED_QUALITY));
                    app.apply_setting(youtube::QUALITY_SETTING_KEY, height, cx);
                }
                Ok(Some(SyncedSetting::Stored(key, value))) => app.apply_setting(key, value, cx),
                Ok(None) => log::debug!("synced setting {key}: nothing in the window to apply"),
                Err(e) => log::info!("synced setting {key} not applied: {e}"),
            },
        );
    }

    pub(super) fn sync_running(&self) -> bool {
        self.sync.running
    }

    /// The sync as the program ends, when anything changed; never longer than a few seconds.
    pub(super) fn sync_exit_job(&self) -> impl FnOnce() + Send + 'static {
        let running = self.sync.running;
        move || {
            if running {
                sync_service().flush_on_exit(EXIT_BOUND);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn synced_values_as_numbers() {
        assert_eq!(as_int(&SettingValue::Bool(true)), 1);
        assert_eq!(as_int(&SettingValue::Int(-90)), -90);
        assert_eq!(as_int(&SettingValue::Text(" 12 ".into())), 12);
        assert_eq!(as_int(&SettingValue::Text("x".into())), 0);
    }

    #[test]
    fn youtube_quality_keys() {
        assert!(is_youtube_quality(youtube::QUALITY_SETTING_KEY));
        assert!(is_youtube_quality(youtube::CODEC_SETTING_KEY));
        assert!(is_youtube_quality(youtube::QUALITY_MODE_SETTING_KEY));
        assert!(!is_youtube_quality("language"));
    }
}
