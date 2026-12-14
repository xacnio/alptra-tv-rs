//! Blocking work for the films page, all run on worker threads: provider catalogues, series episodes, stored
//! rating lookups, resume positions, and the page's settings.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::Duration;

use alptra_engine::catalog::ChannelCatalog;
use alptra_engine::iptv::omdb::OmdbClient;
use alptra_engine::iptv::refresher::DEFAULT_USER_AGENT;
use alptra_engine::iptv::store::{IptvStore, MovieChannelState, OmdbCacheEntry, TmdbCacheEntry, VodProgressEntry};
use alptra_engine::iptv::tmdb::{TmdbClient, TmdbMatch};
use alptra_engine::iptv::xtream::{XtreamClient, XtreamVodCatalogue, XtreamVodEpisode};
use alptra_engine::iptv::{IptvSource, IptvSourceKind};

use super::catalogue::{self, Ratings, VodPlayable, METADATA_AGE_SECONDS};

/// HTTP client for the panels: 30-second timeout.
pub fn http() -> ureq::Agent {
    static AGENT: LazyLock<ureq::Agent> = LazyLock::new(|| {
        ureq::AgentBuilder::new().timeout(Duration::from_secs(30)).user_agent(DEFAULT_USER_AGENT).build()
    });
    AGENT.clone()
}

/// HTTP client for the rating services: 10-second timeout.
pub fn lookup_http() -> ureq::Agent {
    static AGENT: LazyLock<ureq::Agent> =
        LazyLock::new(|| ureq::AgentBuilder::new().timeout(Duration::from_secs(10)).build());
    AGENT.clone()
}

/// Every account the catalogue can be read from (Xtream only).
pub fn vod_sources(sources: &[IptvSource]) -> Vec<IptvSource> {
    sources.iter().filter(|s| s.kind == IptvSourceKind::Xtream).cloned().collect()
}

pub fn now_seconds() -> i64 {
    chrono::Utc::now().timestamp()
}

// --- catalogue ---

struct Shared {
    key: String,
    catalogue: Arc<XtreamVodCatalogue>,
}

static SHARED: Mutex<Option<Shared>> = Mutex::new(None);
static LOADING: Mutex<()> = Mutex::new(());

/// Every account's films and series, read once and shared by the page and the rating pass so a large library
/// is one request and one parse. Reloaded when the accounts change.
pub fn shared_catalogue(sources: &[IptvSource]) -> Arc<XtreamVodCatalogue> {
    let key =
        sources.iter().map(|s| format!("{}:{}:{}", s.id, s.url, s.username)).collect::<Vec<_>>().join(";");
    let found = |key: &str| {
        SHARED.lock().ok().and_then(|shared| shared.as_ref().filter(|s| s.key == key).map(|s| s.catalogue.clone()))
    };
    if let Some(catalogue) = found(&key) {
        return catalogue;
    }
    // One load at a time; waiters find it already loaded.
    let _reading = LOADING.lock();
    if let Some(catalogue) = found(&key) {
        return catalogue;
    }
    let catalogue = Arc::new(read_catalogue(sources));
    if let Ok(mut shared) = SHARED.lock() {
        *shared = Some(Shared { key, catalogue: catalogue.clone() });
    }
    catalogue
}

/// Each account's films and series in turn, each tagged with its source account.
fn read_catalogue(sources: &[IptvSource]) -> XtreamVodCatalogue {
    let mut catalogue = XtreamVodCatalogue::default();
    for source in sources {
        let client = XtreamClient::new(http(), &source.url, &source.username, &source.password);
        let read = client.sign_in().and_then(|_| Ok((client.vod_movies()?, client.vod_series()?)));
        match read {
            Ok((movies, series)) => {
                catalogue.movies.extend(movies.into_iter().map(|mut m| {
                    m.source_id = source.id;
                    m
                }));
                catalogue.series.extend(series.into_iter().map(|mut s| {
                    s.source_id = source.id;
                    s
                }));
            }
            Err(e) => log::info!("vod: {} catalogue unavailable: {e}", source.name),
        }
    }
    log::info!("vod: catalogue read, {} films and {} series", catalogue.movies.len(), catalogue.series.len());
    catalogue
}

