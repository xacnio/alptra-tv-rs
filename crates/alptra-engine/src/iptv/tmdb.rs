//! themoviedb.org, read only to give a film or series catalogue a rating worth trusting and a wide picture:
//! a provider's own rating is sometimes unreliable or on another scale, and Xtream gives only a poster.

use serde_json::Value;

use super::youtube::escape_data;

const IMAGE_BASE: &str = "https://image.tmdb.org/t/p/w1280";

/// How many votes a rating needs behind it before it is trusted: a handful of hype votes for a trailer or a
/// fan upload let a "perfect" 10 through.
const MINIMUM_VOTES: i32 = 200;

/// A match good enough to trust: a rating with real votes behind it. `backdrop_url` is empty where TMDB has
/// the title but no wide picture for it; the rating is still worth having.
#[derive(Clone, Debug, PartialEq)]
pub struct TmdbMatch {
    pub rating: f64,
    pub backdrop_url: String,
    pub overview: String,
    pub genres: String,
}

pub struct TmdbClient {
    http: ureq::Agent,
    api_key: String,
}

impl TmdbClient {
    /// The application's agent has a ten-second timeout; the key is the user's own.
    pub fn new(http: ureq::Agent, api_key: &str) -> Self {
        Self { http, api_key: api_key.to_owned() }
    }

    /// `language` is a TMDB locale ("tr-TR", "de-DE"), empty for its English default. Only the overview comes
    /// back in it; genre names are this module's fixed English list, translated where shown.
    pub fn find_movie(&self, title: &str, year: &str, language: &str) -> Option<TmdbMatch> {
        self.search("movie", title, year, language)
    }

    pub fn find_series(&self, title: &str, year: &str, language: &str) -> Option<TmdbMatch> {
        self.search("tv", title, year, language)
    }

    fn search(&self, kind: &str, title: &str, year: &str, language: &str) -> Option<TmdbMatch> {
        let mut url = format!(
            "https://api.themoviedb.org/3/search/{kind}?api_key={}&query={}",
            escape_data(&self.api_key),
            escape_data(title)
        );
        if !year.is_empty() {
            url += &format!("&year={}", escape_data(year));
        }
        if !language.is_empty() {
            url += &format!("&language={}", escape_data(language));
        }
        let body = self.http.get(&url).call().ok()?.into_string().ok()?;
        parse(kind, &body)
    }
}

pub(crate) fn parse(kind: &str, json: &str) -> Option<TmdbMatch> {
    let root: Value = serde_json::from_str(json).ok()?;
    let results = root.get("results")?.as_array()?;
    for result in results {
        let rating = number(result, "vote_average");
        if (number(result, "vote_count") as i32) < MINIMUM_VOTES {
            continue;
        }
        let backdrop = text(result, "backdrop_path");
        return Some(TmdbMatch {
            rating,
            backdrop_url: if backdrop.is_empty() { String::new() } else { format!("{IMAGE_BASE}{backdrop}") },
            overview: text(result, "overview").to_owned(),
            genres: genre_names(result, kind == "movie"),
        });
    }
    None
}

// TMDB's own genre lists, fixed and documented rather than looked up every time.
fn movie_genre(id: i64) -> Option<&'static str> {
    Some(match id {
        28 => "Action",
        12 => "Adventure",
        16 => "Animation",
        35 => "Comedy",
        80 => "Crime",
        99 => "Documentary",
        18 => "Drama",
        10751 => "Family",
        14 => "Fantasy",
        36 => "History",
        27 => "Horror",
        10402 => "Music",
        9648 => "Mystery",
        10749 => "Romance",
        878 => "Science Fiction",
        10770 => "TV Movie",
        53 => "Thriller",
        10752 => "War",
        37 => "Western",
        _ => return None,
    })
}

fn tv_genre(id: i64) -> Option<&'static str> {
    Some(match id {
        10759 => "Action & Adventure",
        16 => "Animation",
        35 => "Comedy",
        80 => "Crime",
        99 => "Documentary",
        18 => "Drama",
        10751 => "Family",
        10762 => "Kids",
        9648 => "Mystery",
        10763 => "News",
        10764 => "Reality",
        10765 => "Sci-Fi & Fantasy",
        10766 => "Soap",
        10767 => "Talk",
        10768 => "War & Politics",
        37 => "Western",
        _ => return None,
    })
}

fn genre_names(item: &Value, movie: bool) -> String {
    let Some(ids) = item.get("genre_ids").and_then(Value::as_array) else {
        return String::new();
    };
    ids.iter()
        .filter_map(Value::as_i64)
        .filter_map(|id| if movie { movie_genre(id) } else { tv_genre(id) })
        .collect::<Vec<_>>()
        .join(", ")
}

fn number(item: &Value, name: &str) -> f64 {
    item.get(name).and_then(Value::as_f64).unwrap_or(0.0)
}

fn text<'a>(item: &'a Value, name: &str) -> &'a str {
    item.get(name).and_then(Value::as_str).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn takes_the_first_with_enough_votes() {
        let json = r#"{"results":[
            {"vote_average":10,"vote_count":24,"backdrop_path":"/a.jpg"},
            {"vote_average":7.4,"vote_count":5000,"backdrop_path":null,"overview":"O","genre_ids":[28,10759,18]}]}"#;
        let found = parse("movie", json).unwrap();
        assert_eq!(found.rating, 7.4);
        assert_eq!(found.backdrop_url, "");
        assert_eq!(found.genres, "Action, Drama");
        assert_eq!(parse("tv", json).unwrap().genres, "Action & Adventure, Drama");
        assert_eq!(parse("tv", r#"{"results":{}}"#), None);
    }
}
