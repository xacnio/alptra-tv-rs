//! Films and series from the providers' VOD catalogues: the page, and playback with resume positions.

mod catalogue;
mod channel;
mod detail;
mod dialogs;
mod load;
pub(in crate::app) mod metadata;
mod page;
mod playback;
mod posters;
mod ramp;
mod text_field;
pub(in crate::app) use text_field::{TextField, Typed};
mod view;
mod watching;

use std::collections::HashSet;
use std::sync::Arc;

use futures::channel::mpsc::UnboundedSender;
use futures::StreamExt;
use gpui::{AnyElement, Context, RenderImage, Window};

pub(super) use catalogue::fold;

use super::rows::Row;
use super::seek::SeekOwner;
use super::AlptraApp;
use crate::theme::Palette;

#[derive(Default)]
pub struct Vod {
    /// The page is shown over the window.
    pub open: bool,
    /// The page, kept as it was while a film plays over it.
    page: Option<page::Page>,
    /// The channel actually playing when browsing began, restarted on the way back.
    return_channel: Option<Row>,
    /// The page is returning from a film: same visit, the return channel kept.
    opened_from_playback: bool,
    playing: Option<playback::VodPlaying>,
    /// The panel beside the playing title.
    watching: Option<watching::Watching>,
    watching_serial: u64,
    /// Bumped on every open and close, so pending results for one visit are not used for another.
    open_generation: u64,
    posters: posters::Posters,
    metadata_started: bool,
    metadata_sink: Option<UnboundedSender<metadata::Progress>>,
    refreshing_language: HashSet<String>,
    ramp: ramp::Ramp,
    /// Keyboard focus moves to the page, or back to the window, on the next frame.
    focus_page: bool,
    focus_window: bool,
    /// The title bar search's catalogue index: every title's folded name, loaded once in the background.
    quick: Option<std::rc::Rc<QuickIndex>>,
    quick_reading: bool,
    /// A title chosen in the title bar search, opened once the page has its catalogue.
    pending_title: Option<QuickTitle>,
    /// A category chosen there: films (true) or series, and its name.
    pending_category: Option<(bool, String)>,
}

pub struct QuickIndex {
    catalogue: std::sync::Arc<alptra_engine::iptv::xtream::XtreamVodCatalogue>,
    movies: Vec<String>,
    series: Vec<String>,
    /// Each category: films (true) or series, name, folded name, and title count.
    categories: Vec<(bool, String, String, usize)>,
}

fn categories_of<'a>(movie: bool, names: impl Iterator<Item = &'a str>) -> Vec<(bool, String, String, usize)> {
    let mut counts: std::collections::BTreeMap<&str, usize> = std::collections::BTreeMap::new();
    for name in names.filter(|n| !n.trim().is_empty()) {
        *counts.entry(name).or_default() += 1;
    }
    counts.into_iter().map(|(name, count)| (movie, name.to_owned(), catalogue::fold(name), count)).collect()
}

/// A film or series found by the title bar search.
#[derive(Clone, Debug)]
pub struct QuickTitle {
    pub movie: bool,
    pub id: String,
    pub source: i64,
    pub name: String,
    pub year: String,
    pub category: String,
}

impl AlptraApp {
    /// Films and series whose names contain `query`, at most `limit` of each, prefix matches first. The catalogue
    /// is loaded in the background the first time; until then there are none.
    pub(super) fn vod_quick_titles(&mut self, query: &str, limit: usize, cx: &mut Context<Self>) -> Vec<QuickTitle> {
        let query = catalogue::fold(query.trim());
        if query.is_empty() {
            return Vec::new();
        }
        self.vod_read_quick_index(cx);
        let Some(index) = self.vod.quick.clone() else { return Vec::new() };
        let pick = |folded: &[String]| {
            let mut found: Vec<(bool, usize, usize)> = folded
                .iter()
                .enumerate()
                .filter(|(_, name)| name.contains(&query))
                .take(400)
                .map(|(i, name)| (!name.starts_with(&query), name.len(), i))
                .collect();
            found.sort();
            found.into_iter().take(limit).map(|(_, _, i)| i).collect::<Vec<_>>()
        };
        let mut titles = Vec::new();
        for i in pick(&index.movies) {
            let m = &index.catalogue.movies[i];
            titles.push(QuickTitle { movie: true, id: m.id.clone(), source: m.source_id, name: m.name.clone(), year: m.year.clone(), category: m.category.clone() });
        }
        for i in pick(&index.series) {
            let s = &index.catalogue.series[i];
            titles.push(QuickTitle { movie: false, id: s.id.clone(), source: s.source_id, name: s.name.clone(), year: s.year.clone(), category: s.category.clone() });
        }
        titles
    }

