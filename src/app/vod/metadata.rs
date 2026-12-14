//! Fills cached TMDB and OMDb matches for the whole catalogue independently of the films page, so closing the
//! page does not discard a long pass, and the settings can show and stop it.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use alptra_engine::iptv::store::{IptvStore, OmdbCacheEntry, TmdbCacheEntry};
use alptra_engine::iptv::tmdb::TmdbClient;
use alptra_engine::iptv::xtream::XtreamVodCatalogue;

use super::catalogue::{self, METADATA_AGE_SECONDS};
use super::load;

/// Two titles at a time keeps it moving without starving someone browsing of disk and network.
const CONCURRENCY: usize = 2;
const OMDB_DAILY_BUDGET: i32 = 900;
const PUBLISH_EVERY_MS: u128 = 400;

/// Pass progress. `waiting` is the titles held back by OMDb's daily limit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Progress {
    pub total: usize,
    pub completed: usize,
    pub matched: usize,
    pub failed: usize,
    pub running: bool,
    pub state: &'static str,
    pub waiting: usize,
}

impl Progress {
    const IDLE: Progress =
        Progress { total: 0, completed: 0, matched: 0, failed: 0, running: false, state: "Idle", waiting: 0 };
}

type Sink = Arc<dyn Fn(Progress) + Send + Sync>;

struct State {
    cancel: Option<Arc<AtomicBool>>,
    progress: Progress,
    published: Option<Instant>,
}

static STATE: Mutex<State> = Mutex::new(State { cancel: None, progress: Progress::IDLE, published: None });

/// The current pass progress.
pub fn progress() -> Progress {
    STATE.lock().map(|s| s.progress).unwrap_or(Progress::IDLE)
}

/// Stops a running pass.
pub fn stop() {
    if let Ok(state) = STATE.lock() {
        if let Some(cancel) = &state.cancel {
            cancel.store(true, Ordering::SeqCst);
        }
    }
}

fn publish(progress: Progress, force: bool, sink: &Sink) {
    {
        let Ok(mut state) = STATE.lock() else { return };
        state.progress = progress;
        let recent = state.published.is_some_and(|at| at.elapsed().as_millis() < PUBLISH_EVERY_MS);
        if !force && recent {
            return;
        }
        state.published = Some(Instant::now());
    }
    sink(progress);
}

