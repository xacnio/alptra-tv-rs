//! Films page state and control actions: tabs, home shelves and featured slider, the flat grid for a search,
//! category or shelf "More", the advanced search, picking films for a channel, and opening a film or series.

use std::collections::{BTreeSet, HashMap};
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use alptra_engine::iptv::store::{MovieChannelState, TmdbCacheEntry, VodProgressEntry};
use alptra_engine::iptv::xtream::{XtreamVodCatalogue, XtreamVodEpisode};
use gpui::{Context, FocusHandle, Pixels, Point, ScrollHandle, UniformListScrollHandle, Window};

use super::catalogue::{self, Card, CategoryTile, Ratings, Shelf, Shuffle, Tab, VodPlayable};
use super::load::{self, MovieMeta, PageData};
use super::text_field::TextField;
use crate::app::tv;
use crate::app::AlptraApp;
use crate::i18n::{f, t};

/// Search debounce after the last key.
const SEARCH_PAUSE: Duration = Duration::from_millis(180);
/// Featured slider auto-advance interval.
const HERO_STEP: Duration = Duration::from_secs(7);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    Loading,
    Failed,
    Ready,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Home,
    Grid,
}

pub struct Data {
    pub catalogue: Arc<XtreamVodCatalogue>,
    pub ratings: Ratings,
    pub progress: Vec<VodProgressEntry>,
    pub show_unverified: bool,
}

/// Advanced search options.
pub struct AdvancedSearch {
    pub metadata: HashMap<String, TmdbCacheEntry>,
    pub genres: Vec<String>,
    pub genre: Option<String>,
    pub rating: usize,
    pub from: TextField,
    pub to: TextField,
}

pub struct MovieDetail {
    pub movie: usize,
    pub meta: MovieMeta,
    /// TMDB's original English overview, once fetched.
    pub original: Option<String>,
    pub showing_original: bool,
    pub translating: bool,
    pub revision: u64,
}

impl MovieDetail {
    pub fn overview_is_tmdb(&self) -> bool {
        self.meta.tmdb.as_ref().is_some_and(|m| !m.overview.trim().is_empty())
    }

    pub fn raw_genres(&self) -> String {
        match (&self.meta.tmdb, &self.meta.omdb) {
            (Some(tmdb), _) if !tmdb.genres.trim().is_empty() => tmdb.genres.clone(),
            (_, Some(omdb)) => omdb.genres.clone(),
            _ => String::new(),
        }
    }

    /// The overview in the interface language: TMDB's when available, else the provider's.
    pub fn translated(&self, description: &str) -> String {
        match &self.meta.tmdb {
            Some(tmdb) if !tmdb.overview.trim().is_empty() => tmdb.overview.clone(),
            _ => description.to_owned(),
        }
    }
}

pub struct SeriesDetail {
    pub series: usize,
    /// None while loading.
    pub episodes: Option<Vec<XtreamVodEpisode>>,
    pub failed: bool,
    pub season: i32,
    pub serial: u64,
    /// Last layout of the episode rows, so rows out of view can be empty placeholders.
    pub places: crate::app::ui::RowPlaces,
}

impl SeriesDetail {
    pub fn seasons(&self) -> Vec<i32> {
        let mut seasons: Vec<i32> = self.episodes.iter().flatten().map(|e| e.season).collect();
        seasons.sort_unstable();
        seasons.dedup();
        seasons
    }
}

// Only one detail is open at a time; boxing the film variant gains nothing.
#[allow(clippy::large_enum_variant)]
pub enum Detail {
    Movie(MovieDetail),
    Series(SeriesDetail),
}

/// A dropdown open on the page.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Popup {
    Category(Point<Pixels>),
    Genre(Point<Pixels>),
    Rating(Point<Pixels>),
    ProviderCategory(Point<Pixels>),
}

pub struct SeasonChoice {
    pub season: i32,
    pub episodes: usize,
    pub chosen: bool,
}

/// A dialog over the page.
pub enum Dialog {
    /// The film channels; None while loading.
    MovieChannels(Option<Vec<MovieChannelState>>),
    ChannelName(TextField),
    SeriesChannel { name: TextField, seasons: Vec<SeasonChoice> },
}

