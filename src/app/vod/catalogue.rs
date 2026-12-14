//! Films page data derived from the catalogue alone: cards and captions, shelves, category tiles, the featured
//! pick, filters, and resume positions.

use std::collections::{HashMap, HashSet};

use alptra_engine::iptv::store::{OmdbCacheEntry, TmdbCacheEntry, VodProgressEntry};
use alptra_engine::iptv::xtream::{XtreamVodCatalogue, XtreamVodEpisode, XtreamVodMovie, XtreamVodSeries};

use crate::i18n::{self, f, t};

/// Cards built per shelf; the rest are reached through its "More".
pub const SHELF_ITEM_CAP: usize = 14;
/// Number of category shelves on the home screen.
pub const SHELF_COUNT: usize = 10;
/// Number of titles in the featured slider.
pub const HERO_SLIDE_COUNT: usize = 8;
/// Number of category tiles under the shelves.
pub const CATEGORY_TILES: usize = 30;
/// How long a rating lookup is trusted before it is refreshed.
pub const METADATA_AGE_SECONDS: i64 = 30 * 24 * 3600;
/// Rating options of the advanced search.
pub const RATING_CHOICES: [&str; 4] = ["6.0+", "7.0+", "8.0+", "9.0+"];

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Tab {
    #[default]
    Movies,
    Series,
}

impl Tab {
    /// The kind as named by the store and progress entries.
    pub fn kind(self) -> &'static str {
        match self {
            Tab::Movies => "movie",
            Tab::Series => "series",
        }
    }
}

/// A film or episode as handed to the player. `resume_seconds` is the resume position (0 for the start);
/// `stream_url` is empty for progress from another device and is resolved at play time.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct VodPlayable {
    pub name: String,
    pub stream_url: String,
    pub description: String,
    pub poster_url: String,
    pub kind: String,
    pub source_id: i64,
    pub item_id: String,
    pub episode_id: String,
    pub subtitle: String,
    pub resume_seconds: f64,
    pub title: String,
    pub season: i32,
    pub episode_number: i32,
    /// The channel a recording was made from; its logo stands in for the poster.
    pub channel: String,
}

pub fn movie_playable(movie: &XtreamVodMovie) -> VodPlayable {
    VodPlayable {
        name: movie.name.clone(),
        stream_url: movie.stream_url.clone(),
        description: movie.description.clone(),
        poster_url: movie.poster_url.clone(),
        kind: "movie".into(),
        source_id: movie.source_id,
        item_id: movie.id.clone(),
        episode_id: String::new(),
        subtitle: subtitle(&movie.year, &movie.rating),
        resume_seconds: 0.0,
        title: movie.name.clone(),
        season: 0,
        episode_number: 0,
        channel: String::new(),
    }
}

/// An episode labelled "S01E05 · its title" like synced progress, so every device shows it the same.
pub fn episode_playable(series: &XtreamVodSeries, episode: &XtreamVodEpisode, label: &str) -> VodPlayable {
    let name = if episode.title.is_empty() { label } else { &episode.title };
    let subtitle = format!("S{:02}E{:02} · {name}", episode.season, episode.number);
    VodPlayable {
        name: format!("{} · {subtitle}", series.name),
        stream_url: episode.stream_url.clone(),
        description: episode.description.clone(),
        poster_url: series.poster_url.clone(),
        kind: "series".into(),
        source_id: series.source_id,
        item_id: series.id.clone(),
        episode_id: episode.id.clone(),
        subtitle,
        resume_seconds: 0.0,
        title: series.name.clone(),
        season: episode.season,
        episode_number: episode.number,
        channel: String::new(),
    }
}

/// A "Continue watching" entry that resumes where it was left.
pub fn resume_playable(entry: &VodProgressEntry) -> VodPlayable {
    let name = if entry.kind == "series" && !entry.subtitle.is_empty() {
        format!("{} · {}", entry.title, entry.subtitle)
    } else {
        entry.title.clone()
    };
    VodPlayable {
        name,
        stream_url: entry.stream_url.clone(),
        description: entry.subtitle.clone(),
        poster_url: entry.poster_url.clone(),
        kind: entry.kind.clone(),
        source_id: entry.source_id,
        item_id: entry.item_id.clone(),
        episode_id: entry.episode_id.clone(),
        subtitle: entry.subtitle.clone(),
        resume_seconds: entry.position_seconds,
        title: entry.title.clone(),
        season: entry.season,
        episode_number: entry.episode_number,
        channel: String::new(),
    }
}

/// The progress to store for `position`: nothing when barely started, the end when nearly finished (so a
/// series' next episode is offered), else the position itself; plus whether it is finished.
pub fn progress_to_save(position: f64, duration: f64) -> Option<(f64, bool)> {
    if duration <= 0.0 || position < 20.0 {
        return None;
    }
    let finished = position > duration - 30.0 || position >= duration * 0.95;
    Some((if finished { duration } else { position }, finished))
}

/// The year and rating as a card's second line; empty when neither exists.
pub fn subtitle(year: &str, rating: &str) -> String {
    let mut parts = Vec::new();
    if !year.is_empty() {
        parts.push(year.to_owned());
    }
    if !rating.is_empty() && rating != "0" {
        parts.push(format!("★ {rating}"));
    }
    parts.join("   ")
}

/// Lower-cases one character for one, like .NET's invariant lowering.
pub fn lower_invariant(text: &str) -> String {
    text.chars().map(|c| c.to_lowercase().next().unwrap_or(c)).collect()
}

/// Folds for a case-insensitive search, treating dotted and dotless i alike.
pub fn fold(text: &str) -> String {
    text.chars()
        .map(|c| match c {
            'I' | 'İ' | 'ı' => 'i',
            _ => c.to_lowercase().next().unwrap_or(c),
        })
        .collect()
}

/// A title rating services can search: a trailing year and provider tag are removed.
pub fn clean_title(name: &str) -> String {
    let mut text = name;
    // "\s*\(\d{4}\)\s*$"
    let trimmed = text.trim_end();
    if let Some(rest) = trimmed.strip_suffix(')') {
        let chars: Vec<char> = rest.chars().rev().take(5).collect();
        if chars.len() == 5 && chars[..4].iter().all(|c| c.is_ascii_digit()) && chars[4] == '(' {
            text = rest[..rest.len() - 5].trim_end();
        }
    }
    // "\s*\[[^\]]+\]\s*$"
    let trimmed = text.trim_end();
    if let Some(rest) = trimmed.strip_suffix(']') {
        if let Some(open) = rest.rfind('[') {
            let inside = &rest[open + 1..];
            if !inside.is_empty() && !inside.contains(']') {
                text = rest[..open].trim_end();
            }
        }
    }
    text.trim().to_owned()
}