/// The catalogue without categories hidden on another device.
fn without_hidden(catalogue: Arc<XtreamVodCatalogue>, hidden: &HashSet<(i64, String, String)>) -> Arc<XtreamVodCatalogue> {
    if hidden.is_empty() {
        return catalogue;
    }
    let shown = |source: i64, kind: &str, category: &str| !hidden.contains(&(source, kind.to_owned(), category.to_owned()));
    Arc::new(XtreamVodCatalogue {
        movies: catalogue.movies.iter().filter(|m| shown(m.source_id, "movie", &m.category)).cloned().collect(),
        series: catalogue.series.iter().filter(|s| shown(s.source_id, "series", &s.category)).cloned().collect(),
    })
}

// --- service settings ---

/// Whether TMDB and OMDb are enabled: a disabled service is never queried and its results are not shown.
#[derive(Clone, Copy, Debug)]
pub struct Services {
    pub tmdb: bool,
    pub omdb: bool,
}

pub fn services() -> Services {
    match ChannelCatalog::open(None) {
        Ok(catalog) => Services {
            tmdb: catalog.setting_int("tmdb_enabled", 1) != 0,
            omdb: catalog.setting_int("omdb_enabled", 1) != 0,
        },
        Err(e) => {
            log::info!("vod: service settings unreadable: {e}");
            Services { tmdb: true, omdb: true }
        }
    }
}

/// API keys of the enabled services; empty for one that is disabled or has none.
pub fn service_keys() -> (String, String) {
    let Ok(catalog) = ChannelCatalog::open(None) else { return Default::default() };
    let key = |enabled: &str, name: &str| {
        if catalog.setting_int(enabled, 1) != 0 {
            catalog.setting_text(name, "").trim().to_owned()
        } else {
            String::new()
        }
    };
    (key("tmdb_enabled", "tmdb_api_key"), key("omdb_enabled", "omdb_api_key"))
}

fn show_unverified_rating() -> bool {
    ChannelCatalog::open(None).map(|c| c.setting_int("vod_show_unverified_rating", 0) != 0).unwrap_or(false)
}

// --- initial page data ---

pub struct PageData {
    pub catalogue: Arc<XtreamVodCatalogue>,
    pub ratings: Ratings,
    pub progress: Vec<VodProgressEntry>,
    pub show_unverified: bool,
}

pub fn page_data(sources: &[IptvSource]) -> PageData {
    let catalogue = shared_catalogue(sources);
    let hidden: HashSet<(i64, String, String)> =
        IptvStore::open(None).and_then(|s| s.hidden_vod_categories()).unwrap_or_default().into_iter().collect();
    PageData {
        catalogue: without_hidden(catalogue, &hidden),
        ratings: ratings(),
        progress: progress(),
        show_unverified: show_unverified_rating(),
    }
}

/// Fresh rating lookups, read in one pass for both kinds.
pub fn ratings() -> Ratings {
    let on = services();
    let Ok(store) = IptvStore::open(None) else { return Ratings::default() };
    let tmdb = |kind| if on.tmdb { store.tmdb_cache_list(kind).unwrap_or_default() } else { Vec::new() };
    let omdb = |kind| if on.omdb { store.omdb_cache_list(kind).unwrap_or_default() } else { Vec::new() };
    Ratings::from_lists(
        [tmdb("movie"), tmdb("series")],
        [omdb("movie"), omdb("series")],
        now_seconds() - METADATA_AGE_SECONDS,
    )
}

/// Resume positions of this computer's profile for each film and series, most recent first.
pub fn progress() -> Vec<VodProgressEntry> {
    let read = || -> anyhow::Result<Vec<VodProgressEntry>> {
        let store = IptvStore::open(None)?;
        let profile = store.active_profile()?;
        store.vod_progress_list(Some(&profile))
    };
    read().unwrap_or_else(|e| {
        log::info!("vod: continue watching unreadable: {e}");
        Vec::new()
    })
}

/// Every TMDB match of a kind, for the advanced search.
pub fn search_metadata(kind: &str) -> HashMap<String, TmdbCacheEntry> {
    if !services().tmdb {
        return HashMap::new();
    }
    IptvStore::open(None)
        .and_then(|s| s.tmdb_cache_list(kind))
        .unwrap_or_default()
        .into_iter()
        .map(|e| (e.title_key.clone(), e))
        .collect()
}

// --- series and films ---

