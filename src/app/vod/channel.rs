//! Builds a round-the-clock channel from films and episodes picked on the page, or adds them to an existing one.

use std::collections::HashSet;

use alptra_engine::iptv::movie_channel_client;
use alptra_engine::iptv::movie_channels;
use alptra_engine::iptv::store::{IptvStore, MovieChannelItemInput, MovieChannelState, MOVIE_CHANNEL_GUIDE_PREFIX};
use alptra_engine::iptv::xtream::XtreamClient;
use alptra_engine::iptv::IptvSource;
use gpui::Context;

use super::catalogue::{self, MovieChannelSource};
use super::load;
use crate::app::tv::{self, Severity};
use crate::app::AlptraApp;
use crate::i18n::{f, t};

/// A unique channel id: the time and a counter, in hex.
fn new_channel_id() -> String {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos());
    format!("{:024x}{:08x}", nanos, NEXT.fetch_add(1, Ordering::SeqCst) as u32)
}

fn inputs(items: &[MovieChannelSource]) -> Vec<MovieChannelItemInput> {
    items
        .iter()
        .map(|item| MovieChannelItemInput {
            source_id: item.source_id,
            movie_id: item.id.clone(),
            extension: catalogue::movie_extension(&item.stream_url),
            content_kind: item.content_kind.clone(),
            title: item.title.clone(),
            poster_url: item.poster_url.clone(),
            seconds: item.seconds,
        })
        .collect()
}

/// Creates the channel (or adds to `existing`) and writes its guide; returns the channel's current state.
fn create(title: &str, items: &[MovieChannelSource], existing: &str) -> anyhow::Result<MovieChannelState> {
    let store = IptvStore::open(None)?;
    let movies = inputs(items);
    let state = if existing.is_empty() {
        let channel_id = new_channel_id();
        store.add_manual_channel(
            title,
            &movie_channel_client::channel_address(&channel_id),
            t("Movie and series channels"),
            &items[0].poster_url,
            "",
            &format!("{MOVIE_CHANNEL_GUIDE_PREFIX}{channel_id}"),
        )?;
        store.create_movie_channel(&channel_id, title, &movies, chrono::Utc::now())?
    } else {
        store.add_movie_channel_items(existing, &movies)?
    };
    movie_channels::write_guide(&store, &state)?;
    Ok(state)
}

/// Fills film durations the panel did not provide from each account's info endpoint; episodes get theirs when
/// first played.
fn heal_durations(channel_id: &str, sources: &[IptvSource]) -> anyhow::Result<()> {
    let store = IptvStore::open(None)?;
    let Some(state) = store.movie_channel(channel_id)? else { return Ok(()) };
    let wanted: HashSet<i64> = state.items.iter().map(|i| i.source_id).collect();
    let mut any = false;
    for source in sources.iter().filter(|s| wanted.contains(&s.id)) {
        let client = XtreamClient::new(load::http(), &source.url, &source.username, &source.password);
        for item in state.items.iter().filter(|i| i.source_id == source.id && i.seconds <= 0 && !i.is_series_episode()) {
            match client.vod_movie_duration_seconds(&item.movie_id) {
                Ok(seconds) if seconds > 0 => {
                    store.update_movie_channel_item_seconds(channel_id, &item.item_id, seconds)?;
                    any = true;
                }
                Ok(_) => {}
                Err(e) => log::info!("movie channel: length of {} unavailable: {e}", item.title),
            }
        }
    }
    if any {
        if let Some(healed) = store.movie_channel(channel_id)? {
            movie_channels::write_guide(&store, &healed)?;
        }
    }
    Ok(())
}

impl AlptraApp {
    pub(super) fn vod_create_movie_channel(
        &mut self,
        title: String,
        items: Vec<MovieChannelSource>,
        existing: String,
        cx: &mut Context<Self>,
    ) {
        if items.is_empty() {
            return;
        }
        let sources = self.tv.lists.sources.clone();
        tv::work(
            cx,
            move || create(&title, &items, &existing),
            move |app, created, cx| match created {
                Ok(state) => {
                    app.reload_lists(None, cx);
                    app.notify_user(f("\"{0}\" ready", &[&state.title]), Severity::Informational, false, cx);
                    let channel_id = state.channel_id;
                    // Useful before the channel is watched, but not worth waiting for.
                    crate::app::tv::detach("worker", move || {
                        if let Err(e) = heal_durations(&channel_id, &sources) {
                            log::info!("movie channel: length pass failed: {e}");
                        }
                    });
                }
                Err(e) => {
                    log::info!("movie channel: could not be created: {e}");
                    app.notify_user(t("The channel could not be created").into(), Severity::Error, false, cx);
                }
            },
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn channel_ids_differ() {
        let a = new_channel_id();
        let b = new_channel_id();
        assert_ne!(a, b);
        assert_eq!(a.len(), 32);
    }
}