    /// Film and series categories whose names contain `query`: films (true) or series, name, count.
    pub(super) fn vod_quick_categories(&mut self, query: &str, limit: usize) -> Vec<(bool, String, usize)> {
        let query = catalogue::fold(query.trim());
        let Some(index) = self.vod.quick.clone().filter(|_| !query.is_empty()) else { return Vec::new() };
        let mut found: Vec<_> = index.categories.iter().filter(|(_, _, folded, _)| folded.contains(&query)).collect();
        found.sort_by_key(|(_, _, folded, count)| (!folded.starts_with(&query), std::cmp::Reverse(*count)));
        found.into_iter().take(limit).map(|(movie, name, _, count)| (*movie, name.clone(), *count)).collect()
    }

    /// A category chosen in the title bar search: opens the page on its grid.
    pub(super) fn vod_show_category(&mut self, movie: bool, name: String, cx: &mut Context<Self>) {
        self.vod.pending_category = Some((movie, name));
        if !self.vod.open {
            self.vod_set_page_visible(true, false, cx);
        }
        self.vod_open_pending_title(cx);
    }

    /// Starts loading the title bar search index, once.
    pub(super) fn vod_read_quick_index(&mut self, cx: &mut Context<Self>) {
        if self.vod.quick.is_some() || self.vod.quick_reading {
            return;
        }
        let sources = load::vod_sources(&self.tv.lists.sources);
        if sources.is_empty() {
            return;
        }
        self.vod.quick_reading = true;
        super::tv::work(
            cx,
            move || {
                let data = std::panic::catch_unwind(move || load::page_data(&sources)).ok()?;
                let catalogue = data.catalogue;
                let movies = catalogue.movies.iter().map(|m| catalogue::fold(&m.name)).collect();
                let series = catalogue.series.iter().map(|s| catalogue::fold(&s.name)).collect();
                let mut categories = categories_of(true, catalogue.movies.iter().map(|m| m.category.as_str()));
                categories.extend(categories_of(false, catalogue.series.iter().map(|s| s.category.as_str())));
                Some(QuickIndex { catalogue, movies, series, categories })
            },
            |app, index, cx| {
                app.vod.quick_reading = false;
                app.vod.quick = index.map(std::rc::Rc::new);
                cx.notify();
            },
        );
    }

    /// A title chosen in the title bar search: opens the page with its info screen.
    pub(super) fn vod_show_title(&mut self, title: QuickTitle, cx: &mut Context<Self>) {
        self.vod.pending_title = Some(title);
        if !self.vod.open {
            self.vod_set_page_visible(true, false, cx);
        }
        self.vod_open_pending_title(cx);
    }

    /// Opens the title waiting for the page's catalogue once it is loaded.
    pub(super) fn vod_open_pending_title(&mut self, cx: &mut Context<Self>) {
        let Some(catalogue) = self.vod.page.as_ref().and_then(|p| p.catalogue()) else { return };
        if let Some((movie, name)) = self.vod.pending_category.take() {
            if let Some(page) = self.vod.page.as_mut() {
                page.detail = None;
            }
            self.vod_set_tab(if movie { catalogue::Tab::Movies } else { catalogue::Tab::Series }, cx);
            self.vod_open_category(name, cx);
        }
        let Some(title) = self.vod.pending_title.take() else { return };
        if title.movie {
            if let Some(index) = catalogue.movies.iter().position(|m| m.id == title.id && m.source_id == title.source) {
                self.vod_open_movie(index, cx);
            }
        } else if let Some(index) = catalogue.series.iter().position(|s| s.id == title.id && s.source_id == title.source) {
            self.vod_open_series(index, cx);
        }
    }