/// Films picked for a channel: a new one, or more for `channel_id`.
pub struct Selection {
    pub channel_id: Option<String>,
    pub chosen: BTreeSet<usize>,
}

pub struct Page {
    pub status: Status,
    pub data: Option<Data>,
    pub tab: Tab,
    pub mode: Mode,
    pub search: TextField,
    pub query: String,
    pub search_serial: u64,
    pub category: String,
    pub shelves: Vec<Shelf>,
    pub shelf_offsets: Vec<f32>,
    pub hero: Vec<Card>,
    pub hero_index: usize,
    pub hero_serial: u64,
    pub hero_hovered: bool,
    pub tiles: Vec<CategoryTile>,
    /// The tab's categories with counts, for the side panel.
    pub categories: Vec<(String, usize)>,
    /// Title count per category name, for the shelves.
    pub category_sizes: HashMap<String, usize>,
    /// The tab's categories in dropdown order, computed on first open.
    pub category_names: Option<Rc<Vec<String>>>,
    pub grid: Rc<Vec<Card>>,
    /// Search and featured-pick keys, with the catalogue and tab they were computed for.
    search_keys: Option<Rc<catalogue::SearchKeys>>,
    pub grid_scroll: UniformListScrollHandle,
    pub home_scroll: ScrollHandle,
    pub side_scroll: ScrollHandle,
    pub advanced: Option<AdvancedSearch>,
    pub selection: Option<Selection>,
    pub detail: Option<Detail>,
    pub popup: Option<Popup>,
    pub dialog: Option<Dialog>,
    pub focus: FocusHandle,
    pub serial: u64,
    pub ratings_reading: bool,
}

impl Page {
    pub fn new(cx: &mut gpui::App) -> Self {
        Self {
            status: Status::Loading,
            data: None,
            tab: Tab::Movies,
            mode: Mode::Home,
            search: TextField::new("", cx),
            query: String::new(),
            search_serial: 0,
            category: String::new(),
            shelves: Vec::new(),
            shelf_offsets: Vec::new(),
            hero: Vec::new(),
            hero_index: 0,
            hero_serial: 0,
            hero_hovered: false,
            tiles: Vec::new(),
            categories: Vec::new(),
            category_sizes: HashMap::new(),
            category_names: None,
            grid: Rc::new(Vec::new()),
            search_keys: None,
            grid_scroll: UniformListScrollHandle::new(),
            home_scroll: ScrollHandle::new(),
            side_scroll: ScrollHandle::new(),
            advanced: None,
            selection: None,
            detail: None,
            popup: None,
            dialog: None,
            focus: cx.focus_handle(),
            serial: 0,
            ratings_reading: false,
        }
    }

    pub fn catalogue(&self) -> Option<Arc<XtreamVodCatalogue>> {
        self.data.as_ref().map(|d| d.catalogue.clone())
    }

    /// The count beside the tabs: the tab's on the home screen, the grid's when filtered.
    pub fn count_text(&self) -> String {
        let Some(data) = &self.data else { return String::new() };
        let count = match self.mode {
            Mode::Grid => self.grid.len(),
            Mode::Home if self.tab == Tab::Movies => data.catalogue.movies.len(),
            Mode::Home => data.catalogue.series.len(),
        };
        catalogue::count_text(count)
    }

    /// Keys for the shown catalogue and tab, cached while they stay the same.
    fn search_keys(&mut self) -> Rc<catalogue::SearchKeys> {
        let catalogue = self.data.as_ref().map(|d| d.catalogue.clone()).unwrap_or_default();
        match &self.search_keys {
            Some(keys) if keys.is_for(&catalogue, self.tab) => keys.clone(),
            _ => {
                let keys = Rc::new(catalogue::SearchKeys::new(catalogue, self.tab));
                self.search_keys = Some(keys.clone());
                keys
            }
        }
    }

    pub fn selected_count(&self) -> usize {
        self.selection.as_ref().map_or(0, |s| s.chosen.len())
    }
}

impl AlptraApp {
    pub(super) fn vod_page(&mut self) -> Option<&mut Page> {
        self.vod.page.as_mut()
    }

