//! The Xtream Codes player API, which most IPTV panels speak: `player_api.php` signs in and lists the
//! live categories and streams, `/live/user/pass/id.ts` plays one, and `xmltv.php` is the guide.
//!
//! Panels are loose with types: the same field arrives as a number from one and a string from another,
//! so every value is read through [`text`].

use std::collections::HashMap;
use std::io::Read;

use chrono::{DateTime, Utc};
use serde_json::Value;

use super::catchup;
use super::models::{IptvError, PlaylistEntry};
use super::refresher::{escape_data_string, io_error, transport_error};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct XtreamAccount {
    pub status: String,
    pub expires_utc: Option<DateTime<Utc>>,
    pub formats: Vec<String>,
}

/// A film of the catalogue. `source_id` is 0 from the client; the caller merging several accounts fills it in
/// so playback knows which account to ask.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct XtreamVodMovie {
    pub id: String,
    pub name: String,
    pub category: String,
    pub poster_url: String,
    pub stream_url: String,
    pub year: String,
    pub rating: String,
    pub description: String,
    pub added: i64,
    pub source_id: i64,
}

/// A series entry; episodes are asked for only once the series is opened.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct XtreamVodSeries {
    pub id: String,
    pub name: String,
    pub category: String,
    pub poster_url: String,
    pub year: String,
    pub rating: String,
    pub description: String,
    pub added: i64,
    pub source_id: i64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct XtreamVodEpisode {
    pub id: String,
    pub season: i32,
    pub number: i32,
    pub title: String,
    pub stream_url: String,
    pub description: String,
    pub seconds: i32,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct XtreamVodCatalogue {
    pub movies: Vec<XtreamVodMovie>,
    pub series: Vec<XtreamVodSeries>,
}

pub struct XtreamClient {
    http: ureq::Agent,
    server: String,
    username: String,
    password: String,
}

impl XtreamClient {
    pub fn new(http: ureq::Agent, server: &str, username: &str, password: &str) -> Self {
        Self { http, server: normalise_server(server), username: username.into(), password: password.into() }
    }

    pub fn server(&self) -> &str {
        &self.server
    }

    pub fn guide_url(&self) -> String {
        format!("{}/xmltv.php?username={}&password={}", self.server, escape(&self.username), escape(&self.password))
    }

    pub fn sign_in(&self) -> Result<XtreamAccount, IptvError> {
        let answer = self.get_json(&self.api(None))?;
        let user = answer.get("user_info").filter(|user| user.is_object());
        let Some(user) = user else {
            return Err(IptvError::new("The server did not answer as an Xtream Codes server."));
        };

        if text(user, "auth") != "1" {
            return Err(IptvError::new("The user name or password was not accepted."));
        }

        let status = text(user, "status");
        if !status.is_empty() && !status.eq_ignore_ascii_case("Active") {
            return Err(IptvError::with_detail("The account is not active", status));
        }

        let expires = text(user, "exp_date")
            .parse::<i64>()
            .ok()
            .filter(|seconds| *seconds > 0)
            .and_then(|seconds| DateTime::from_timestamp(seconds, 0));
        if let Some(expires) = expires.filter(|expires| *expires < Utc::now()) {
            return Err(IptvError::with_detail("The account has expired", expires.format("%Y-%m-%d").to_string()));
        }

        let formats = match user.get("allowed_output_formats") {
            Some(Value::Array(list)) => list.iter().map(element_text).collect(),
            _ => Vec::new(),
        };
        Ok(XtreamAccount { status, expires_utc: expires, formats })
    }

    pub fn live_streams(&self, account: &XtreamAccount) -> Result<Vec<PlaylistEntry>, IptvError> {
        let groups = self.categories("get_live_categories", false)?;

        // A transport stream starts sooner than HLS and is what a receiver expects; HLS only where the
        // account is not allowed it.
        let extension = if account.formats.is_empty() || account.formats.iter().any(|f| f.eq_ignore_ascii_case("ts")) {
            "ts"
        } else {
            "m3u8"
        };

        let streams = self.get_json(&self.api(Some("get_live_streams")))?;
        let Value::Array(streams) = streams else {
            return Err(IptvError::new("The server sent no channel list."));
        };

        let mut entries = Vec::new();
        for stream in &streams {
            let id = text(stream, "stream_id");
            if id.is_empty() {
                continue;
            }
            let name = text(stream, "name").trim().to_owned();
            // The panel says per channel whether it keeps an archive and for how many days; the address
            // of a moment in it is the same shape for every channel of the account.
            let archived = archived(stream);
            entries.push(PlaylistEntry {
                name: name.clone(),
                group: groups.get(&text(stream, "category_id")).cloned().unwrap_or_default(),
                logo_url: text(stream, "stream_icon"),
                stream_url: format!(
                    "{}/live/{}/{}/{id}.{extension}",
                    self.server,
                    escape(&self.username),
                    escape(&self.password)
                ),
                tvg_id: text(stream, "epg_channel_id"),
                tvg_name: name,
                is_radio: text(stream, "stream_type").eq_ignore_ascii_case("radio_streams"),
                catchup_mode: if archived > 0 { catchup::XTREAM.into() } else { String::new() },
                catchup_source: if archived > 0 {
                    catchup::xtream_template(&self.server, &self.username, &self.password, &id)
                } else {
                    String::new()
                },
                catchup_days: archived,
                catchup_seconds: archived.saturating_mul(24 * 60 * 60),
                ..Default::default()
            });
        }
        Ok(entries)
    }

    /// The film catalogue, kept out of the live-channel list.
    pub fn vod_movies(&self) -> Result<Vec<XtreamVodMovie>, IptvError> {
        let groups = self.categories("get_vod_categories", true)?;
        let streams = self.get_json(&self.api(Some("get_vod_streams")))?;
        let Value::Array(streams) = streams else {
            return Err(IptvError::new("The server sent no film catalogue."));
        };

        let mut movies = Vec::new();
        for stream in &streams {
            let id = text(stream, "stream_id");
            let name = text(stream, "name").trim().to_owned();
            if id.is_empty() || name.is_empty() {
                continue;
            }
            let extension = container(&text(stream, "container_extension"));
            movies.push(XtreamVodMovie {
                category: groups.get(&text(stream, "category_id")).cloned().unwrap_or_default(),
                poster_url: text(stream, "stream_icon"),
                stream_url: format!(
                    "{}/movie/{}/{}/{id}.{extension}",
                    self.server,
                    escape(&self.username),
                    escape(&self.password)
                ),
                year: text(stream, "year"),
                rating: text(stream, "rating"),
                description: text(stream, "plot"),
                added: text(stream, "added").parse().unwrap_or(0),
                source_id: 0,
                id,
                name,
            });
        }
        movies.sort_by(|a, b| b.added.cmp(&a.added).then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase())));
        Ok(movies)
    }

    /// The series catalogue, which Xtream gives a category tree of its own.
    pub fn vod_series(&self) -> Result<Vec<XtreamVodSeries>, IptvError> {
        let groups = self.categories("get_series_categories", true)?;
        let streams = self.get_json(&self.api(Some("get_series")))?;
        let Value::Array(streams) = streams else {
            return Err(IptvError::new("The server sent no series catalogue."));
        };

        let mut series = Vec::new();
        for stream in &streams {
            let id = text(stream, "series_id");
            let name = text(stream, "name").trim().to_owned();
            if id.is_empty() || name.is_empty() {
                continue;
            }
            series.push(XtreamVodSeries {
                category: groups.get(&text(stream, "category_id")).cloned().unwrap_or_default(),
                poster_url: text(stream, "cover"),
                year: text(stream, "year"),
                rating: text(stream, "rating"),
                description: text(stream, "plot"),
                added: text(stream, "last_modified").parse().unwrap_or(0),
                source_id: 0,
                id,
                name,
            });
        }
        series.sort_by(|a, b| b.added.cmp(&a.added).then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase())));
        Ok(series)
    }

    /// A series' episodes, season by season, asked for only once that series is opened.
    pub fn vod_episodes(&self, series_id: &str) -> Result<Vec<XtreamVodEpisode>, IptvError> {
        let info = self.get_json(&format!("{}&series_id={}", self.api(Some("get_series_info")), escape(series_id)))?;
        let Some(Value::Object(seasons)) = info.get("episodes") else { return Ok(Vec::new()) };

        let mut episodes = Vec::new();
        for (season_name, season) in seasons {
            let Value::Array(season) = season else { continue };
            let season_from_key = season_name.parse::<i32>().unwrap_or(0);
            for episode in season {
                let id = text(episode, "id");
                if id.is_empty() {
                    continue;
                }
                let extension = container(&text(episode, "container_extension"));
                let declared = text(episode, "season").parse::<i32>().ok().filter(|season| *season > 0);
                let details = episode.get("info");
                let plot = details.map(|details| text(details, "plot")).unwrap_or_default();
                let seconds = details.map_or(0, duration_seconds);

                episodes.push(XtreamVodEpisode {
                    season: declared.unwrap_or(season_from_key),
                    number: text(episode, "episode_num").parse().unwrap_or(0),
                    title: text(episode, "title").trim().to_owned(),
                    stream_url: format!(
                        "{}/series/{}/{}/{id}.{extension}",
                        self.server,
                        escape(&self.username),
                        escape(&self.password)
                    ),
                    description: plot,
                    seconds,
                    id,
                });
            }
        }
        episodes.sort_by(|a, b| a.season.cmp(&b.season).then(a.number.cmp(&b.number)));
        Ok(episodes)
    }

    /// A film's length from the panel's information page; 0 where it says none.
    pub fn vod_movie_duration_seconds(&self, movie_id: &str) -> Result<i32, IptvError> {
        let info = self.get_json(&format!("{}&vod_id={}", self.api(Some("get_vod_info")), escape(movie_id)))?;
        if !info.is_object() {
            return Ok(0);
        }
        Ok(info.get("info").map_or(0, duration_seconds))
    }

    /// A film's address from its id alone: the container is the panel's to say, and mp4 where it does not.
    pub fn vod_movie_stream_url(&self, movie_id: &str) -> Result<String, IptvError> {
        let info = self.get_json(&format!("{}&vod_id={}", self.api(Some("get_vod_info")), escape(movie_id)))?;
        let extension = info.get("movie_data").map(|data| text(data, "container_extension")).unwrap_or_default();
        Ok(format!(
            "{}/movie/{}/{}/{}.{}",
            self.server,
            escape(&self.username),
            escape(&self.password),
            escape(movie_id),
            container(&extension)
        ))
    }

    fn categories(&self, action: &str, trim: bool) -> Result<HashMap<String, String>, IptvError> {
        let mut groups = HashMap::new();
        if let Value::Array(categories) = self.get_json(&self.api(Some(action)))? {
            for category in &categories {
                let name = text(category, "category_name");
                groups.insert(text(category, "category_id"), if trim { name.trim().to_owned() } else { name });
            }
        }
        Ok(groups)
    }

    fn api(&self, action: Option<&str>) -> String {
        let mut url = format!(
            "{}/player_api.php?username={}&password={}",
            self.server,
            escape(&self.username),
            escape(&self.password)
        );
        if let Some(action) = action {
            url.push_str("&action=");
            url.push_str(action);
        }
        url
    }

    fn get_json(&self, url: &str) -> Result<Value, IptvError> {
        let response = match self.http.get(url).call() {
            Ok(response) => response,
            Err(ureq::Error::Status(401 | 403, _)) => {
                return Err(IptvError::new("The user name or password was not accepted."))
            }
            Err(ureq::Error::Status(code, _)) => {
                return Err(IptvError::with_detail("The server refused the request", format!("HTTP {code}")))
            }
            Err(ureq::Error::Transport(transport)) => return Err(transport_error(transport)),
        };
        let mut body = Vec::new();
        response.into_reader().read_to_end(&mut body).map_err(io_error)?;
        parse_json(&body)
    }
}