/// A series' episodes from its account; None when they cannot be read.
pub fn episodes(source: Option<IptvSource>, series_id: &str, series_name: &str) -> Option<Vec<XtreamVodEpisode>> {
    let Some(source) = source else {
        log::info!("vod: the episodes could not be read: {series_name} has no account");
        return None;
    };
    let client = XtreamClient::new(http(), &source.url, &source.username, &source.password);
    match client.sign_in().and_then(|_| client.vod_episodes(series_id)) {
        Ok(episodes) => Some(episodes),
        Err(e) => {
            log::info!("vod: the episodes could not be read: {e}");
            None
        }
    }
}

/// A film's or episode's stream URL from its account, for progress from another device; empty if not found.
pub fn resolve_stream(source: Option<IptvSource>, item: &VodPlayable) -> String {
    let Some(source) = source.filter(|s| s.kind == IptvSourceKind::Xtream) else { return String::new() };
    let client = XtreamClient::new(http(), &source.url, &source.username, &source.password);
    let found = client.sign_in().and_then(|_| {
        if item.kind == "movie" {
            client.vod_movie_stream_url(&item.item_id)
        } else {
            let episodes = client.vod_episodes(&item.item_id)?;
            Ok(episodes.into_iter().find(|e| e.id == item.episode_id).map(|e| e.stream_url).unwrap_or_default())
        }
    });
    found.unwrap_or_else(|e| {
        log::info!("vod: address of {} unavailable: {e}", item.name);
        String::new()
    })
}

/// A film's cached matches, for its info screen.
#[derive(Clone, Debug, Default)]
pub struct MovieMeta {
    pub tmdb: Option<TmdbCacheEntry>,
    pub omdb: Option<OmdbCacheEntry>,
}

pub fn movie_meta(name: &str, year: &str) -> MovieMeta {
    let on = services();
    let key = catalogue::title_key(name, year);
    let Ok(store) = IptvStore::open(None) else { return MovieMeta::default() };
    MovieMeta {
        tmdb: if on.tmdb { store.tmdb_cache("movie", &key).ok().flatten() } else { None },
        omdb: if on.omdb { store.omdb_cache("movie", &key).ok().flatten() } else { None },
    }
}

/// Queries TMDB for a film in the interface language and caches the result; true when one was found.
pub fn refresh_movie_language(name: &str, year: &str, language: &str) -> bool {
    let (key, _) = service_keys();
    if key.is_empty() {
        return false;
    }
    let client = TmdbClient::new(lookup_http(), &key);
    let Some(found) = client.find_movie(&catalogue::clean_title(name), year, language) else { return false };
    save_tmdb("movie", &catalogue::title_key(name, year), Some(&found), language);
    true
}

/// A film's overview in TMDB's original English, fetched fresh rather than cached.
pub fn original_overview(name: &str, year: &str) -> Option<String> {
    let (key, _) = service_keys();
    if key.is_empty() {
        return None;
    }
    TmdbClient::new(lookup_http(), &key)
        .find_movie(&catalogue::clean_title(name), year, "")
        .map(|m| m.overview)
        .filter(|o| !o.is_empty())
}

pub fn save_tmdb(kind: &str, title_key: &str, found: Option<&TmdbMatch>, language: &str) {
    let entry = TmdbCacheEntry {
        kind: kind.into(),
        title_key: title_key.into(),
        rating: found.map_or(0.0, |m| m.rating),
        backdrop_url: found.map(|m| m.backdrop_url.clone()).unwrap_or_default(),
        overview: found.map(|m| m.overview.clone()).unwrap_or_default(),
        genres: found.map(|m| m.genres.clone()).unwrap_or_default(),
        language: language.into(),
        cached_utc: now_seconds(),
    };
    if let Err(e) = IptvStore::open(None).and_then(|s| s.save_tmdb_cache(&entry)) {
        log::info!("vod: tmdb match not kept: {e}");
    }
}

pub fn omdb_client(key: &str) -> OmdbClient {
    OmdbClient::new(lookup_http(), key)
}

/// The film channels.
pub fn movie_channels() -> Vec<MovieChannelState> {
    IptvStore::open(None).and_then(|s| s.movie_channels()).unwrap_or_else(|e| {
        log::info!("vod: movie channels could not be read: {e}");
        Vec::new()
    })
}