    /// "Continue watching" changed (another device, or a profile chosen in settings): rebuild the shelves.
    pub(in crate::app) fn vod_continue_watching_changed(&mut self, cx: &mut Context<Self>) {
        let Some(page) = self.vod.page.as_ref().filter(|page| page.data.is_some()) else { return };
        let serial = page.serial;
        tv::work(cx, load::progress, move |app, progress, cx| {
            let Some(page) = app.vod.page.as_mut().filter(|page| page.serial == serial) else { return };
            let Some(data) = page.data.as_mut() else { return };
            data.progress = progress;
            app.vod_build_home(cx);
        });
    }

    /// Loads the catalogue and shows it.
    pub(super) fn vod_load_page(&mut self, cx: &mut Context<Self>) {
        let Some(page) = self.vod.page.as_mut() else { return };
        page.status = Status::Loading;
        page.serial += 1;
        let serial = page.serial;
        let sources = load::vod_sources(&self.tv.lists.sources);
        tv::work(
            cx,
            move || std::panic::catch_unwind(move || load::page_data(&sources)).ok(),
            move |app, data: Option<PageData>, cx| {
                let Some(page) = app.vod.page.as_mut().filter(|p| p.serial == serial) else { return };
                let Some(data) = data else {
                    log::info!("vod: the catalogue could not be read");
                    page.status = Status::Failed;
                    cx.notify();
                    return;
                };
                page.data = Some(Data {
                    catalogue: data.catalogue,
                    ratings: data.ratings,
                    progress: data.progress,
                    show_unverified: data.show_unverified,
                });
                page.status = Status::Ready;
                app.vod_build_home(cx);
                app.vod_show_home(cx);
                app.vod_open_pending_title(cx);
                // Starts the rating pass if not running: it needs the catalogue just loaded.
                app.start_vod_metadata_cache(false, cx);
            },
        );
        cx.notify();
    }

    /// Builds the shelves, featured slider and category tiles from the catalogue and tab.
    pub(super) fn vod_build_home(&mut self, cx: &mut Context<Self>) {
        self.vod.posters.forget_failures();
        let Some(page) = self.vod.page.as_mut() else { return };
        let Some(data) = &page.data else { return };
        page.shelves = catalogue::shelves(&data.catalogue, page.tab, &data.progress);
        page.shelf_offsets = vec![0.0; page.shelves.len()];
        page.tiles = catalogue::category_tiles(&data.catalogue, page.tab);
        page.categories = catalogue::category_counts(&data.catalogue, page.tab);
        page.category_sizes = page.categories.iter().cloned().collect();
        page.category_names = None;
        self.vod_build_hero(cx);
        cx.notify();
    }

    /// A few random titles, none already in "Continue watching"; auto-advancing.
    pub(super) fn vod_build_hero(&mut self, cx: &mut Context<Self>) {
        let Some(page) = self.vod.page.as_mut() else { return };
        let Some(data) = &page.data else { return };
        let watching = catalogue::watching_keys(&data.progress);
        let catalogue = data.catalogue.clone();
        let keys = page.search_keys();
        page.hero = catalogue::hero_pick(&catalogue, page.tab, &watching, &mut Shuffle::from_clock(), keys.hero_keys());
        page.hero_index = 0;
        page.hero_serial += 1;
        let serial = page.hero_serial;
        if page.hero.len() > 1 {
            self.vod_hero_timer(serial, cx);
        }
    }

    fn vod_hero_timer(&mut self, serial: u64, cx: &mut Context<Self>) {
        tv::after(cx, HERO_STEP, move |app, cx| {
            let Some(page) = app.vod.page.as_mut().filter(|p| p.hero_serial == serial) else { return };
            if !page.hero_hovered && app.vod.open && page.mode == Mode::Home && page.detail.is_none() {
                page.hero_index = (page.hero_index + 1) % page.hero.len().max(1);
                cx.notify();
            }
            app.vod_hero_timer(serial, cx);
        });
    }

    pub(super) fn vod_hero_step(&mut self, delta: i32, cx: &mut Context<Self>) {
        let Some(page) = self.vod_page() else { return };
        let count = page.hero.len() as i32;
        if count > 0 {
            page.hero_index = (page.hero_index as i32 + delta).rem_euclid(count) as usize;
            cx.notify();
        }
    }