fn parse_json(body: &[u8]) -> Result<Value, IptvError> {
    // A UTF-8 byte order mark is allowed before the document.
    let body = body.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(body);
    serde_json::from_slice(body)
        .map_err(|e| IptvError::new("The server did not answer as an Xtream Codes server.").caused_by(e))
}

/// The server as it is given: with or without the scheme, and often copied out of a player with the API
/// page still on the end.
pub fn normalise_server(server: &str) -> String {
    let mut text = server.trim().to_owned();
    if !text.contains("://") {
        text = format!("http://{text}");
    }
    let Ok(uri) = url::Url::parse(&text) else { return text.trim_end_matches('/').to_owned() };

    let mut path = uri.path().to_owned();
    for page in ["/player_api.php", "/get.php", "/xmltv.php", "/panel_api.php"] {
        if path.len() >= page.len() && path[path.len() - page.len()..].eq_ignore_ascii_case(page) {
            path.truncate(path.len() - page.len());
        }
    }

    let mut authority = format!("{}://", uri.scheme());
    if !uri.username().is_empty() || uri.password().is_some() {
        authority.push_str(uri.username());
        if let Some(password) = uri.password() {
            authority.push(':');
            authority.push_str(password);
        }
        authority.push('@');
    }
    authority.push_str(uri.host_str().unwrap_or(""));
    if let Some(port) = uri.port() {
        authority.push_str(&format!(":{port}"));
    }
    format!("{authority}{path}").trim_end_matches('/').to_owned()
}

