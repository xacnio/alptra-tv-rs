//! Files the interface draws, compiled in.

use std::borrow::Cow;

use gpui::{AssetSource, Result, SharedString};

macro_rules! icons {
    ($($name:literal),* $(,)?) => {
        const ICONS: &[(&str, &[u8])] = &[
            $((concat!("icons/", $name, ".svg"), include_bytes!(concat!("../assets/icons/", $name, ".svg")))),*
        ];
    };
}

icons!(
    "add", "app-window", "arrow-down", "arrow-down-to-line", "arrow-left", "arrow-left-right", "arrow-up",
    "arrow-up-down", "arrow-up-to-line", "bookmark", "calendar", "captions", "check", "chevron-down",
    "chevron-left", "chevron-right", "chevron-up", "circle", "circle-alert", "circle-check", "circle-dot",
    "circle-help", "clapperboard", "clock", "cloud", "cloud-off", "copy", "crop-free", "crosshair", "delete-left",
    "delete-outline", "download", "explore", "external", "eye", "eye-off", "file", "file-text", "film", "filter",
    "filter-x", "folder", "forward-10", "gear", "globe", "gps-fixed", "hard-drive", "hash", "heart", "heart-fill",
    "heart-off", "history", "home", "info", "info-circle", "info-fill", "keyboard", "layers", "layout-grid",
    "link", "list", "list-ordered", "list-plus", "loader", "locate", "lock", "maximize", "md-fullscreen",
    "md-fullscreen-exit", "menu", "minimize", "minus", "monitor", "more-horizontal", "move", "music-note",
    "panel-left", "pause", "pencil", "pip", "play", "plus", "qr-code", "radio", "radio-tower", "record-dot",
    "refresh", "replay-10", "rotate-ccw", "satellite-dish", "save", "search", "share", "shuffle", "signal",
    "skip-back", "skip-forward", "sliders", "sparkles", "star", "star-fill", "stop", "sync", "tag", "text-cursor",
    "trash", "tv", "upload", "videocam", "volume-down", "volume-off", "volume-up", "warning", "win-close",
    "win-max", "win-min", "win-restore", "x", "youtube", "zap", "palette", "image", "message-circle", "teletext",
);

macro_rules! tour {
    ($($name:literal),* $(,)?) => {
        /// The pictures of the interface the tour shows, a slide and a language each.
        const TOUR: &[(&str, &[u8])] = &[
            $((concat!("tour/", $name, ".webp"), include_bytes!(concat!("../assets/tour/", $name, ".webp")))),*
        ];
    };
}

tour!("all-list-de", "all-list-en", "all-list-tr", "ambient-de", "ambient-en", "ambient-tr", "backup-de", "backup-en", "backup-tr", "channel-list-de", "channel-list-en", "channel-list-tr", "customise-de", "customise-en", "customise-tr", "effects-de", "effects-en", "effects-tr", "guide-de", "guide-en", "guide-tr", "keyboard-de", "keyboard-en", "keyboard-tr", "manager-de", "manager-en", "manager-tr", "movie-channels-de", "movie-channels-en", "movie-channels-tr", "multi-view-de", "multi-view-en", "multi-view-tr", "my-lists-de", "my-lists-en", "my-lists-tr", "picture-de", "picture-en", "picture-tr", "platforms-de", "platforms-en", "platforms-tr", "playlists-de", "playlists-en", "playlists-tr", "radio-de", "radio-en", "radio-tr", "recordings-de", "recordings-en", "recordings-tr", "remote-device-de", "remote-device-en", "remote-device-tr", "satellite-de", "satellite-en", "satellite-tr", "setup-de", "setup-en", "setup-tr", "sound-subtitles-de", "sound-subtitles-en", "sound-subtitles-tr", "timeshift-de", "timeshift-en", "timeshift-tr", "vod-de", "vod-en", "vod-tr", "welcome-de", "welcome-en", "welcome-tr", "youtube-de", "youtube-en", "youtube-tr");

fn find(path: &str) -> Option<&'static [u8]> {
    ICONS.iter().chain(TOUR).find(|(name, _)| *name == path).map(|(_, bytes)| *bytes)
}

/// Whether a file is compiled in.
pub fn has(path: &str) -> bool {
    find(path).is_some()
}

pub const LOGO: &[u8] = include_bytes!("../assets/alptra-logo.png");

/// The interface typeface (SIL Open Font License, see assets/fonts).
pub const FONT: &[u8] = include_bytes!("../assets/fonts/Manrope.ttf");

pub struct Assets;

impl AssetSource for Assets {
    fn load(&self, path: &str) -> Result<Option<Cow<'static, [u8]>>> {
        Ok(find(path).map(Cow::Borrowed))
    }

    fn list(&self, path: &str) -> Result<Vec<SharedString>> {
        Ok(ICONS
            .iter()
            .chain(TOUR)
            .filter(|(name, _)| name.starts_with(path))
            .map(|(name, _)| SharedString::from(*name))
            .collect())
    }
}