/// The key the rating caches use.
pub fn title_key(title: &str, year: &str) -> String {
    format!("{}|{year}", lower_invariant(&clean_title(title)))
}

/// Key that collapses duplicate provider entries into one featured title.
pub fn hero_title_key(title: &str) -> String {
    lower_invariant(&clean_title(title))
}

/// A title's year: the provider's, else one found in its name.
pub fn content_year(year: &str, title: &str) -> Option<i32> {
    if let Ok(supplied) = year.trim().parse::<i32>() {
        if (1888..=2100).contains(&supplied) {
            return Some(supplied);
        }
    }
    let chars: Vec<char> = title.chars().collect();
    for start in 0..chars.len().saturating_sub(3) {
        let window = &chars[start..start + 4];
        let century = (window[0] == '1' && window[1] == '9') || (window[0] == '2' && window[1] == '0');
        let digits = window.iter().all(|c| c.is_ascii_digit());
        let before = start > 0 && chars[start - 1].is_ascii_digit();
        let after = chars.get(start + 4).is_some_and(|c| c.is_ascii_digit());
        if century && digits && !before && !after {
            return window.iter().collect::<String>().parse().ok();
        }
    }
    None
}

/// Two-letter initials for a title with no poster.
pub fn initials(title: &str) -> String {
    let words: Vec<&str> = title.split(' ').filter(|w| !w.is_empty()).collect();
    match words.as_slice() {
        [] => "?".into(),
        [one] => one.chars().take(2).collect::<String>().to_uppercase(),
        [first, second, ..] => {
            let a = first.chars().next().unwrap_or('?');
            let b = second.chars().next().unwrap_or('?');
            format!("{a}{b}").to_uppercase()
        }
    }
}

/// "", "1 title" or "{0} titles".
pub fn count_text(count: usize) -> String {
    match count {
        0 => String::new(),
        1 => t("1 title").into(),
        _ => f("{0} titles", &[&count]),
    }
}

/// TMDB locale for the interface language; English is TMDB's default and needs none.
pub fn tmdb_language() -> &'static str {
    match i18n::language() {
        i18n::TURKISH => "tr-TR",
        i18n::GERMAN => "de-DE",
        _ => "",
    }
}

const GENRES: [(&str, &str, &str); 27] = [
    ("Action", "Aksiyon", "Action"),
    ("Action & Adventure", "Aksiyon ve Macera", "Action & Abenteuer"),
    ("Adventure", "Macera", "Abenteuer"),
    ("Animation", "Animasyon", "Animation"),
    ("Comedy", "Komedi", "Komödie"),
    ("Crime", "Suç", "Krimi"),
    ("Documentary", "Belgesel", "Dokumentation"),
    ("Drama", "Dram", "Drama"),
    ("Family", "Aile", "Familie"),
    ("Fantasy", "Fantastik", "Fantasy"),
    ("History", "Tarih", "Geschichte"),
    ("Horror", "Korku", "Horror"),
    ("Kids", "Çocuk", "Kinder"),
    ("Music", "Müzik", "Musik"),
    ("Mystery", "Gizem", "Mystery"),
    ("News", "Haber", "Nachrichten"),
    ("Reality", "Reality", "Reality"),
    ("Romance", "Romantik", "Romantik"),
    ("Sci-Fi & Fantasy", "Bilim Kurgu ve Fantastik", "Sci-Fi & Fantasy"),
    ("Science Fiction", "Bilim Kurgu", "Science-Fiction"),
    ("Soap", "Pembe dizi", "Soap"),
    ("Talk", "Sohbet", "Talk"),
    ("TV Movie", "TV filmi", "Fernsehfilm"),
    ("Thriller", "Gerilim", "Thriller"),
    ("War", "Savaş", "Krieg"),
    ("War & Politics", "Savaş ve Politika", "Krieg & Politik"),
    ("Western", "Western", "Western"),
];

/// A genre name in the interface language.
pub fn local_genre(genre: &str) -> String {
    let language = i18n::language();
    if language == i18n::ENGLISH {
        return genre.to_owned();
    }
    GENRES
        .iter()
        .find(|(english, _, _)| english.eq_ignore_ascii_case(genre))
        .map_or_else(|| genre.to_owned(), |(_, tr, de)| if language == i18n::TURKISH { (*tr).into() } else { (*de).into() })
}

/// A comma-separated genre list, each in the interface language.
pub fn local_genres(raw: &str) -> String {
    raw.split(',').map(str::trim).filter(|g| !g.is_empty()).map(local_genre).collect::<Vec<_>>().join(", ")
}

/// Cached rating lookups by title key, for both kinds.
#[derive(Clone, Debug, Default)]
pub struct Ratings {
    pub movie_tmdb: HashMap<String, TmdbCacheEntry>,
    pub series_tmdb: HashMap<String, TmdbCacheEntry>,
    pub movie_omdb: HashMap<String, OmdbCacheEntry>,
    pub series_omdb: HashMap<String, OmdbCacheEntry>,
}

impl Ratings {
    /// Builds from the store's lists, keeping only entries not older than `fresh_after` (Unix seconds).
    pub fn from_lists(
        tmdb: [Vec<TmdbCacheEntry>; 2],
        omdb: [Vec<OmdbCacheEntry>; 2],
        fresh_after: i64,
    ) -> Self {
        let [movie_tmdb, series_tmdb] = tmdb;
        let [movie_omdb, series_omdb] = omdb;
        let keep_tmdb = |list: Vec<TmdbCacheEntry>| {
            list.into_iter().filter(|e| e.cached_utc >= fresh_after).map(|e| (e.title_key.clone(), e)).collect()
        };
        let keep_omdb = |list: Vec<OmdbCacheEntry>| {
            list.into_iter().filter(|e| e.cached_utc >= fresh_after).map(|e| (e.title_key.clone(), e)).collect()
        };
        Self {
            movie_tmdb: keep_tmdb(movie_tmdb),
            series_tmdb: keep_tmdb(series_tmdb),
            movie_omdb: keep_omdb(movie_omdb),
            series_omdb: keep_omdb(series_omdb),
        }
    }

    /// The best known rating for a title, out of 10: TMDB, then OMDb.
    pub fn resolved(&self, tab: Tab, key: &str) -> Option<f64> {
        let (tmdb, omdb) = match tab {
            Tab::Movies => (&self.movie_tmdb, &self.movie_omdb),
            Tab::Series => (&self.series_tmdb, &self.series_omdb),
        };
        tmdb.get(key)
            .map(|e| e.rating)
            .filter(|r| *r > 0.0)
            .or_else(|| omdb.get(key).map(|e| e.rating).filter(|r| *r > 0.0))
    }