/// How many days of this channel the panel keeps. Older panels answer tv_archive with 1 and say nothing
/// of the length; a week is what those nearly always keep.
fn archived(stream: &Value) -> i32 {
    if !matches!(text(stream, "tv_archive").as_str(), "1" | "true") {
        return 0;
    }
    text(stream, "tv_archive_duration").parse::<i32>().ok().filter(|days| *days > 0).unwrap_or(7)
}

/// A container extension the panel gave, or mp4 where it gave none that is usable.
fn container(extension: &str) -> String {
    let extension = extension.trim().trim_start_matches('.');
    if extension.is_empty() || extension.len() > 10 || !extension.chars().all(|c| c.is_ascii_alphanumeric()) {
        "mp4".into()
    } else {
        extension.into()
    }
}

/// duration_secs, or else the hh:mm:ss duration; 0 when neither says.
fn duration_seconds(details: &Value) -> i32 {
    if let Some(seconds) = text(details, "duration_secs").parse::<i32>().ok().filter(|s| *s > 0) {
        return seconds;
    }
    parse_time_span(&text(details, "duration")).filter(|s| *s > 0.0).map_or(0, |s| s as i32)
}

/// Seconds in a .NET time span text: "d", "hh:mm", "hh:mm:ss[.fff]", "d.hh:mm:ss" or "d:hh:mm:ss".
fn parse_time_span(text: &str) -> Option<f64> {
    let text = text.trim();
    let (negative, text) = match text.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, text),
    };
    let number = |part: &str| -> Option<i64> {
        (!part.is_empty() && part.bytes().all(|b| b.is_ascii_digit())).then(|| part.parse().ok()).flatten()
    };
    let parts: Vec<&str> = text.split(':').collect();
    let (days, hours, minutes, seconds) = match parts.as_slice() {
        [days] => (number(days)?, 0, 0, "0"),
        [first, minutes] | [first, minutes, ..] if parts.len() <= 3 => {
            let (days, hours) = match first.split_once('.') {
                Some((days, hours)) => (number(days)?, number(hours)?),
                None => (0, number(first)?),
            };
            (days, hours, number(minutes)?, parts.get(2).copied().unwrap_or("0"))
        }
        [days, hours, minutes, seconds] => (number(days)?, number(hours)?, number(minutes)?, *seconds),
        _ => return None,
    };
    let (whole, fraction) = seconds.split_once('.').unwrap_or((seconds, ""));
    let whole = number(whole)?;
    if hours > 23 || minutes > 59 || whole > 59 || !fraction.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let fraction = if fraction.is_empty() { 0.0 } else { format!("0.{fraction}").parse::<f64>().ok()? };
    let total = (days * 86_400 + hours * 3_600 + minutes * 60 + whole) as f64 + fraction;
    Some(if negative { -total } else { total })
}