    pub(super) fn vod_set_tab(&mut self, tab: Tab, cx: &mut Context<Self>) {
        let Some(page) = self.vod_page() else { return };
        page.tab = tab;
        page.advanced = None;
        page.search.text.clear();
        page.query.clear();
        page.popup = None;
        if tab != Tab::Movies {
            page.selection = None;
        }
        let loaded = page.data.is_some();
        if loaded {
            self.vod_build_home(cx);
        }
        self.vod_show_home(cx);
    }

    /// Home: every shelf and the categories below.
    pub(super) fn vod_show_home(&mut self, cx: &mut Context<Self>) {
        let Some(page) = self.vod_page() else { return };
        page.mode = Mode::Home;
        page.category.clear();
        cx.notify();
    }

    /// The flat grid, filtered to `category` (empty for none) and the search text.
    pub(super) fn vod_show_grid(&mut self, category: String, cx: &mut Context<Self>) {
        let Some(page) = self.vod_page() else { return };
        page.mode = Mode::Grid;
        page.category = category;
        page.popup = None;
        self.vod_apply_filter(cx);
    }

    /// The home link: clears the search and advanced search and goes home.
    pub(super) fn vod_go_home(&mut self, cx: &mut Context<Self>) {
        let Some(page) = self.vod_page() else { return };
        page.advanced = None;
        page.search.text.clear();
        page.query.clear();
        self.vod_show_home(cx);
    }

    /// A shelf's "More" or a category tile: the whole category in the grid.
    pub(super) fn vod_open_category(&mut self, category: String, cx: &mut Context<Self>) {
        let Some(page) = self.vod_page() else { return };
        page.search.text.clear();
        page.query.clear();
        self.vod_show_grid(category, cx);
    }

    pub(super) fn vod_apply_filter(&mut self, cx: &mut Context<Self>) {
        let Some(page) = self.vod.page.as_mut() else { return };
        if page.data.is_none() {
            cx.notify();
            return;
        }
        let keys = page.search_keys();
        let Some(data) = &page.data else { return };
        let advanced = page.advanced.as_ref().map(|a| catalogue::Advanced {
            metadata: &a.metadata,
            genre: a.genre.as_deref(),
            min_rating: catalogue::RATING_CHOICES.get(a.rating).and_then(|c| catalogue::rating_minimum(c)),
            from_year: catalogue::year_number(&a.from.text),
            to_year: catalogue::year_number(&a.to.text),
        });
        let cards = catalogue::grid_keyed(&data.catalogue, page.tab, &page.category, &page.query, advanced.as_ref(), &keys);
        page.grid = Rc::new(cards);
        page.grid_scroll = UniformListScrollHandle::new();
        cx.notify();
    }

    /// The search box changed: shows the grid once typing pauses, home when cleared.
    pub(super) fn vod_search_changed(&mut self, cx: &mut Context<Self>) {
        let Some(page) = self.vod_page() else { return };
        page.search_serial += 1;
        let serial = page.search_serial;
        cx.notify();
        tv::after(cx, SEARCH_PAUSE, move |app, cx| {
            let Some(page) = app.vod_page().filter(|p| p.search_serial == serial) else { return };
            page.query = page.search.text.trim().to_owned();
            app.vod_apply_search(cx);
        });
    }

    pub(super) fn vod_apply_search(&mut self, cx: &mut Context<Self>) {
        let Some(page) = self.vod_page() else { return };
        if !page.query.is_empty() || page.advanced.is_some() {
            let category = page.category.clone();
            self.vod_show_grid(category, cx);
        } else {
            self.vod_show_home(cx);
        }
    }

    /// Opens the advanced search: loads TMDB matches for its options, then shows the grid.
    pub(super) fn vod_open_advanced(&mut self, cx: &mut Context<Self>) {
        let Some(page) = self.vod_page() else { return };
        let kind = page.tab.kind();
        let serial = page.serial;
        tv::work(cx, move || load::search_metadata(kind), move |app, metadata, cx| {
            let Some(page) = app.vod.page.as_mut().filter(|p| p.serial == serial) else { return };
            let genres = catalogue::genres(&metadata);
            page.advanced = Some(AdvancedSearch {
                metadata,
                genres,
                genre: None,
                rating: 0,
                from: TextField::new("", cx),
                to: TextField::new("", cx),
            });
            page.category.clear();
            app.vod_show_grid(String::new(), cx);
        });
    }