    /// A card's second line: the provider's own rating only when unverified ratings are shown.
    pub fn caption(&self, tab: Tab, name: &str, year: &str, provider_rating: &str, show_unverified: bool) -> String {
        let rating = self.resolved(tab, &title_key(name, year)).map(|r| format!("{r:.1}"));
        let fallback = if show_unverified { provider_rating.to_owned() } else { String::new() };
        subtitle(year, &rating.unwrap_or(fallback))
    }
}

/// A card on a shelf or in the grid.
#[derive(Clone, Debug, PartialEq)]
pub enum Card {
    Movie(usize),
    Series(usize),
    Continue(Box<ContinueCard>),
}

/// A "Continue watching" card: resumes directly, or for a series watched to its last episode, opens the series
/// for the next one.
#[derive(Clone, Debug, PartialEq)]
pub struct ContinueCard {
    pub key: String,
    pub title: String,
    pub subtitle: String,
    pub poster_url: String,
    pub progress: Option<f64>,
    pub resume: Option<VodPlayable>,
    pub series: Option<usize>,
}

impl Card {
    pub fn title<'a>(&'a self, catalogue: &'a XtreamVodCatalogue) -> &'a str {
        match self {
            Card::Movie(i) => &catalogue.movies[*i].name,
            Card::Series(i) => &catalogue.series[*i].name,
            Card::Continue(card) => &card.title,
        }
    }

    pub fn poster_url<'a>(&'a self, catalogue: &'a XtreamVodCatalogue) -> &'a str {
        match self {
            Card::Movie(i) => &catalogue.movies[*i].poster_url,
            Card::Series(i) => &catalogue.series[*i].poster_url,
            Card::Continue(card) => &card.poster_url,
        }
    }

    pub fn caption(&self, catalogue: &XtreamVodCatalogue, ratings: &Ratings, show_unverified: bool) -> String {
        match self {
            Card::Movie(i) => {
                let m = &catalogue.movies[*i];
                ratings.caption(Tab::Movies, &m.name, &m.year, &m.rating, show_unverified)
            }
            Card::Series(i) => {
                let s = &catalogue.series[*i];
                ratings.caption(Tab::Series, &s.name, &s.year, &s.rating, show_unverified)
            }
            Card::Continue(card) => card.subtitle.clone(),
        }
    }

    pub fn description<'a>(&'a self, catalogue: &'a XtreamVodCatalogue) -> &'a str {
        match self {
            Card::Movie(i) => &catalogue.movies[*i].description,
            Card::Series(i) => &catalogue.series[*i].description,
            Card::Continue(_) => "",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Shelf {
    pub title: String,
    /// The shelf's category; empty for "Recently added" and "Continue watching".
    pub category: String,
    pub cards: Vec<Card>,
}

/// "Continue watching" for the tab: a finished film is not offered again, a series is (its next episode, from
/// its page).
pub fn continue_shelf(entries: &[VodProgressEntry], tab: Tab, catalogue: &XtreamVodCatalogue) -> Option<Shelf> {
    let kind = tab.kind();
    let mut cards = Vec::new();
    for entry in entries.iter().filter(|e| e.kind == kind && !(e.finished && kind == "movie")).take(SHELF_ITEM_CAP) {
        let finished_series = if entry.finished {
            catalogue.series.iter().position(|s| s.source_id == entry.source_id && s.id == entry.item_id)
        } else {
            None
        };
        if entry.finished && finished_series.is_none() {
            continue;
        }
        let progress = (finished_series.is_none() && entry.duration_seconds > 0.0)
            .then(|| (entry.position_seconds / entry.duration_seconds).clamp(0.0, 1.0));
        cards.push(Card::Continue(Box::new(ContinueCard {
            key: format!("cw/{}/{}/{}", entry.kind, entry.source_id, entry.item_id),
            title: entry.title.clone(),
            subtitle: entry.subtitle.clone(),
            poster_url: entry.poster_url.clone(),
            progress,
            resume: finished_series.is_none().then(|| resume_playable(entry)),
            series: finished_series,
        })));
    }
    (!cards.is_empty()).then(|| Shelf { title: t("Continue watching").into(), category: String::new(), cards })
}

/// Groups a list by category in first-appearance order; empty categories are skipped.
fn groups<'a, T>(items: &'a [T], category: impl Fn(&'a T) -> &'a str) -> Vec<(&'a str, Vec<usize>)> {
    let mut order: Vec<(&str, Vec<usize>)> = Vec::new();
    let mut at: HashMap<&str, usize> = HashMap::new();
    for (index, item) in items.iter().enumerate() {
        let name = category(item);
        if name.is_empty() {
            continue;
        }
        match at.get(name) {
            Some(&slot) => order[slot].1.push(index),
            None => {
                at.insert(name, order.len());
                order.push((name, vec![index]));
            }
        }
    }
    order
}

/// Items grouped by category, in first-appearance order.
type Groups<'a> = Vec<(&'a str, Vec<usize>)>;

/// Home screen shelves: "Continue watching", "Recently added", then one per category, freshest first (the
/// catalogue is already newest first).
pub fn shelves(catalogue: &XtreamVodCatalogue, tab: Tab, entries: &[VodProgressEntry]) -> Vec<Shelf> {
    let mut shelves: Vec<Shelf> = continue_shelf(entries, tab, catalogue).into_iter().collect();
    let (count, grouped, added): (usize, Groups, Box<dyn Fn(usize) -> i64 + '_>) = match tab {
        Tab::Movies => (
            catalogue.movies.len(),
            groups(&catalogue.movies, |m: &XtreamVodMovie| m.category.as_str()),
            Box::new(|i| catalogue.movies[i].added),
        ),
        Tab::Series => (
            catalogue.series.len(),
            groups(&catalogue.series, |s: &XtreamVodSeries| s.category.as_str()),
            Box::new(|i| catalogue.series[i].added),
        ),
    };
    let card = |i: usize| if tab == Tab::Movies { Card::Movie(i) } else { Card::Series(i) };
    if count > 0 {
        shelves.push(Shelf {
            title: t("Recently added").into(),
            category: String::new(),
            cards: (0..count.min(SHELF_ITEM_CAP)).map(card).collect(),
        });
    }
    let mut grouped = grouped;
    grouped.sort_by_key(|(_, items)| std::cmp::Reverse(items.iter().map(|&i| added(i)).max().unwrap_or(0)));
    for (name, items) in grouped.into_iter().take(SHELF_COUNT) {
        shelves.push(Shelf {
            title: name.to_owned(),
            category: name.to_owned(),
            cards: items.into_iter().take(SHELF_ITEM_CAP).map(card).collect(),
        });
    }
    shelves
}

/// A category tile: name, title count, and four posters for its mosaic.
#[derive(Clone, Debug, PartialEq)]
pub struct CategoryTile {
    pub name: String,
    pub subtitle: String,
    pub posters: [String; 4],
}

/// Every category as a tile, largest first.
pub fn category_tiles<'a>(catalogue: &'a XtreamVodCatalogue, tab: Tab) -> Vec<CategoryTile> {
    let (mut grouped, poster): (Groups, Box<dyn Fn(usize) -> &'a str + 'a>) = match tab {
        Tab::Movies => {
            (groups(&catalogue.movies, |m: &XtreamVodMovie| m.category.as_str()), Box::new(|i| catalogue.movies[i].poster_url.as_str()))
        }
        Tab::Series => {
            (groups(&catalogue.series, |s: &XtreamVodSeries| s.category.as_str()), Box::new(|i| catalogue.series[i].poster_url.as_str()))
        }
    };
    grouped.sort_by_key(|(_, items)| std::cmp::Reverse(items.len()));
    grouped
        .into_iter()
        .take(CATEGORY_TILES)
        .map(|(name, items)| CategoryTile {
            name: name.to_owned(),
            subtitle: f("{0} titles in this category", &[&items.len()]),
            posters: mosaic_posters(items.iter().map(|&i| poster(i))),
        })
        .collect()
}

/// Four posters for a mosaic, repeated when the category has fewer than four.
pub fn mosaic_posters<'a>(urls: impl Iterator<Item = &'a str>) -> [String; 4] {
    let with: Vec<&str> = urls.filter(|u| !u.is_empty()).take(24).collect();
    if with.is_empty() {
        return Default::default();
    }
    std::array::from_fn(|i| with[i % with.len()].to_owned())
}

