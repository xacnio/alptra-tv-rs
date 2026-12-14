//! Reads an extended M3U playlist, the kind IPTV providers hand out:
//!
//! ```text
//! #EXTM3U url-tvg="http://.../guide.xml.gz"
//! #EXTINF:-1 tvg-id="trt1.tr" tvg-logo="http://.../trt1.png" group-title="Ulusal",TRT 1 HD
//! #EXTVLCOPT:http-user-agent=Player
//! http://.../live/user/pass/1001.ts
//! ```
//!
//! Only live channels are kept: films and series share the format in an Xtream "m3u_plus" list and
//! would bury the channels under thousands of rows.

use std::collections::HashMap;
use std::sync::LazyLock;

use regex::Regex;

use super::catchup;
use super::models::{IptvError, PlaylistEntry};
use super::refresher::unescape_data_string;

/// A playlist as read: its live entries and the guide its header names, if any.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Playlist {
    pub entries: Vec<PlaylistEntry>,
    pub epg_url: String,
    pub skipped_on_demand: i32,
}

static ATTRIBUTE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"([A-Za-z0-9_-]+)\s*=\s*(?:"([^"]*)"|([^\s",]+))"#).unwrap());

const ON_DEMAND_EXTENSIONS: [&str; 8] = [".mp4", ".mkv", ".avi", ".mov", ".wmv", ".flv", ".m4v", ".webm"];

/// Playlist bytes as text: UTF-8 unless a byte order mark says UTF-16, with bad bytes replaced.
pub fn decode(bytes: &[u8]) -> String {
    match encoding_rs::Encoding::for_bom(bytes) {
        Some((encoding, bom)) => encoding.decode_without_bom_handling(&bytes[bom..]).0.into_owned(),
        None => String::from_utf8_lossy(bytes).into_owned(),
    }
}

/// Attributes by lower-case name; the first of a name wins.
type Attributes = HashMap<String, String>;

pub fn parse(text: &str) -> Result<Playlist, IptvError> {
    let mut entries = Vec::new();
    let mut epg_url = String::new();
    let mut saw_header = false;
    let mut skipped = 0;

    let mut attributes: Option<Attributes> = None;
    let mut title = String::new();
    // #EXTGRP opens a group that lasts until the next one.
    let mut open_group = String::new();
    let mut user_agent = String::new();
    let mut referrer = String::new();

    for line in lines(text) {
        let line = line.trim().trim_start_matches('\u{feff}');
        if line.is_empty() {
            continue;
        }

        if starts_with_ignore_case(line, "#EXTM3U") {
            saw_header = true;
            let header = attributes_of(line);
            if let Some(url) = header.get("url-tvg").or(header.get("x-tvg-url")).or(header.get("tvg-url")) {
                epg_url = url.clone();
            }
            continue;
        }

        if starts_with_ignore_case(line, "#EXTINF") {
            let (found, name) = info(line);
            attributes = Some(found);
            title = name;
            user_agent.clear();
            referrer.clear();
            continue;
        }

        if starts_with_ignore_case(line, "#EXTGRP:") {
            open_group = line[8..].trim().to_owned();
            continue;
        }

        if starts_with_ignore_case(line, "#EXTVLCOPT:") {
            let option = line[11..].trim();
            if let Some(agent) = option_value(option, "http-user-agent") {
                user_agent = agent;
            } else if let Some(from) = option_value(option, "http-referrer").or(option_value(option, "http-referer")) {
                referrer = from;
            }
            continue;
        }

        if line.starts_with('#') {
            continue;
        }

        // The stream itself. Kodi's form carries request headers after a pipe.
        let mut url = line;
        if let Some(pipe) = url.find('|').filter(|pipe| *pipe > 0) {
            for pair in url[pipe + 1..].split('&').filter(|pair| !pair.is_empty()) {
                let Some(equals) = pair.find('=').filter(|equals| *equals > 0) else { continue };
                let name = pair[..equals].trim();
                let value = unescape_data_string(pair[equals + 1..].trim());
                if name.eq_ignore_ascii_case("User-Agent") {
                    user_agent = value;
                } else if name.eq_ignore_ascii_case("Referer") || name.eq_ignore_ascii_case("Referrer") {
                    referrer = value;
                }
            }
            url = &url[..pipe];
        }

        let a = attributes.take().unwrap_or_default();
        let get = |name: &str| a.get(name).map(String::as_str);
        if is_on_demand(url) {
            skipped += 1;
        } else {
            let tvg_name = get("tvg-name").unwrap_or("").to_owned();
            let name = if !title.is_empty() {
                title.clone()
            } else if !tvg_name.is_empty() {
                tvg_name.clone()
            } else {
                name_from_url(url)
            };
            let group_title = get("group-title").filter(|group| !group.is_empty()).unwrap_or(&open_group);
            let languages = language_values(get("tvg-language").or(get("language")).unwrap_or("")).join(";");
            for membership in groups(group_title) {
                let mut catchup_mode = catchup::mode(get("catchup").or(get("catchup-type")).or(get("tvg-rec-type")));
                let catchup_source = get("catchup-source").or(get("catchup-template")).unwrap_or("").to_owned();
                let catchup_days = days(get("catchup-days").or(get("timeshift")).or(get("tvg-rec")));
                let catchup_seconds = seconds(get("catchup-time"));
                let catchup_start_unix = unix_time(get("catchup-start"));

                // A channel that names no way but says how long it keeps has the plainest of them:
                // the live address with the moment on its query.
                if catchup_mode.is_empty() && (catchup_days > 0 || catchup_seconds > 0) {
                    catchup_mode = if catchup_source.is_empty() { catchup::SHIFT } else { catchup::TEMPLATE };
                }

                entries.push(PlaylistEntry {
                    name: name.clone(),
                    group: membership,
                    logo_url: get("tvg-logo").unwrap_or("").to_owned(),
                    stream_url: url.to_owned(),
                    tvg_id: get("tvg-id").unwrap_or("").to_owned(),
                    tvg_name: tvg_name.clone(),
                    is_radio: get("radio").is_some_and(|radio| radio.eq_ignore_ascii_case("true")),
                    user_agent: user_agent.clone(),
                    referrer: referrer.clone(),
                    language_codes: languages.clone(),
                    catchup_mode: catchup_mode.to_owned(),
                    catchup_source,
                    catchup_days,
                    catchup_seconds,
                    catchup_start_unix,
                });
            }
        }

        title.clear();
        user_agent.clear();
        referrer.clear();
    }

    if !saw_header && entries.is_empty() {
        return Err(IptvError::new("This is not an M3U playlist."));
    }
    Ok(Playlist { entries, epg_url, skipped_on_demand: skipped })
}

/// Lines as a text reader gives them: ended by "\n", "\r\n" or a lone "\r".
fn lines(text: &str) -> impl Iterator<Item = &str> {
    let mut rest = text;
    std::iter::from_fn(move || {
        if rest.is_empty() {
            return None;
        }
        match rest.find(['\r', '\n']) {
            Some(end) => {
                let line = &rest[..end];
                let skip = if rest[end..].starts_with("\r\n") { 2 } else { 1 };
                rest = &rest[end + skip..];
                Some(line)
            }
            None => {
                let line = rest;
                rest = "";
                Some(line)
            }
        }
    })
}

/// How many days of the archive a playlist says are kept. Some write seconds: anything over a year is.
fn days(value: Option<&str>) -> i32 {
    match value.unwrap_or("").trim().parse::<i32>() {
        Ok(number) if number > 0 => {
            if number > 366 {
                (number / (24 * 60 * 60)).max(1)
            } else {
                number
            }
        }
        _ => 0,
    }
}

/// catchup-time is the archive window in seconds.
fn seconds(value: Option<&str>) -> i32 {
    value.unwrap_or("").trim().parse::<i32>().ok().filter(|seconds| *seconds > 0).unwrap_or(0)
}

fn unix_time(value: Option<&str>) -> i64 {
    value.unwrap_or("").trim().parse::<i64>().ok().filter(|seconds| *seconds > 0).unwrap_or(0)
}

/// The attributes of an #EXTINF line and the name after them. The name starts after the first comma
/// outside quotes: a group title may carry commas of its own.
fn info(line: &str) -> (Attributes, String) {
    let body = line.find(':').map_or("", |colon| &line[colon + 1..]);
    let mut quoted = false;
    let mut comma = None;
    for (i, c) in body.char_indices() {
        if c == '"' {
            quoted = !quoted;
        } else if c == ',' && !quoted {
            comma = Some(i);
            break;
        }
    }
    match comma {
        None => (attributes_of(body), String::new()),
        Some(comma) => (attributes_of(&body[..comma]), body[comma + 1..].trim().to_owned()),
    }
}

fn attributes_of(text: &str) -> Attributes {
    let mut found = Attributes::new();
    for capture in ATTRIBUTE.captures_iter(text) {
        let value = capture.get(2).or(capture.get(3)).map_or("", |m| m.as_str());
        found.entry(capture[1].to_ascii_lowercase()).or_insert_with(|| value.trim().to_owned());
    }
    found
}

fn option_value(option: &str, name: &str) -> Option<String> {
    let head = option.get(..name.len() + 1)?;
    (head[..name.len()].eq_ignore_ascii_case(name) && head.ends_with('='))
        .then(|| option[name.len() + 1..].trim().to_owned())
}

/// Some generators put every group membership in one attribute, separated by semicolons. One stored
/// row per membership, as iptv-org's grouped playlists repeat an EXTINF row for every category.
fn groups(text: &str) -> Vec<String> {
    let groups = distinct_ignore_case(text.split(';'));
    if groups.is_empty() {
        vec![String::new()]
    } else {
        groups
    }
}

fn language_values(text: &str) -> Vec<String> {
    distinct_ignore_case(text.split([';', ',']))
}

fn distinct_ignore_case<'a>(parts: impl Iterator<Item = &'a str>) -> Vec<String> {
    let mut seen: Vec<String> = Vec::new();
    let mut kept = Vec::new();
    for part in parts.map(str::trim).filter(|part| !part.is_empty()) {
        let folded = part.to_uppercase();
        if !seen.contains(&folded) {
            seen.push(folded);
            kept.push(part.to_owned());
        }
    }
    kept
}

fn is_on_demand(url: &str) -> bool {
    let parsed = url::Url::parse(url).ok();
    let path = parsed.as_ref().map_or(url, |uri| uri.path()).to_ascii_lowercase();
    path.contains("/movie/")
        || path.contains("/series/")
        || ON_DEMAND_EXTENSIONS.iter().any(|extension| path.ends_with(extension))
}

fn name_from_url(url: &str) -> String {
    let file = url::Url::parse(url).ok().map(|uri| file_name_without_extension(uri.path()).to_owned());
    file.filter(|file| !file.is_empty()).unwrap_or_else(|| url.to_owned())
}

/// The last part of a path without its extension, as .NET's Path.GetFileNameWithoutExtension.
pub(crate) fn file_name_without_extension(path: &str) -> &str {
    let name = path.rsplit(['/', '\\']).next().unwrap_or(path);
    name.rfind('.').map_or(name, |dot| &name[..dot])
}

fn starts_with_ignore_case(text: &str, prefix: &str) -> bool {
    text.get(..prefix.len()).is_some_and(|head| head.eq_ignore_ascii_case(prefix))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_channels() {
        let playlist = parse(
            "\u{feff}#EXTM3U url-tvg=\"http://g/guide.xml.gz\"\r\n\
             #EXTINF:-1 tvg-id=\"trt1.tr\" tvg-logo=\"http://l/trt1.png\" group-title=\"Ulusal, Haber\",TRT 1 HD\r\n\
             #EXTVLCOPT:http-user-agent=Player\r\n\
             #EXTVLCOPT:http-referrer=http://ref/\r\n\
             http://s/live/u/p/1001.ts\r\n\
             #EXTGRP:Radio\r\
             #EXTINF:-1 radio=\"TRUE\" TVG-NAME=Kral,\r\
             http://s/kral.aac|User-Agent=My%20Agent&Referer=http://r/\r\
             #EXTINF:-1,Film\n\
             http://s/movie/u/p/1.mkv\n\
             http://s/plain/stream.m3u8\n",
        )
        .unwrap();
        assert_eq!(playlist.epg_url, "http://g/guide.xml.gz");
        assert_eq!(playlist.skipped_on_demand, 1);
        assert_eq!(playlist.entries.len(), 3);

        let trt = &playlist.entries[0];
        assert_eq!(
            (trt.name.as_str(), trt.group.as_str(), trt.tvg_id.as_str()),
            ("TRT 1 HD", "Ulusal, Haber", "trt1.tr")
        );
        assert_eq!((trt.user_agent.as_str(), trt.referrer.as_str()), ("Player", "http://ref/"));

        let kral = &playlist.entries[1];
        assert_eq!((kral.name.as_str(), kral.group.as_str(), kral.is_radio), ("Kral", "Radio", true));
        assert_eq!((kral.stream_url.as_str(), kral.user_agent.as_str()), ("http://s/kral.aac", "My Agent"));
        assert_eq!(kral.referrer, "http://r/");

        let plain = &playlist.entries[2];
        assert_eq!((plain.name.as_str(), plain.group.as_str(), plain.user_agent.as_str()), ("stream", "Radio", ""));
    }

    #[test]
    fn semicolon_groups_and_languages() {
        let playlist = parse(
            "#EXTM3U\n#EXTINF:-1 tvg-id=\"100NEWS.ua@SD\" tvg-language=\"rus;ukr;rus\" \
             group-title=\"Entertainment; Family;General;Family\",100% News\nhttps://example.com/100news.m3u8\n",
        )
        .unwrap();
        let groups: Vec<&str> = playlist.entries.iter().map(|e| e.group.as_str()).collect();
        assert_eq!(groups, vec!["Entertainment", "Family", "General"]);
        assert!(playlist.entries.iter().all(|entry| entry.language_codes == "rus;ukr"));
    }

    #[test]
    fn catchup_attributes() {
        let playlist = parse(
            "#EXTM3U\n#EXTINF:-1 catchup=\"default\" catchup-time=\"300\" catchup-start=\"1700000000\" \
             catchup-source=\"https://example.com/archive?start={utc}\",Timeshift test\nhttps://example.com/live.ts\n\
             #EXTINF:-1 catchup-days=\"604800\",Week\nhttp://x/a.ts\n\
             #EXTINF:-1 timeshift=\"3\" catchup-source=\"http://x/{utc}\",Three\nhttp://x/b.ts\n",
        )
        .unwrap();
        let first = &playlist.entries[0];
        assert_eq!((first.catchup_seconds, first.catchup_days, first.catchup_start_unix), (300, 0, 1_700_000_000));
        assert_eq!(first.catchup_mode, catchup::TEMPLATE);
        assert_eq!((playlist.entries[1].catchup_days, playlist.entries[1].catchup_mode.as_str()), (7, catchup::SHIFT));
        assert_eq!(
            (playlist.entries[2].catchup_days, playlist.entries[2].catchup_mode.as_str()),
            (3, catchup::TEMPLATE)
        );
    }

    #[test]
    fn not_a_playlist() {
        assert_eq!(parse("hello\n#comment").map(|p| p.entries.len()).ok(), Some(1));
        assert_eq!(parse("#comment only").unwrap_err().message, "This is not an M3U playlist.");
        assert!(parse("#EXTM3U\n").unwrap().entries.is_empty());
    }

    #[test]
    fn decodes_bytes() {
        assert_eq!(decode(b"\xEF\xBB\xBF#EXTM3U"), "#EXTM3U");
        assert_eq!(decode(&[0xFF, 0xFE, b'#', 0, b'E', 0]), "#E");
        assert_eq!(decode(b"a\xFFb"), "a\u{FFFD}b");
    }
}