    pub(super) fn vod_clear_advanced(&mut self, cx: &mut Context<Self>) {
        let Some(page) = self.vod_page() else { return };
        if let Some(advanced) = page.advanced.as_mut() {
            advanced.genre = None;
            advanced.rating = 0;
            advanced.from.text.clear();
            advanced.to.text.clear();
        }
        page.category.clear();
        self.vod_apply_filter(cx);
    }

    /// Backs out of a film, series or grid; false when there was nothing to back out of.
    pub(super) fn vod_try_go_back(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some(page) = self.vod_page() else { return false };
        if page.dialog.is_some() {
            page.dialog = None;
        } else if page.popup.is_some() {
            page.popup = None;
        } else if page.detail.is_some() {
            page.detail = None;
        } else if page.mode == Mode::Grid {
            page.search.text.clear();
            page.query.clear();
            self.vod_show_home(cx);
        } else {
            return false;
        }
        if let Some(page) = self.vod_page() {
            window.focus(&page.focus);
        }
        cx.notify();
        true
    }

    /// A card activated: marks a film while picking for a channel; otherwise "Continue watching" resumes, a film
    /// opens its info screen and a series its episodes.
    pub(super) fn vod_activate(&mut self, card: Card, cx: &mut Context<Self>) {
        let Some(page) = self.vod_page() else { return };
        if let (Some(selection), Card::Movie(index)) = (page.selection.as_mut(), &card) {
            if !selection.chosen.remove(index) {
                selection.chosen.insert(*index);
            }
            cx.notify();
            return;
        }
        match card {
            Card::Continue(card) => match (card.resume, card.series) {
                (Some(resume), _) => self.vod_watch(resume, cx),
                (None, Some(series)) => self.vod_open_series(series, cx),
                _ => {}
            },
            Card::Movie(index) => self.vod_open_movie(index, cx),
            Card::Series(index) => self.vod_open_series(index, cx),
        }
    }

    // --- film info screen ---

    pub(super) fn vod_open_movie(&mut self, index: usize, cx: &mut Context<Self>) {
        let Some(page) = self.vod_page() else { return };
        let Some(catalogue) = page.catalogue() else { return };
        if index >= catalogue.movies.len() {
            return;
        }
        page.serial += 1;
        let revision = page.serial;
        page.detail = Some(Detail::Movie(MovieDetail {
            movie: index,
            meta: MovieMeta::default(),
            original: None,
            showing_original: false,
            translating: false,
            revision,
        }));
        cx.notify();
        self.vod_read_movie_meta(revision, true, cx);
    }

    /// Loads the film's cached matches; refetches in the current language when cached in another.
    fn vod_read_movie_meta(&mut self, revision: u64, refresh_language: bool, cx: &mut Context<Self>) {
        let Some((name, year)) = self.vod_open_movie_title(revision) else { return };
        tv::work(cx, move || load::movie_meta(&name, &year), move |app, meta, cx| {
            let wanted = catalogue::tmdb_language();
            let stale = meta.tmdb.as_ref().map(|m| m.language.as_str()) != Some(wanted);
            let Some(Detail::Movie(detail)) = app.vod_page().and_then(|p| p.detail.as_mut()) else { return };
            if detail.revision != revision {
                return;
            }
            detail.meta = meta;
            cx.notify();
            // The user opened it, so fetch the right language now rather than when the full pass gets here.
            if refresh_language && stale {
                app.vod_refresh_movie_language(revision, cx);
            }
        });
    }

    fn vod_open_movie_title(&mut self, revision: u64) -> Option<(String, String)> {
        let page = self.vod_page()?;
        let catalogue = page.catalogue()?;
        let Some(Detail::Movie(detail)) = &page.detail else { return None };
        if detail.revision != revision {
            return None;
        }
        let movie = catalogue.movies.get(detail.movie)?;
        Some((movie.name.clone(), movie.year.clone()))
    }

    fn vod_refresh_movie_language(&mut self, revision: u64, cx: &mut Context<Self>) {
        let Some((name, year)) = self.vod_open_movie_title(revision) else { return };
        let key = catalogue::title_key(&name, &year);
        if !self.vod.refreshing_language.insert(key.clone()) {
            return;
        }
        let language = catalogue::tmdb_language();
        tv::work(cx, move || load::refresh_movie_language(&name, &year, language), move |app, found, cx| {
            app.vod.refreshing_language.remove(&key);
            if found {
                app.vod_read_movie_meta(revision, false, cx);
            }
        });
    }