/// A field as text whatever type the panel sent it as: numbers as written, true and false as 1 and 0.
fn text(item: &Value, name: &str) -> String {
    match item.get(name) {
        Some(Value::String(text)) => text.clone(),
        Some(Value::Number(number)) => number.to_string(),
        Some(Value::Bool(true)) => "1".into(),
        Some(Value::Bool(false)) => "0".into(),
        _ => String::new(),
    }
}

/// An array element as .NET's JsonElement.ToString gives it: a string's value, else its JSON.
fn element_text(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        Value::Null => String::new(),
        other => other.to_string(),
    }
}

fn escape(text: &str) -> String {
    escape_data_string(text)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn servers() {
        assert_eq!(normalise_server("example.com:8080/player_api.php"), "http://example.com:8080");
        assert_eq!(normalise_server(" https://Example.com/panel/get.php "), "https://example.com/panel");
        assert_eq!(normalise_server("http://example.com/"), "http://example.com");
        let client = XtreamClient::new(ureq::agent(), "example.com", "u s", "p&");
        assert_eq!(client.guide_url(), "http://example.com/xmltv.php?username=u%20s&password=p%26");
        assert_eq!(
            client.api(Some("get_series")),
            "http://example.com/player_api.php?username=u%20s&password=p%26&action=get_series"
        );
    }

    #[test]
    fn loose_types() {
        let item = json!({"a": "x", "b": 12, "c": true, "d": false, "e": null, "f": [1]});
        let read: Vec<String> = ["a", "b", "c", "d", "e", "f", "g"].iter().map(|n| text(&item, n)).collect();
        assert_eq!(read, vec!["x", "12", "1", "0", "", "", ""]);
        assert_eq!(archived(&json!({"tv_archive": 1, "tv_archive_duration": "3"})), 3);
        assert_eq!(archived(&json!({"tv_archive": true})), 7);
        assert_eq!(archived(&json!({"tv_archive": "0", "tv_archive_duration": 3})), 0);
        assert_eq!(container(".MKV"), "MKV");
        assert_eq!(container("m p4"), "mp4");
        assert_eq!(element_text(&json!(["ts", 1])[1]), "1");
    }

    #[test]
    fn durations() {
        assert_eq!(duration_seconds(&json!({"duration_secs": 5400})), 5400);
        assert_eq!(duration_seconds(&json!({"duration_secs": "0", "duration": "01:30:05"})), 5405);
        assert_eq!(duration_seconds(&json!({"duration": "1.02:00:00"})), 93_600);
        assert_eq!(duration_seconds(&json!({"duration": "90 min"})), 0);
        assert_eq!(parse_time_span("2"), Some(172_800.0));
        assert_eq!(parse_time_span("10:70"), None);
    }

    #[test]
    fn json_errors() {
        assert_eq!(parse_json(b"<html>").unwrap_err().message, "The server did not answer as an Xtream Codes server.");
        assert_eq!(parse_json(b"\xEF\xBB\xBF[]").unwrap(), json!([]));
    }
}
