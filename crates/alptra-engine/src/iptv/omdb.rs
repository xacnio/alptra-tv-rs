//! omdbapi.com, read only as a second opinion where TMDB has nothing: a rating worth trusting, never the
//! picture (it gives only a poster).

use serde_json::Value;

use super::youtube::escape_data;

/// An IMDB rating, its own id (bridging back to IMDB), and the genres OMDb gives for it.
#[derive(Clone, Debug, PartialEq)]
pub struct OmdbMatch {
    pub rating: f64,
    pub imdb_id: String,
    pub genres: String,
}

pub struct OmdbClient {
    http: ureq::Agent,
    api_key: String,
}

impl OmdbClient {
    pub fn new(http: ureq::Agent, api_key: &str) -> Self {
        Self { http, api_key: api_key.to_owned() }
    }

    pub fn find_movie(&self, title: &str, year: &str) -> Option<OmdbMatch> {
        self.search("movie", title, year)
    }

    pub fn find_series(&self, title: &str, year: &str) -> Option<OmdbMatch> {
        self.search("series", title, year)
    }

    fn search(&self, kind: &str, title: &str, year: &str) -> Option<OmdbMatch> {
        let mut url = format!(
            "https://www.omdbapi.com/?apikey={}&type={kind}&t={}",
            escape_data(&self.api_key),
            escape_data(title)
        );
        if !year.is_empty() {
            url += &format!("&y={}", escape_data(year));
        }
        let body = self.http.get(&url).call().ok()?.into_string().ok()?;
        parse(&body)
    }
}

pub(crate) fn parse(json: &str) -> Option<OmdbMatch> {
    let root: Value = serde_json::from_str(json).ok()?;
    if text(&root, "Response") != "True" {
        return None;
    }
    let rating: f64 = text(&root, "imdbRating").trim().parse().ok().filter(|r: &f64| *r > 0.0)?;
    Some(OmdbMatch { rating, imdb_id: text(&root, "imdbID").into(), genres: text(&root, "Genre").into() })
}

fn text<'a>(item: &'a Value, name: &str) -> &'a str {
    item.get(name).and_then(Value::as_str).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_a_rating() {
        let found = parse(r#"{"Response":"True","imdbRating":"8.1","imdbID":"tt1","Genre":"Drama"}"#).unwrap();
        assert_eq!(found, OmdbMatch { rating: 8.1, imdb_id: "tt1".into(), genres: "Drama".into() });
        assert_eq!(parse(r#"{"Response":"True","imdbRating":"N/A"}"#), None);
        assert_eq!(parse(r#"{"Response":"False"}"#), None);
    }
}