    /// "Show original" refetches from TMDB in English rather than caching a second copy of every overview.
    pub(super) fn vod_toggle_original(&mut self, cx: &mut Context<Self>) {
        let Some(Detail::Movie(detail)) = self.vod_page().and_then(|p| p.detail.as_mut()) else { return };
        if detail.showing_original {
            detail.showing_original = false;
        } else if detail.original.is_some() {
            detail.showing_original = true;
        } else if !detail.translating {
            detail.translating = true;
            let revision = detail.revision;
            cx.notify();
            let Some((name, year)) = self.vod_open_movie_title(revision) else { return };
            tv::work(cx, move || load::original_overview(&name, &year), move |app, overview, cx| {
                let Some(Detail::Movie(detail)) = app.vod_page().and_then(|p| p.detail.as_mut()) else { return };
                if detail.revision != revision {
                    return;
                }
                detail.translating = false;
                detail.showing_original = overview.is_some();
                if overview.is_some() {
                    detail.original = overview;
                }
                cx.notify();
            });
            return;
        }
        cx.notify();
    }

    pub(super) fn vod_play_open_movie(&mut self, cx: &mut Context<Self>) {
        let Some(page) = self.vod_page() else { return };
        let Some(Detail::Movie(detail)) = &page.detail else { return };
        let index = detail.movie;
        let Some(movie) = page.catalogue().and_then(|c| c.movies.get(index).cloned()) else { return };
        self.vod_watch(catalogue::movie_playable(&movie), cx);
    }

    // --- series episodes ---

    pub(super) fn vod_open_series(&mut self, index: usize, cx: &mut Context<Self>) {
        let Some(page) = self.vod_page() else { return };
        let Some(series) = page.catalogue().and_then(|c| c.series.get(index).cloned()) else { return };
        page.serial += 1;
        let serial = page.serial;
        page.detail = Some(Detail::Series(SeriesDetail {
            series: index,
            episodes: None,
            failed: false,
            season: 0,
            serial,
            places: Default::default(),
        }));
        cx.notify();
        let source = self.tv.lists.sources.iter().find(|s| s.id == series.source_id).cloned();
        tv::work(
            cx,
            move || load::episodes(source, &series.id, &series.name),
            move |app, episodes: Option<Vec<XtreamVodEpisode>>, cx| {
                let Some(Detail::Series(detail)) = app.vod_page().and_then(|p| p.detail.as_mut()) else { return };
                if detail.serial != serial {
                    return;
                }
                let Some(episodes) = episodes else {
                    detail.failed = true;
                    cx.notify();
                    return;
                };
                let first = episodes.iter().map(|e| e.season).min().unwrap_or(0);
                detail.episodes = Some(episodes);
                detail.season = first;
                cx.notify();
            },
        );
    }

    pub(super) fn vod_select_season(&mut self, season: i32, cx: &mut Context<Self>) {
        if let Some(Detail::Series(detail)) = self.vod_page().and_then(|p| p.detail.as_mut()) {
            detail.season = season;
            cx.notify();
        }
    }

    pub(super) fn vod_play_episode(&mut self, episode: XtreamVodEpisode, cx: &mut Context<Self>) {
        let Some(page) = self.vod_page() else { return };
        let Some(Detail::Series(detail)) = &page.detail else { return };
        let Some(series) = page.catalogue().and_then(|c| c.series.get(detail.series).cloned()) else { return };
        let label = f("Episode {0}", &[&episode.number]);
        self.vod_watch(catalogue::episode_playable(&series, &episode, &label), cx);
    }

    // --- picking films for a channel ---

    /// "Create a channel": picking starts in the grid, which has every film, not just a shelf's few.
    pub(super) fn vod_toggle_selection(&mut self, cx: &mut Context<Self>) {
        let Some(page) = self.vod_page() else { return };
        if page.selection.is_some() {
            page.selection = None;
            cx.notify();
            return;
        }
        let grid = page.mode == Mode::Grid;
        page.selection = Some(Selection { channel_id: None, chosen: BTreeSet::new() });
        if !grid {
            self.vod_show_grid(String::new(), cx);
        }
        cx.notify();
    }