    /// The title bar button: opens the page, or closes it back to TV when open.
    pub(super) fn open_films(&mut self, cx: &mut Context<Self>) {
        if self.vod.open {
            self.vod_return_to_tv_from_page(cx);
        } else {
            self.vod_set_page_visible(true, true, cx);
        }
    }

    /// The page over the window while open.
    pub(super) fn films_page(&mut self, palette: &Palette, window: &mut Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        if std::mem::take(&mut self.vod.focus_window) {
            window.focus(&self.tv.focus);
        }
        if !self.vod.open {
            return None;
        }
        if std::mem::take(&mut self.vod.focus_page) {
            if let Some(page) = &self.vod.page {
                window.focus(&page.focus);
            }
        }
        Some(self.vod_page_view(palette, window, cx))
    }

    /// Whether the title bar shows the films buttons instead of the TV ones.
    pub(super) fn vod_title_mode(&self) -> bool {
        self.vod.open || self.vod.playing.is_some()
    }

    /// Shows or hides the page. With `destroy` it is dropped and reloaded next time; otherwise it is kept so
    /// returning from a film restores the scroll, tab and filters.
    pub(super) fn vod_set_page_visible(&mut self, visible: bool, destroy: bool, cx: &mut Context<Self>) {
        if visible == self.vod.open {
            return;
        }
        if visible {
            if !self.vod.opened_from_playback {
                self.vod.return_channel = if self.tv.playing() { self.tv.current.clone() } else { None };
            }
            self.vod.opened_from_playback = false;
            self.close_menu(cx);
            // The guide draws over the page; left open, the page would be hidden beneath it.
            self.set_guide_visible(false, cx);
            self.set_recordings_page_visible(false, cx);
            self.stop_television_for_page(cx);
        }
        self.vod.open = visible;
        if visible {
            self.start_poster_readers(cx);
            if self.vod.page.is_none() {
                self.vod.page = Some(page::Page::new(cx));
                self.vod_load_page(cx);
            }
            self.vod.posters.forget_failures();
            log::info!("vod page opened");
        } else if destroy {
            self.vod_drop_page(cx);
            self.vod.return_channel = None;
            log::info!("vod page closed");
        } else {
            log::info!("vod page hidden, kept as it was");
        }
        self.vod.focus_page = visible;
        self.vod.focus_window = !visible;
        self.fit_window_shape(cx);
        cx.notify();
    }

    /// Drops the page for good, including its posters.
    pub(super) fn vod_drop_page(&mut self, cx: &mut Context<Self>) {
        if self.vod.page.take().is_some() {
            self.vod.posters.cancel_waiting();
            let images = self.vod.posters.clear();
            release_images(images, cx);
        }
    }

    /// Browsing stops the channel on screen before the page covers it, so its audio and connection don't continue
    /// unseen.
    fn stop_television_for_page(&mut self, cx: &mut Context<Self>) {
        if self.vod.playing.is_some() || !(self.tv.playing() || self.tv.opening) {
            return;
        }
        self.tv.next_generation();
        self.leave_owned_media(cx);
        self.drop_player();
        self.tv.opening = false;
        self.tv.paused = false;
        self.tv.picture_ready = false;
        self.tv.hold_panel = false;
        log::info!("vod catalogue: television playback stopped");
    }

    /// The page's way back to TV: only the channel actually playing when it opened restarts.
    pub(super) fn vod_return_to_tv_from_page(&mut self, cx: &mut Context<Self>) {
        if !self.vod.open {
            return;
        }
        let channel = self.vod.return_channel.take();
        self.vod_set_page_visible(false, true, cx);
        self.vod_return_to_television(channel, "vod catalogue back", cx);
    }

    /// Like app start: the channel reopens only when the settings say to open the last channel; otherwise the
    /// window is left with no channel playing.
    fn vod_return_to_television(&mut self, channel: Option<Row>, reason: &'static str, cx: &mut Context<Self>) {
        log::info!("{reason}");
        match channel {
            Some(row) if self.tv.settings.open_last_channel => self.open_channel(row, "vod", cx),
            _ => {
                self.tv.current = None;
                self.tv.selected = None;
                self.tv.opening = false;
                self.tv.hold_panel = false;
                self.show_idle_banner();
            }
        }
        cx.notify();
    }