/// The tab's distinct categories, by name.
pub fn categories(catalogue: &XtreamVodCatalogue, tab: Tab) -> Vec<String> {
    let mut names: Vec<String> = match tab {
        Tab::Movies => catalogue.movies.iter().map(|m| m.category.clone()).collect(),
        Tab::Series => catalogue.series.iter().map(|s| s.category.clone()).collect(),
    };
    names.retain(|n| !n.is_empty());
    let mut seen = HashSet::new();
    names.retain(|n| seen.insert(n.clone()));
    names.sort_by_cached_key(|n| fold(n));
    names
}

/// The tab's distinct categories with their title counts, by name.
pub fn category_counts(catalogue: &XtreamVodCatalogue, tab: Tab) -> Vec<(String, usize)> {
    let mut counts: HashMap<&str, usize> = HashMap::new();
    let names: Box<dyn Iterator<Item = &str>> = match tab {
        Tab::Movies => Box::new(catalogue.movies.iter().map(|m| m.category.as_str())),
        Tab::Series => Box::new(catalogue.series.iter().map(|s| s.category.as_str())),
    };
    for name in names.filter(|n| !n.is_empty()) {
        *counts.entry(name).or_default() += 1;
    }
    let mut list: Vec<(String, usize)> = counts.into_iter().map(|(name, count)| (name.to_owned(), count)).collect();
    list.sort_by_cached_key(|(name, _)| fold(name));
    list
}

/// Every title already in "Continue watching", as "kind/source/id".
pub fn watching_keys(entries: &[VodProgressEntry]) -> HashSet<String> {
    entries.iter().map(|e| format!("{}/{}/{}", e.kind, e.source_id, e.item_id)).collect()
}

/// A small PRNG for the featured pick; nothing here needs better.
pub struct Shuffle(u64);

impl Shuffle {
    pub fn new(seed: u64) -> Self {
        Self(seed | 1)
    }

    pub fn from_clock() -> Self {
        let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(7, |d| d.as_nanos());
        Self::new(nanos as u64)
    }

    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    /// A number in `from..to`.
    fn between(&mut self, from: usize, to: usize) -> usize {
        from + (self.next() % (to - from) as u64) as usize
    }
}

/// A few featured titles: a varied sample, one per duplicate provider entry (the newest), none already in
/// "Continue watching". `keys` are the tab's [`hero_title_key`]s, in catalogue order.
pub fn hero_pick(catalogue: &XtreamVodCatalogue, tab: Tab, watching: &HashSet<String>, rng: &mut Shuffle, keys: &[String]) -> Vec<Card> {
    // Parse "kind/source/id" once, for the tab's kind.
    let watched: HashSet<(i64, &str)> = watching
        .iter()
        .filter_map(|key| {
            let mut parts = key.splitn(3, '/');
            let (kind, source, id) = (parts.next()?, parts.next()?, parts.next()?);
            (kind == tab.kind()).then_some(())?;
            let number: i64 = source.parse().ok()?;
            // Only what the key's own spelling of the number would have matched.
            (number.to_string() == source).then_some((number, id))
        })
        .collect();
    let items: Vec<(usize, i64)> = match tab {
        Tab::Movies => catalogue
            .movies
            .iter()
            .enumerate()
            .filter(|(_, m)| !watched.contains(&(m.source_id, m.id.as_str())))
            .map(|(i, m)| (i, m.added))
            .collect(),
        Tab::Series => catalogue
            .series
            .iter()
            .enumerate()
            .filter(|(_, s)| !watched.contains(&(s.source_id, s.id.as_str())))
            .map(|(i, s)| (i, s.added))
            .collect(),
    };
    let mut pool: Vec<(usize, i64)> = Vec::new();
    let mut at: HashMap<&str, usize> = HashMap::new();
    for (index, added) in items {
        let Some(key) = keys.get(index) else { continue };
        match at.get(key.as_str()) {
            Some(&slot) => {
                if added > pool[slot].1 {
                    pool[slot] = (index, added);
                }
            }
            None => {
                at.insert(key, pool.len());
                pool.push((index, added));
            }
        }
    }
    // Only the first few slots are shuffled, since only those are taken.
    for index in 0..pool.len().min(HERO_SLIDE_COUNT) {
        let other = rng.between(index, pool.len());
        pool.swap(index, other);
    }
    pool.into_iter()
        .take(HERO_SLIDE_COUNT)
        .map(|(i, _)| if tab == Tab::Movies { Card::Movie(i) } else { Card::Series(i) })
        .collect()
}