    /// Creates a channel from the picked films.
    pub(super) fn vod_create_from_selection(&mut self, cx: &mut Context<Self>) {
        let Some(page) = self.vod_page() else { return };
        let Some(selection) = &page.selection else { return };
        if selection.chosen.is_empty() {
            return;
        }
        if let Some(channel_id) = selection.channel_id.clone() {
            self.vod_finish_selection(String::new(), channel_id, cx);
            return;
        }
        page.dialog = Some(Dialog::ChannelName(TextField::new("", cx)));
        cx.notify();
    }

    pub(super) fn vod_finish_selection(&mut self, title: String, channel_id: String, cx: &mut Context<Self>) {
        let Some(page) = self.vod_page() else { return };
        let Some(selection) = page.selection.take() else { return };
        page.dialog = None;
        let Some(catalogue) = page.catalogue() else { return };
        let items: Vec<_> = selection
            .chosen
            .iter()
            .filter_map(|&i| catalogue.movies.get(i))
            .map(catalogue::movie_channel_item)
            .collect();
        cx.notify();
        self.vod_create_movie_channel(title, items, channel_id, cx);
    }

    /// Opens the series channel dialog with the shown season checked.
    pub(super) fn vod_open_series_channel(&mut self, cx: &mut Context<Self>) {
        let Some(page) = self.vod_page() else { return };
        let Some(Detail::Series(detail)) = &page.detail else { return };
        let Some(episodes) = detail.episodes.as_ref().filter(|e| !e.is_empty()) else { return };
        let Some(series) = page.catalogue().and_then(|c| c.series.get(detail.series).cloned()) else { return };
        let seasons = detail
            .seasons()
            .into_iter()
            .map(|season| SeasonChoice {
                season,
                episodes: episodes.iter().filter(|e| e.season == season).count(),
                chosen: season == detail.season,
            })
            .collect();
        page.dialog = Some(Dialog::SeriesChannel { name: TextField::new(series.name, cx), seasons });
        cx.notify();
    }

    /// Every episode of the checked seasons, in season and episode order.
    pub(super) fn vod_create_series_channel(&mut self, cx: &mut Context<Self>) {
        let Some(page) = self.vod_page() else { return };
        let Some(Dialog::SeriesChannel { name, seasons }) = page.dialog.take() else { return };
        let Some(Detail::Series(detail)) = &page.detail else { return };
        let Some(series) = page.catalogue().and_then(|c| c.series.get(detail.series).cloned()) else { return };
        let chosen: Vec<i32> = seasons.iter().filter(|s| s.chosen).map(|s| s.season).collect();
        cx.notify();
        if chosen.is_empty() {
            log::info!("vod: series channel creation cancelled with no season selected");
            return;
        }
        let mut episodes: Vec<&XtreamVodEpisode> =
            detail.episodes.iter().flatten().filter(|e| chosen.contains(&e.season)).collect();
        episodes.sort_by_key(|e| (e.season, e.number));
        let items = episodes.into_iter().map(|e| catalogue::episode_channel_item(&series, e)).collect();
        let title = name.text.trim();
        let title = if title.is_empty() { series.name.clone() } else { title.to_owned() };
        self.vod_create_movie_channel(title, items, String::new(), cx);
    }

    /// Shows the film channels made from this catalogue in a dialog.
    pub(super) fn vod_show_movie_channels(&mut self, cx: &mut Context<Self>) {
        let Some(page) = self.vod_page() else { return };
        page.dialog = Some(Dialog::MovieChannels(None));
        cx.notify();
        tv::work(cx, load::movie_channels, |app, channels, cx| {
            if let Some(page) = app.vod_page() {
                if let Some(Dialog::MovieChannels(list)) = page.dialog.as_mut() {
                    *list = Some(channels);
                    cx.notify();
                }
            }
        });
    }