/// Starts one pass on a dedicated thread unless one is running. `sink` receives its progress.
pub fn start(catalogue: Arc<XtreamVodCatalogue>, sink: Sink) -> bool {
    let cancel = Arc::new(AtomicBool::new(false));
    {
        let Ok(mut state) = STATE.lock() else { return false };
        if state.cancel.is_some() {
            return false;
        }
        state.cancel = Some(cancel.clone());
    }
    let owner = cancel.clone();
    let spawned = std::thread::Builder::new().name("vod-metadata".into()).spawn(move || {
        run(&catalogue, &cancel, &sink);
        if let Ok(mut state) = STATE.lock() {
            if state.cancel.as_ref().is_some_and(|c| Arc::ptr_eq(c, &owner)) {
                state.cancel = None;
            }
        }
    });
    if spawned.is_err() {
        if let Ok(mut state) = STATE.lock() {
            state.cancel = None;
        }
        return false;
    }
    true
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Candidate {
    kind: &'static str,
    title: String,
    year: String,
}

impl Candidate {
    fn is_movie(&self) -> bool {
        self.kind == "movie"
    }
}

fn candidates(catalogue: &XtreamVodCatalogue) -> Vec<Candidate> {
    let mut seen = HashSet::new();
    catalogue
        .movies
        .iter()
        .map(|m| Candidate { kind: "movie", title: catalogue::clean_title(&m.name), year: m.year.clone() })
        .chain(
            catalogue
                .series
                .iter()
                .map(|s| Candidate { kind: "series", title: catalogue::clean_title(&s.name), year: s.year.clone() }),
        )
        .filter(|c| !c.title.is_empty())
        .filter(|c| seen.insert(format!("{}|{}|{}", c.kind, catalogue::lower_invariant(&c.title), c.year)))
        .collect()
}

/// What still needs a lookup, from the whole cache at once: no current TMDB result (missing, stale, or in
/// another language), or no TMDB rating and no OMDb result yet, up to OMDb's remaining daily limit (the rest
/// waits for tomorrow).
struct Outstanding {
    work: Vec<Candidate>,
    done: usize,
    matched: usize,
    waiting: usize,
}

#[allow(clippy::too_many_arguments)]
fn outstanding(
    candidates: &[Candidate],
    use_tmdb: bool,
    use_omdb: bool,
    tmdb_cache: &HashMap<String, TmdbCacheEntry>,
    omdb_cache: &HashMap<String, OmdbCacheEntry>,
    mut omdb_left: i32,
    language: &str,
    now: i64,
) -> Outstanding {
    let mut out = Outstanding { work: Vec::new(), done: 0, matched: 0, waiting: 0 };
    for candidate in candidates {
        let key = format!("{}|{}", candidate.kind, catalogue::title_key(&candidate.title, &candidate.year));
        let tmdb = tmdb_cache.get(&key).filter(|e| now - e.cached_utc < METADATA_AGE_SECONDS && e.language == language);
        if use_tmdb && tmdb.is_none() {
            out.work.push(candidate.clone());
            continue;
        }
        if tmdb.is_some_and(|e| e.rating > 0.0) {
            out.done += 1;
            out.matched += 1;
            continue;
        }
        let omdb = omdb_cache.get(&key).filter(|e| now - e.cached_utc < METADATA_AGE_SECONDS);
        if !use_omdb || omdb.is_some() {
            out.done += 1;
            if omdb.is_some_and(|e| e.rating > 0.0) {
                out.matched += 1;
            }
            continue;
        }
        if omdb_left > 0 {
            omdb_left -= 1;
            out.work.push(candidate.clone());
        } else {
            out.waiting += 1;
        }
    }
    out
}

fn run(catalogue: &XtreamVodCatalogue, cancel: &AtomicBool, sink: &Sink) {
    let (tmdb_key, omdb_key) = load::service_keys();
    if tmdb_key.is_empty() && omdb_key.is_empty() {
        publish(Progress { state: "API keys missing", ..Progress::IDLE }, true, sink);
        return;
    }
    let all = candidates(catalogue);
    let language = catalogue::tmdb_language().to_owned();
    type Caches = (HashMap<String, TmdbCacheEntry>, HashMap<String, OmdbCacheEntry>, i32);
    let read = || -> anyhow::Result<Caches> {
        let store = IptvStore::open(None)?;
        let mut tmdb = HashMap::new();
        let mut omdb = HashMap::new();
        for kind in ["movie", "series"] {
            for entry in store.tmdb_cache_list(kind)? {
                tmdb.insert(format!("{kind}|{}", entry.title_key), entry);
            }
            for entry in store.omdb_cache_list(kind)? {
                omdb.insert(format!("{kind}|{}", entry.title_key), entry);
            }
        }
        Ok((tmdb, omdb, (OMDB_DAILY_BUDGET - store.omdb_quota_used_today()?).max(0)))
    };
    let (tmdb_cache, omdb_cache, omdb_left) = match read() {
        Ok(read) => read,
        Err(e) => {
            log::info!("vod cache failed: {e}");
            publish(Progress { running: false, state: "Failed", ..progress() }, true, sink);
            return;
        }
    };
    let plan = outstanding(
        &all,
        !tmdb_key.is_empty(),
        !omdb_key.is_empty(),
        &tmdb_cache,
        &omdb_cache,
        omdb_left,
        &language,
        load::now_seconds(),
    );
    let total = all.len();
    let base = Progress { total, completed: plan.done, matched: plan.matched, failed: 0, running: true, state: "Caching metadata", waiting: plan.waiting };
    if plan.work.is_empty() {
        publish(Progress { running: false, state: "Complete", ..base }, true, sink);
        return;
    }
    log::info!(
        "vod cache: {} of {total} titles to look up, {} waiting for OMDb's daily limit",
        plan.work.len(),
        plan.waiting
    );
    publish(base, true, sink);

    let queue = Mutex::new(plan.work.into_iter().collect::<VecDeque<_>>());
    let completed = AtomicUsize::new(plan.done);
    let matched = AtomicUsize::new(plan.matched);
    let failed = AtomicUsize::new(0);
    let tmdb = (!tmdb_key.is_empty()).then(|| TmdbClient::new(load::lookup_http(), &tmdb_key));
    let omdb = (!omdb_key.is_empty()).then(|| load::omdb_client(&omdb_key));
    let now_progress = || Progress {
        completed: completed.load(Ordering::SeqCst),
        matched: matched.load(Ordering::SeqCst),
        failed: failed.load(Ordering::SeqCst),
        ..base
    };
    std::thread::scope(|scope| {
        for _ in 0..CONCURRENCY {
            scope.spawn(|| loop {
                if cancel.load(Ordering::SeqCst) {
                    return;
                }
                let Some(candidate) = queue.lock().ok().and_then(|mut q| q.pop_front()) else { return };
                match resolve(&candidate, tmdb.as_ref(), omdb.as_ref(), &language) {
                    Ok(true) => {
                        matched.fetch_add(1, Ordering::SeqCst);
                    }
                    Ok(false) => {}
                    Err(e) => {
                        failed.fetch_add(1, Ordering::SeqCst);
                        log::info!("vod cache: {} failed: {e}", candidate.title);
                    }
                }
                completed.fetch_add(1, Ordering::SeqCst);
                publish(now_progress(), false, sink);
            });
        }
    });
    let state = if cancel.load(Ordering::SeqCst) { "Stopped" } else { "Complete" };
    publish(Progress { running: false, state, ..now_progress() }, true, sink);
}

/// One title: TMDB first, OMDb when TMDB has no rating and the daily budget allows. True when rated.
fn resolve(
    candidate: &Candidate,
    tmdb: Option<&TmdbClient>,
    omdb: Option<&alptra_engine::iptv::omdb::OmdbClient>,
    language: &str,
) -> anyhow::Result<bool> {
    let key = catalogue::title_key(&candidate.title, &candidate.year);
    let now = load::now_seconds();
    let store = IptvStore::open(None)?;
    // A row fetched in another interface language is not current regardless of age: its overview is wrong.
    let cached = store
        .tmdb_cache(candidate.kind, &key)?
        .filter(|c| now - c.cached_utc < METADATA_AGE_SECONDS && c.language == language);
    if cached.as_ref().is_some_and(|c| c.rating > 0.0) {
        return Ok(true);
    }
    let tmdb_current = cached.is_some();
    if let (false, Some(tmdb)) = (tmdb_current, tmdb) {
        let found = if candidate.is_movie() {
            tmdb.find_movie(&candidate.title, &candidate.year, language)
        } else {
            tmdb.find_series(&candidate.title, &candidate.year, language)
        };
        load::save_tmdb(candidate.kind, &key, found.as_ref(), language);
        if found.is_some_and(|m| m.rating > 0.0) {
            return Ok(true);
        }
    }
    let Some(omdb) = omdb else { return Ok(false) };
    if let Some(cached) = store.omdb_cache(candidate.kind, &key)?.filter(|c| now - c.cached_utc < METADATA_AGE_SECONDS) {
        return Ok(cached.rating > 0.0);
    }
    if store.omdb_quota_used_today()? >= OMDB_DAILY_BUDGET {
        return Ok(false);
    }
    let found = if candidate.is_movie() {
        omdb.find_movie(&candidate.title, &candidate.year)
    } else {
        omdb.find_series(&candidate.title, &candidate.year)
    };
    store.omdb_quota_add()?;
    store.save_omdb_cache(&OmdbCacheEntry {
        kind: candidate.kind.into(),
        title_key: key,
        rating: found.as_ref().map_or(0.0, |m| m.rating),
        imdb_id: found.as_ref().map(|m| m.imdb_id.clone()).unwrap_or_default(),
        genres: found.as_ref().map(|m| m.genres.clone()).unwrap_or_default(),
        cached_utc: now,
    })?;
    Ok(found.is_some_and(|m| m.rating > 0.0))
}

#[cfg(test)]
mod tests {
    use super::*;
    use alptra_engine::iptv::xtream::XtreamVodMovie;

    fn tmdb(key: &str, rating: f64, language: &str, cached: i64) -> TmdbCacheEntry {
        TmdbCacheEntry {
            kind: "movie".into(),
            title_key: key.into(),
            rating,
            backdrop_url: String::new(),
            overview: String::new(),
            genres: String::new(),
            language: language.into(),
            cached_utc: cached,
        }
    }

    fn candidate(title: &str) -> Candidate {
        Candidate { kind: "movie", title: title.into(), year: "2020".into() }
    }

    #[test]
    fn duplicates_are_asked_once() {
        let movie = |name: &str| XtreamVodMovie {
            id: name.into(),
            name: name.into(),
            category: String::new(),
            poster_url: String::new(),
            stream_url: String::new(),
            year: "2020".into(),
            rating: String::new(),
            description: String::new(),
            added: 0,
            source_id: 1,
        };
        let catalogue = XtreamVodCatalogue { movies: vec![movie("Dune (2021)"), movie("dune"), movie("[x]")], series: vec![] };
        // "dune" maps to "Dune (2021)" again; "[x]" is empty once its tag is removed.
        let all = candidates(&catalogue);
        assert_eq!(all.len(), 1);
        assert_eq!(all[0].title, "Dune");
    }

    #[test]
    fn current_answers_are_not_asked_again() {
        let now = 1_000_000_000;
        let mut tmdb_cache = HashMap::new();
        tmdb_cache.insert("movie|rated|2020".into(), tmdb("rated|2020", 7.0, "tr-TR", now - 10));
        tmdb_cache.insert("movie|stale|2020".into(), tmdb("stale|2020", 7.0, "tr-TR", now - METADATA_AGE_SECONDS - 1));
        tmdb_cache.insert("movie|english|2020".into(), tmdb("english|2020", 7.0, "", now));
        tmdb_cache.insert("movie|unrated|2020".into(), tmdb("unrated|2020", 0.0, "tr-TR", now));
        tmdb_cache.insert("movie|unrated2|2020".into(), tmdb("unrated2|2020", 0.0, "tr-TR", now));
        let all = [
            candidate("Rated"),
            candidate("Stale"),
            candidate("English"),
            candidate("Missing"),
            candidate("Unrated"),
            candidate("Unrated2"),
        ];
        let plan = outstanding(&all, true, true, &tmdb_cache, &HashMap::new(), 1, "tr-TR", now);
        let titles: Vec<&str> = plan.work.iter().map(|c| c.title.as_str()).collect();
        assert_eq!(titles, ["Stale", "English", "Missing", "Unrated"]);
        assert_eq!((plan.done, plan.matched, plan.waiting), (1, 1, 1));

        let no_omdb = outstanding(&all, true, false, &tmdb_cache, &HashMap::new(), 0, "tr-TR", now);
        assert_eq!((no_omdb.work.len(), no_omdb.done, no_omdb.waiting), (3, 3, 0));
    }
}