/// Advanced search filters; a title unknown to the TMDB cache is excluded.
pub struct Advanced<'a> {
    pub metadata: &'a HashMap<String, TmdbCacheEntry>,
    pub genre: Option<&'a str>,
    pub min_rating: Option<f64>,
    pub from_year: i32,
    pub to_year: i32,
}

impl Advanced<'_> {
    /// Whether a title matches, `key` being its [`title_key`].
    fn matches_key(&self, key: &str, name: &str, year: &str) -> bool {
        let Some(metadata) = self.metadata.get(key) else { return false };
        if self.min_rating.is_some_and(|minimum| metadata.rating < minimum) {
            return false;
        }
        if let Some(genre) = self.genre.filter(|g| !g.is_empty()) {
            if !metadata.genres.split(',').map(str::trim).any(|g| g.eq_ignore_ascii_case(genre)) {
                return false;
            }
        }
        if self.from_year > 0 || self.to_year > 0 {
            let Some(item) = content_year(year, name) else { return false };
            if (self.from_year > 0 && item < self.from_year) || (self.to_year > 0 && item > self.to_year) {
                return false;
            }
        }
        true
    }
}

/// The minimum rating a "6.0+" option stands for.
pub fn rating_minimum(choice: &str) -> Option<f64> {
    choice.get(..3).and_then(|text| text.parse().ok())
}

/// A year field's number; 0 when unusable.
pub fn year_number(text: &str) -> i32 {
    text.trim().parse().unwrap_or(0)
}

/// Genres known to the cached matches, for the advanced search options.
pub fn genres(metadata: &HashMap<String, TmdbCacheEntry>) -> Vec<String> {
    let mut all: Vec<String> = metadata
        .values()
        .flat_map(|e| e.genres.split(',').map(str::trim).filter(|g| !g.is_empty()).map(str::to_owned))
        .collect::<HashSet<_>>()
        .into_iter()
        .collect();
    all.sort();
    all
}

/// The grid's cards: the tab filtered by category, search text and advanced search, in catalogue order.
#[cfg(test)]
pub fn grid(
    catalogue: &XtreamVodCatalogue,
    tab: Tab,
    category: &str,
    query: &str,
    advanced: Option<&Advanced>,
) -> Vec<Card> {
    grid_keyed(catalogue, tab, category, query, advanced, &SearchKeys::new(std::sync::Arc::new(catalogue.clone()), tab))
}

/// Search and featured-pick keys, computed once per catalogue and tab on first use: every title's folded name,
/// its rating cache key, and its featured-duplicate key.
pub struct SearchKeys {
    catalogue: std::sync::Arc<XtreamVodCatalogue>,
    tab: Tab,
    folded: std::cell::OnceCell<Vec<String>>,
    title_keys: std::cell::OnceCell<Vec<String>>,
    hero_keys: std::cell::OnceCell<Vec<String>>,
}

impl SearchKeys {
    pub fn new(catalogue: std::sync::Arc<XtreamVodCatalogue>, tab: Tab) -> Self {
        Self {
            catalogue,
            tab,
            folded: std::cell::OnceCell::new(),
            title_keys: std::cell::OnceCell::new(),
            hero_keys: std::cell::OnceCell::new(),
        }
    }

    /// Whether these keys belong to `catalogue` and `tab`.
    pub fn is_for(&self, catalogue: &std::sync::Arc<XtreamVodCatalogue>, tab: Tab) -> bool {
        self.tab == tab && std::sync::Arc::ptr_eq(&self.catalogue, catalogue)
    }

    fn each(&self, key: impl Fn(&str, &str) -> String) -> Vec<String> {
        match self.tab {
            Tab::Movies => self.catalogue.movies.iter().map(|m| key(&m.name, &m.year)).collect(),
            Tab::Series => self.catalogue.series.iter().map(|s| key(&s.name, &s.year)).collect(),
        }
    }

    fn folded(&self) -> &[String] {
        self.folded.get_or_init(|| self.each(|name, _| fold(name)))
    }

    fn title_keys(&self) -> &[String] {
        self.title_keys.get_or_init(|| self.each(title_key))
    }

    pub fn hero_keys(&self) -> &[String] {
        self.hero_keys.get_or_init(|| self.each(|name, _| hero_title_key(name)))
    }
}

/// [`grid`] with precomputed search keys.
pub fn grid_keyed(
    catalogue: &XtreamVodCatalogue,
    tab: Tab,
    category: &str,
    query: &str,
    advanced: Option<&Advanced>,
    keys: &SearchKeys,
) -> Vec<Card> {
    let query = fold(query);
    let folded = (!query.is_empty()).then(|| keys.folded());
    let title_keys = advanced.map(|_| keys.title_keys());
    let fits = |index: usize, item_category: &str, name: &str, year: &str| {
        (category.is_empty() || item_category == category)
            && folded.is_none_or(|folded| folded.get(index).is_some_and(|folded| folded.contains(&query)))
            && advanced.is_none_or(|a| title_keys.and_then(|keys| keys.get(index)).is_some_and(|key| a.matches_key(key, name, year)))
    };
    match tab {
        Tab::Movies => catalogue
            .movies
            .iter()
            .enumerate()
            .filter(|(i, m)| fits(*i, &m.category, &m.name, &m.year))
            .map(|(i, _)| Card::Movie(i))
            .collect(),
        Tab::Series => catalogue
            .series
            .iter()
            .enumerate()
            .filter(|(i, s)| fits(*i, &s.category, &s.name, &s.year))
            .map(|(i, _)| Card::Series(i))
            .collect(),
    }
}

/// One title for a film channel: a film or a series episode.
#[derive(Clone, Debug, PartialEq)]
pub struct MovieChannelSource {
    pub source_id: i64,
    pub id: String,
    pub stream_url: String,
    pub content_kind: String,
    pub title: String,
    pub poster_url: String,
    pub seconds: i32,
}

pub fn movie_channel_item(movie: &XtreamVodMovie) -> MovieChannelSource {
    MovieChannelSource {
        source_id: movie.source_id,
        id: movie.id.clone(),
        stream_url: movie.stream_url.clone(),
        content_kind: "movie".into(),
        title: movie.name.clone(),
        poster_url: movie.poster_url.clone(),
        seconds: 0,
    }
}

pub fn episode_channel_item(series: &XtreamVodSeries, episode: &XtreamVodEpisode) -> MovieChannelSource {
    let episode_title =
        if episode.title.is_empty() { f("Episode {0}", &[&episode.number]) } else { episode.title.clone() };
    MovieChannelSource {
        source_id: series.source_id,
        id: episode.id.clone(),
        stream_url: episode.stream_url.clone(),
        content_kind: "series".into(),
        title: format!("{} · S{:02} E{:02} · {episode_title}", series.name, episode.season, episode.number),
        poster_url: series.poster_url.clone(),
        seconds: episode.seconds,
    }
}