    /// Reloads ratings after the rating pass found more.
    pub(super) fn vod_reread_ratings(&mut self, rebuild_hero: bool, cx: &mut Context<Self>) {
        let Some(page) = self.vod_page() else { return };
        if page.data.is_none() || page.ratings_reading {
            return;
        }
        page.ratings_reading = true;
        tv::work(cx, load::ratings, move |app, ratings, cx| {
            let Some(page) = app.vod_page() else { return };
            page.ratings_reading = false;
            if let Some(data) = page.data.as_mut() {
                data.ratings = ratings;
            }
            let home = page.mode == Mode::Home;
            if let Some(Detail::Movie(detail)) = &page.detail {
                let revision = detail.revision;
                app.vod_read_movie_meta(revision, false, cx);
            }
            if rebuild_hero && home {
                app.vod_build_hero(cx);
            }
            cx.notify();
        });
    }

    /// "Continue watching" changed: reload it and rebuild the home screen.
    pub(super) fn vod_progress_changed(&mut self, cx: &mut Context<Self>) {
        let Some(page) = self.vod_page() else { return };
        if page.data.is_none() {
            return;
        }
        // Read on the store's write thread, so the position just saved is included.
        let (tx, rx) = futures::channel::oneshot::channel();
        let _ = self.tv.store_writes.send(Box::new(move || {
            let _ = tx.send(load::progress());
        }));
        cx.spawn(async move |this, cx| {
            let Ok(progress) = rx.await else { return };
            let _ = this.update(cx, |app, cx| {
                let Some(page) = app.vod_page() else { return };
                let Some(data) = page.data.as_mut() else { return };
                data.progress = progress;
                if page.mode == Mode::Home {
                    app.vod_build_home(cx);
                }
            });
        })
        .detach();
    }

    /// Opens the film channel editor over the page.
    pub(super) fn vod_edit_movie_channel(&mut self, channel_id: String, cx: &mut Context<Self>) {
        if let Some(page) = self.vod_page() {
            page.dialog = None;
        }
        self.open_movie_channel_settings(&channel_id, cx);
        cx.notify();
    }

    /// From a film channel's settings: films picked in the grid are added to that channel.
    pub(in crate::app) fn vod_enter_movie_selection(&mut self, channel_id: String, cx: &mut Context<Self>) {
        self.vod_set_page_visible(true, false, cx);
        if self.vod_page().is_some_and(|p| p.tab != Tab::Movies) {
            self.vod_set_tab(Tab::Movies, cx);
        }
        self.vod_show_grid(String::new(), cx);
        if let Some(page) = self.vod_page() {
            page.selection = Some(Selection { channel_id: Some(channel_id), chosen: BTreeSet::new() });
        }
        cx.notify();
    }

    pub(super) fn vod_watch(&mut self, item: VodPlayable, cx: &mut Context<Self>) {
        self.vod_open_playable(item, cx);
    }

    /// Text with the number of picked films.
    pub(super) fn vod_selection_text(&self) -> String {
        let count = self.vod.page.as_ref().map_or(0, Page::selected_count);
        f("{0} selected", &[&count])
    }

    /// Shows the refresh in progress while the catalogue is empty.
    pub(in crate::app) fn vod_lists_refreshing(&mut self, cx: &mut Context<Self>) {
        if self.vod.open {
            cx.notify();
        }
    }

    /// Refresh done: an empty page reloads the catalogue.
    pub(in crate::app) fn vod_lists_refreshed(&mut self, cx: &mut Context<Self>) {
        if self.vod.open && self.vod_catalogue_empty() {
            self.vod_load_page(cx);
        }
    }

    /// Loaded, with neither films nor series.
    pub(super) fn vod_catalogue_empty(&self) -> bool {
        self.vod
            .page
            .as_ref()
            .and_then(|p| p.data.as_ref())
            .is_some_and(|d| d.catalogue.movies.is_empty() && d.catalogue.series.is_empty())
    }

    pub(super) fn vod_empty_text(&self) -> &'static str {
        let has = self.vod.page.as_ref().and_then(|p| p.data.as_ref().map(|d| (p.tab, d))).is_some_and(|(tab, d)| {
            if tab == Tab::Movies {
                !d.catalogue.movies.is_empty()
            } else {
                !d.catalogue.series.is_empty()
            }
        });
        if has {
            t("Nothing matches the filter.")
        } else if crate::app::iptv_updates::refreshing() {
            t("The lists are being updated. Films and series appear here when it is done.")
        } else {
            t("No films or series were found. Add an Xtream account under Settings › IPTV.")
        }
    }
}