    fn start_poster_readers(&mut self, cx: &mut Context<Self>) {
        let Some(mut results) = self.vod.posters.start() else { return };
        cx.spawn(async move |this, cx| {
            while let Some(first) = results.next().await {
                // Batch what arrives within a frame into one redraw.
                cx.background_executor().timer(std::time::Duration::from_millis(16)).await;
                let mut batch = vec![first];
                while let Ok(more) = results.try_recv() {
                    batch.push(more);
                }
                let alive = this.update(cx, |app, cx| {
                    let mut gone = Vec::new();
                    for (key, image) in batch {
                        gone.extend(app.vod.posters.arrived(key, image));
                    }
                    for image in gone {
                        cx.drop_image(image, None);
                    }
                    cx.notify();
                });
                if alive.is_err() {
                    return;
                }
            }
        })
        .detach();
    }

    /// Starts filling cached TMDB and OMDb matches once the accounts are known; `again` comes from the settings.
    pub(in crate::app) fn start_vod_metadata_cache(&mut self, again: bool, cx: &mut Context<Self>) {
        if again {
            self.vod.metadata_started = false;
        }
        if self.vod.metadata_started {
            return;
        }
        let sources = load::vod_sources(&self.tv.lists.sources);
        if sources.is_empty() {
            return;
        }
        self.vod.metadata_started = true;
        let sink = self.metadata_sink(cx);
        crate::app::tv::detach("vod-metadata-start", move || {
            let catalogue = load::shared_catalogue(&sources);
            let send: Arc<dyn Fn(metadata::Progress) + Send + Sync> = Arc::new(move |progress| {
                let _ = sink.unbounded_send(progress);
            });
            metadata::start(catalogue, send);
        });
    }

    /// Progress channel for the rating pass; the page reloads ratings as it goes.
    fn metadata_sink(&mut self, cx: &mut Context<Self>) -> UnboundedSender<metadata::Progress> {
        if let Some(sink) = &self.vod.metadata_sink {
            return sink.clone();
        }
        let (sink, mut progress) = futures::channel::mpsc::unbounded::<metadata::Progress>();
        self.vod.metadata_sink = Some(sink.clone());
        cx.spawn(async move |this, cx| {
            while let Some(news) = progress.next().await {
                let complete = !news.running && news.state == "Complete";
                if this.update(cx, |app, cx| app.vod_reread_ratings(complete, cx)).is_err() {
                    return;
                }
            }
        })
        .detach();
        sink
    }

    pub(super) fn vod_seek(&mut self, seconds: f64, cx: &mut Context<Self>) {
        self.vod_seek_to(seconds, cx);
    }

    /// Shift+Left/Right: 10 seconds per press, cumulative, accelerating while held; one seek on release.
    pub(super) fn vod_seek_key(&mut self, direction: i32, held: bool, cx: &mut Context<Self>) {
        self.vod_ramp_key(direction, held, cx);
    }

    pub(super) fn vod_player_event(&mut self, event: &alptra_player::Event, cx: &mut Context<Self>) -> bool {
        self.vod_playback_event(event, cx)
    }

    /// Another channel opens: the film's position is saved, its chrome removed, and the kept page dropped.
    pub(super) fn vod_leave(&mut self, cx: &mut Context<Self>) {
        if self.vod.playing.is_some() {
            self.vod_leave_chrome(false, cx);
            self.vod.watching = None;
            self.tv.sidebar_visible = true;
            self.vod_drop_page(cx);
            self.vod.return_channel = None;
        }
        self.release_timeline(SeekOwner::Vod);
    }
}

/// Releases decoded posters from the window's atlas once the current frame is done with them.
fn release_images(images: Vec<Arc<RenderImage>>, cx: &mut Context<AlptraApp>) {
    if images.is_empty() {
        return;
    }
    cx.defer(move |cx| {
        for image in images {
            cx.drop_image(image, None);
        }
    });
}