/// A film's file extension from its URL, "mp4" when it has no usable one.
pub fn movie_extension(stream_url: &str) -> String {
    let name = stream_url.rsplit(['/', '\\']).next().unwrap_or("");
    let extension = name.rfind('.').map_or("", |at| &name[at + 1..]);
    if (1..=10).contains(&extension.len()) && extension.chars().all(|c| c.is_ascii_alphanumeric()) {
        extension.to_owned()
    } else {
        "mp4".into()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn movie(id: &str, name: &str, category: &str, added: i64) -> XtreamVodMovie {
        XtreamVodMovie {
            id: id.into(),
            name: name.into(),
            category: category.into(),
            poster_url: format!("http://p/{id}.jpg"),
            stream_url: format!("http://s/movie/u/p/{id}.mkv"),
            year: "2020".into(),
            rating: "7.5".into(),
            description: String::new(),
            added,
            source_id: 1,
        }
    }

    fn entry(kind: &str, item: &str, position: f64, duration: f64, finished: bool) -> VodProgressEntry {
        VodProgressEntry {
            kind: kind.into(),
            source_id: 1,
            item_id: item.into(),
            episode_id: "e1".into(),
            stream_url: String::new(),
            title: format!("T{item}"),
            subtitle: "S01E02 · Two".into(),
            poster_url: String::new(),
            position_seconds: position,
            duration_seconds: duration,
            updated_ms: 0,
            profile: "default".into(),
            season: 1,
            episode_number: 2,
            finished,
        }
    }

    #[test]
    fn categories_counted_by_name() {
        let catalogue = XtreamVodCatalogue {
            movies: vec![movie("1", "A", "Drama", 1), movie("2", "B", "action", 2), movie("3", "C", "Drama", 3), movie("4", "D", "", 4)],
            ..Default::default()
        };
        assert_eq!(category_counts(&catalogue, Tab::Movies), vec![("action".to_owned(), 1), ("Drama".to_owned(), 2)]);
        assert!(category_counts(&catalogue, Tab::Series).is_empty());
    }

    #[test]
    fn progress_kept_as_the_window_keeps_it() {
        assert_eq!(progress_to_save(19.9, 6000.0), None);
        assert_eq!(progress_to_save(100.0, 0.0), None);
        assert_eq!(progress_to_save(600.0, 6000.0), Some((600.0, false)));
        // Within the last 30 seconds or 95% through: finished, stored at the end.
        assert_eq!(progress_to_save(5971.0, 6000.0), Some((6000.0, true)));
        assert_eq!(progress_to_save(5700.0, 6000.0), Some((6000.0, true)));
        assert_eq!(progress_to_save(5699.0, 6000.0), Some((5699.0, false)));
        assert_eq!(progress_to_save(40.0, 60.0), Some((60.0, true)));
    }

    #[test]
    fn titles_cleaned_for_lookups() {
        assert_eq!(clean_title("Dune (2021)"), "Dune");
        assert_eq!(clean_title("Dune (2021)  "), "Dune");
        assert_eq!(clean_title("Show [Mon]"), "Show");
        assert_eq!(clean_title("Show (2020) [TR]"), "Show (2020)");
        assert_eq!(clean_title("Film (20211)"), "Film (20211)");
        assert_eq!(clean_title("  Plain  "), "Plain");
        assert_eq!(title_key("Dune (2021)", "2021"), "dune|2021");
        assert_eq!(title_key("İstanbul", ""), "istanbul|");
    }

    #[test]
    fn captions_and_ratings() {
        assert_eq!(subtitle("2020", "7.5"), "2020   ★ 7.5");
        assert_eq!(subtitle("", "0"), "");
        assert_eq!(subtitle("1999", ""), "1999");

        let mut ratings = Ratings::default();
        let catalogue = XtreamVodCatalogue { movies: vec![movie("1", "Dune (2021)", "Sci", 1)], series: vec![] };
        assert_eq!(Card::Movie(0).caption(&catalogue, &ratings, false), "2020");
        assert_eq!(Card::Movie(0).caption(&catalogue, &ratings, true), "2020   ★ 7.5");
        ratings.movie_omdb.insert(
            "dune|2020".into(),
            OmdbCacheEntry {
                kind: "movie".into(),
                title_key: "dune|2020".into(),
                rating: 8.04,
                imdb_id: String::new(),
                genres: String::new(),
                cached_utc: 0,
            },
        );
        assert_eq!(Card::Movie(0).caption(&catalogue, &ratings, false), "2020   ★ 8.0");
    }

    #[test]
    fn years_from_the_provider_or_the_name() {
        assert_eq!(content_year("2001", "x"), Some(2001));
        assert_eq!(content_year("", "Film 1984 cut"), Some(1984));
        assert_eq!(content_year("0", "Film 21984"), None);
        assert_eq!(content_year("1700", "Film (2010)"), Some(2010));
    }

    #[test]
    fn initials_stand_in_for_posters() {
        assert_eq!(initials("dune"), "DU");
        assert_eq!(initials("the matrix reloaded"), "TM");
        assert_eq!(initials(""), "?");
    }

    #[test]
    fn shelves_freshest_categories_first() {
        let movies = vec![
            movie("1", "A", "Old", 10),
            movie("2", "B", "New", 50),
            movie("3", "C", "", 40),
            movie("4", "D", "Old", 20),
            movie("5", "E", "Mid", 30),
        ];
        let catalogue = XtreamVodCatalogue { movies, series: vec![] };
        let built = shelves(&catalogue, Tab::Movies, &[]);
        let titles: Vec<&str> = built.iter().map(|s| s.title.as_str()).collect();
        assert_eq!(titles, ["Recently added", "New", "Mid", "Old"]);
        assert_eq!(built[0].cards.len(), 5);
        assert_eq!(built[3].cards, vec![Card::Movie(0), Card::Movie(3)]);

        let tiles = category_tiles(&catalogue, Tab::Movies);
        assert_eq!(tiles[0].name, "Old");
        assert_eq!(tiles[0].posters, ["http://p/1.jpg", "http://p/4.jpg", "http://p/1.jpg", "http://p/4.jpg"]);
    }

    #[test]
    fn continue_watching_leaves_finished_films_out() {
        let series = XtreamVodSeries {
            id: "9".into(),
            name: "Show".into(),
            category: String::new(),
            poster_url: String::new(),
            year: String::new(),
            rating: String::new(),
            description: String::new(),
            added: 0,
            source_id: 1,
        };
        let catalogue = XtreamVodCatalogue { movies: vec![], series: vec![series] };
        let entries = [
            entry("movie", "1", 100.0, 1000.0, false),
            entry("movie", "2", 1000.0, 1000.0, true),
            entry("series", "9", 1000.0, 1000.0, true),
            entry("series", "8", 1000.0, 1000.0, true),
            entry("series", "7", 250.0, 1000.0, false),
        ];
        let films = continue_shelf(&entries, Tab::Movies, &catalogue).unwrap();
        assert_eq!(films.cards.len(), 1);
        let Card::Continue(card) = &films.cards[0] else { panic!() };
        assert_eq!(card.progress, Some(0.1));
        assert_eq!(card.resume.as_ref().unwrap().resume_seconds, 100.0);

        let shows = continue_shelf(&entries, Tab::Series, &catalogue).unwrap();
        assert_eq!(shows.cards.len(), 2);
        let Card::Continue(finished) = &shows.cards[0] else { panic!() };
        assert_eq!((finished.series, finished.resume.is_none(), finished.progress), (Some(0), true, None));
        let Card::Continue(going) = &shows.cards[1] else { panic!() };
        assert_eq!(going.resume.as_ref().unwrap().name, "T7 · S01E02 · Two");
    }

    #[test]
    fn hero_keeps_one_of_each_title() {
        let movies = vec![
            movie("1", "Dune (2021)", "", 1),
            movie("2", "Dune", "", 5),
            movie("3", "Other", "", 2),
            movie("4", "Watched", "", 9),
        ];
        let catalogue = XtreamVodCatalogue { movies, series: vec![] };
        let watching: HashSet<String> = ["movie/1/4".to_owned()].into();
        let keys = SearchKeys::new(std::sync::Arc::new(catalogue.clone()), Tab::Movies);
        let mut picked = hero_pick(&catalogue, Tab::Movies, &watching, &mut Shuffle::new(42), keys.hero_keys());
        picked.sort_by_key(|c| match c {
            Card::Movie(i) => *i,
            _ => usize::MAX,
        });
        assert_eq!(picked, vec![Card::Movie(1), Card::Movie(2)]);
    }

    #[test]
    fn grid_narrowed_by_category_text_and_metadata() {
        let catalogue = XtreamVodCatalogue {
            movies: vec![movie("1", "Kırmızı", "A", 1), movie("2", "Blue", "B", 1), movie("3", "IRIS", "A", 1)],
            series: vec![],
        };
        assert_eq!(grid(&catalogue, Tab::Movies, "A", "", None).len(), 2);
        assert_eq!(grid(&catalogue, Tab::Movies, "", "iris", None), vec![Card::Movie(2)]);
        assert_eq!(grid(&catalogue, Tab::Movies, "", "KIR", None), vec![Card::Movie(0)]);

        let mut metadata = HashMap::new();
        metadata.insert(
            "blue|2020".to_owned(),
            TmdbCacheEntry {
                kind: "movie".into(),
                title_key: "blue|2020".into(),
                rating: 7.2,
                backdrop_url: String::new(),
                overview: String::new(),
                genres: "Drama, Crime".into(),
                language: String::new(),
                cached_utc: 0,
            },
        );
        let advanced = Advanced { metadata: &metadata, genre: Some("crime"), min_rating: Some(7.0), from_year: 2019, to_year: 0 };
        assert_eq!(grid(&catalogue, Tab::Movies, "", "", Some(&advanced)), vec![Card::Movie(1)]);
        let strict = Advanced { min_rating: rating_minimum("8.0+"), ..advanced };
        assert!(grid(&catalogue, Tab::Movies, "", "", Some(&strict)).is_empty());
        assert_eq!(genres(&metadata), ["Crime", "Drama"]);
    }

    #[test]
    fn channel_items_and_extensions() {
        assert_eq!(movie_extension("http://s/movie/u/p/12.mkv"), "mkv");
        assert_eq!(movie_extension("http://s/movie/u/p/12"), "mp4");
        assert_eq!(movie_extension("http://s/movie/u/p/12.a-b"), "mp4");
        let m = movie("5", "Film", "", 0);
        assert_eq!(movie_channel_item(&m).content_kind, "movie");
        let playable = movie_playable(&m);
        assert_eq!((playable.kind.as_str(), playable.subtitle.as_str()), ("movie", "2020   ★ 7.5"));
    }

    #[test]
    fn episodes_labelled_as_synced_progress_has_them() {
        let series = XtreamVodSeries {
            id: "9".into(),
            name: "Show".into(),
            category: String::new(),
            poster_url: "p".into(),
            year: String::new(),
            rating: String::new(),
            description: String::new(),
            added: 0,
            source_id: 3,
        };
        let episode = XtreamVodEpisode {
            id: "77".into(),
            season: 1,
            number: 5,
            title: String::new(),
            stream_url: "u".into(),
            description: String::new(),
            seconds: 0,
        };
        let playable = episode_playable(&series, &episode, "Episode 5");
        assert_eq!(playable.subtitle, "S01E05 · Episode 5");
        assert_eq!(playable.name, "Show · S01E05 · Episode 5");
        assert_eq!((playable.item_id.as_str(), playable.episode_id.as_str()), ("9", "77"));
    }

    /// Reference featured pick: every key rebuilt, the whole pool shuffled.
    fn hero_pick_as_it_was(catalogue: &XtreamVodCatalogue, watching: &HashSet<String>, rng: &mut Shuffle) -> Vec<Card> {
        let items: Vec<(usize, i64, String)> = catalogue
            .movies
            .iter()
            .enumerate()
            .filter(|(_, m)| !watching.contains(&format!("movie/{}/{}", m.source_id, m.id)))
            .map(|(i, m)| (i, m.added, hero_title_key(&m.name)))
            .collect();
        let mut pool: Vec<(usize, i64)> = Vec::new();
        let mut at: HashMap<String, usize> = HashMap::new();
        for (index, added, key) in items {
            match at.get(&key) {
                Some(&slot) => {
                    if added > pool[slot].1 {
                        pool[slot] = (index, added);
                    }
                }
                None => {
                    at.insert(key, pool.len());
                    pool.push((index, added));
                }
            }
        }
        for index in 0..pool.len() {
            let other = rng.between(index, pool.len());
            pool.swap(index, other);
        }
        pool.into_iter().take(HERO_SLIDE_COUNT).map(|(i, _)| Card::Movie(i)).collect()
    }

    #[test]
    fn hero_pick_picks_as_it_did() {
        let mut catalogue = large_catalogue(2000);
        // Duplicates by title; the newer one is kept.
        catalogue.movies[5].name = "Night (2001)".into();
        catalogue.movies[9].name = "night".into();
        let watching: HashSet<String> = ["movie/2/1", "movie/1/3", "movie/01/6", "series/1/9"].iter().map(|k| (*k).to_owned()).collect();
        let keys = SearchKeys::new(std::sync::Arc::new(catalogue.clone()), Tab::Movies);
        for seed in [1, 7, 42, 99_991] {
            let now = hero_pick(&catalogue, Tab::Movies, &watching, &mut Shuffle::new(seed), keys.hero_keys());
            assert_eq!(now, hero_pick_as_it_was(&catalogue, &watching, &mut Shuffle::new(seed)), "seed {seed}");
        }
    }

    /// A catalogue the size of a large provider's: `count` films in a few hundred categories.
    fn large_catalogue(count: usize) -> XtreamVodCatalogue {
        let words = ["Kırmızı", "Blue", "IRIS", "Gece", "Dune", "Ölüm", "Night", "Road", "İstanbul", "Star"];
        let movies = (0..count)
            .map(|i| {
                let name = format!("{} {} {} ({})", words[i % 10], words[(i / 10) % 10], i, 1950 + i % 75);
                let mut m = movie(&i.to_string(), &name, &format!("Category {}", (i * 7919) % 400), (count - i) as i64);
                m.source_id = 1 + (i % 3) as i64;
                m
            })
            .collect();
        XtreamVodCatalogue { movies, series: vec![] }
    }

    /// Reference search: every name folded again on every search.
    fn grid_folding_each_time(catalogue: &XtreamVodCatalogue, category: &str, query: &str) -> Vec<Card> {
        let query = fold(query);
        catalogue
            .movies
            .iter()
            .enumerate()
            .filter(|(_, m)| (category.is_empty() || m.category == category) && (query.is_empty() || fold(&m.name).contains(&query)))
            .map(|(i, _)| Card::Movie(i))
            .collect()
    }

    #[test]
    fn search_keys_find_what_folding_each_time_finds() {
        let catalogue = large_catalogue(3000);
        let keys = SearchKeys::new(std::sync::Arc::new(catalogue.clone()), Tab::Movies);
        for (category, query) in [("", "kir"), ("", "IRIS"), ("Category 7", ""), ("Category 7", "night"), ("", "istanbul 2"), ("", "zz")] {
            let keyed = grid_keyed(&catalogue, Tab::Movies, category, query, None, &keys);
            assert_eq!(keyed, grid_folding_each_time(&catalogue, category, query), "{category:?} {query:?}");
        }
        // The advanced search uses the same keys as the rating caches.
        let first = &catalogue.movies[0];
        let mut metadata = HashMap::new();
        metadata.insert(
            title_key(&first.name, &first.year),
            TmdbCacheEntry {
                kind: "movie".into(),
                title_key: title_key(&first.name, &first.year),
                rating: 8.0,
                backdrop_url: String::new(),
                overview: String::new(),
                genres: "Drama".into(),
                language: String::new(),
                cached_utc: 0,
            },
        );
        let advanced = Advanced { metadata: &metadata, genre: Some("drama"), min_rating: Some(7.0), from_year: 0, to_year: 0 };
        assert_eq!(grid_keyed(&catalogue, Tab::Movies, "", "", Some(&advanced), &keys), vec![Card::Movie(0)]);
    }

    #[test]
    fn categories_in_folded_order_first_spelling_first() {
        let catalogue = XtreamVodCatalogue {
            movies: vec![movie("1", "A", "beta", 1), movie("2", "B", "Alpha", 2), movie("3", "C", "BETA", 3), movie("4", "D", "alpha", 4)],
            series: vec![],
        };
        assert_eq!(categories(&catalogue, Tab::Movies), ["Alpha", "alpha", "beta", "BETA"]);
    }

    /// Times the films page computations on a 50,000-film catalogue. Run with
    /// `cargo test vod_catalogue_timings -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn vod_catalogue_timings() {
        use std::time::Instant;
        let catalogue = large_catalogue(50_000);
        let time = |label: &str, run: &mut dyn FnMut() -> usize| {
            let started = Instant::now();
            let mut size = 0;
            for _ in 0..3 {
                size = run();
            }
            println!("{label:<46} {:>9.2} ms  ({size})", started.elapsed().as_secs_f64() * 1000. / 3.);
        };
        time("shelves", &mut || shelves(&catalogue, Tab::Movies, &[]).len());
        time("category tiles", &mut || category_tiles(&catalogue, Tab::Movies).len());
        time("category counts (side panel)", &mut || category_counts(&catalogue, Tab::Movies).len());
        time("categories (drop-down), as it was", &mut || {
            let mut names: Vec<String> = catalogue.movies.iter().map(|m| m.category.clone()).collect();
            names.retain(|n| !n.is_empty());
            let mut seen = HashSet::new();
            names.retain(|n| seen.insert(n.clone()));
            names.sort_by_key(|n| fold(n));
            names.len()
        });
        time("categories (drop-down)", &mut || categories(&catalogue, Tab::Movies).len());
        let watching: HashSet<String> = ["movie/2/1", "movie/1/3", "series/1/9"].iter().map(|k| (*k).to_owned()).collect();
        time("hero pick, as it was", &mut || hero_pick_as_it_was(&catalogue, &watching, &mut Shuffle::new(7)).len());
        let arc = std::sync::Arc::new(catalogue.clone());
        let keys = SearchKeys::new(arc.clone(), Tab::Movies);
        time("hero keys, once a catalogue", &mut || keys.hero_keys().len());
        time("hero pick with the keys", &mut || hero_pick(&catalogue, Tab::Movies, &watching, &mut Shuffle::new(7), keys.hero_keys()).len());
        time("search, every name folded each time", &mut || grid_folding_each_time(&catalogue, "", "night").len());
        time("search keys, once a catalogue", &mut || keys.folded().len());
        time("search with the keys", &mut || grid_keyed(&catalogue, Tab::Movies, "", "night", None, &keys).len());
        let metadata = HashMap::new();
        let advanced = Advanced { metadata: &metadata, genre: None, min_rating: None, from_year: 2000, to_year: 0 };
        time("detailed search, keys made each time", &mut || {
            catalogue.movies.iter().filter(|m| advanced.matches_key(&title_key(&m.name, &m.year), &m.name, &m.year)).count()
        });
        time("rating keys, once a catalogue", &mut || keys.title_keys().len());
        time("detailed search with the keys", &mut || grid_keyed(&catalogue, Tab::Movies, "", "", Some(&advanced), &keys).len());
    }
}
