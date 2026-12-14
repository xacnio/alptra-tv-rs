//! Prefetch for a playlist channel hovered or keyboard-focused in the list: its current video's URLs are
//! resolved early, hiding yt-dlp's delay. Sparingly, since YouTube rate-limits: one at a time, a few seconds
//! apart, and never for what is already cached.

use std::time::{Duration, Instant};

use alptra_engine::iptv::store::IptvStore;
use alptra_engine::iptv::{youtube, youtube_schedule};
use chrono::Utc;
use gpui::Context;

use super::super::tv;
use super::{AlptraApp, Asked};

/// How long a row must be hovered before its video is resolved.
const WARM_AFTER: Duration = Duration::from_millis(450);
/// Minimum time between two requests.
const WARM_APART: Duration = Duration::from_secs(3);

#[derive(Default)]
pub struct Warm {
    row: Option<String>,
    serial: u64,
    busy: bool,
    at: Option<Instant>,
}

/// The video a channel opened now would play: the next one when the current one is nearly over.
pub fn video_to_warm(state: &alptra_engine::iptv::store::YoutubeChannelState) -> Option<String> {
    if state.videos.is_empty() {
        return None;
    }
    let now = Utc::now();
    let spot = youtube_schedule::locate(&state.videos, youtube_schedule::effective_epoch(state, now), now);
    let index = if spot.left < 3.0 { (spot.index + 1) % state.videos.len() } else { spot.index };
    Some(state.videos[index].id.clone())
}

impl AlptraApp {
    /// A list row hovered or reached with the keys; None when the pointer leaves.
    pub(in crate::app) fn youtube_warm_soon(&mut self, key: Option<String>, cx: &mut Context<Self>) {
        let warm = &mut self.youtube.warm;
        if warm.row == key {
            return;
        }
        warm.serial += 1;
        warm.row = key;
        if warm.row.is_none() {
            return;
        }
        let serial = warm.serial;
        tv::after(cx, WARM_AFTER, move |app, cx| {
            if app.youtube.warm.serial == serial {
                app.warm_row(cx);
            }
        });
    }

    fn warm_ready(&self) -> bool {
        let warm = &self.youtube.warm;
        !self.youtube.limited() && !warm.busy && warm.at.is_none_or(|at| at.elapsed() >= WARM_APART)
    }

    fn warm_row(&mut self, cx: &mut Context<Self>) {
        let Some(key) = self.youtube.warm.row.clone() else { return };
        if !self.warm_ready() || self.tv.current.as_ref().is_some_and(|c| c.key == key) {
            return;
        }
        let Some(row) = self.tv.visible.iter().find(|r| r.key == key) else { return };
        let Some(playlist_id) = row.iptv.as_ref().and_then(|c| youtube::stream_playlist(&c.stream_url)) else { return };
        self.youtube.warm.busy = true;
        let id = playlist_id.clone();
        tv::work(
            cx,
            move || -> anyhow::Result<Option<String>> {
                let state = IptvStore::open(None)?.youtube_channel(&id)?;
                Ok(state.as_ref().and_then(video_to_warm))
            },
            move |app, video, cx| {
                app.youtube.warm.busy = false;
                let video = match video {
                    Ok(Some(video)) => video,
                    Ok(None) => return,
                    Err(e) => {
                        log::info!("youtube warm: {playlist_id} could not be read: {e}");
                        return;
                    }
                };
                let known = match app.youtube.asked.get(&video) {
                    Some(Asked::Waiting(..)) => true,
                    Some(Asked::Ready(media)) => alptra_engine::iptv::youtube_cache::still_good(media, Utc::now()),
                    None => false,
                };
                if known || app.youtube.refused.contains(&video) || !app.warm_ready() {
                    return;
                }
                app.youtube.warm.busy = true;
                app.youtube.warm.at = Some(Instant::now());
                let began = Instant::now();
                app.with_media(
                    &video.clone(),
                    move |app, result, _| {
                        app.youtube.warm.busy = false;
                        match result {
                            Ok(media) => log::info!(
                                "youtube warm: {video} of {playlist_id} ready in {} ms{}",
                                began.elapsed().as_millis(),
                                if media.cached { " (kept)" } else { "" }
                            ),
                            Err(e) => log::info!("youtube warm: {video} of {playlist_id} could not be read: {}", e.spelled),
                        }
                    },
                    cx,
                );
            },
        );
    }
}
