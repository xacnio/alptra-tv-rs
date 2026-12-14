//! Reads channels pasted into the add channels box, one per line: a stream address, Kick or Twitch channel,
//! YouTube playlist or creator live page, with an optional name before or after it.

use super::m3u::file_name_without_extension;
use super::refresher::unescape_data_string;
use super::youtube;
use super::{channel_names, kick, twitch};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ManualChannelKind {
    Stream,
    Kick,
    Twitch,
    Youtube,
    YoutubeLive,
}

/// One line of the add channels box. `address` is stored: the stream address, kick://name, twitch://name,
/// youtube://playlist/ID or youtube://channel/@name. `handle` is the name, playlist id or creator; `name` may be empty.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ManualChannelLine {
    pub line: i32,
    pub text: String,
    pub kind: ManualChannelKind,
    pub address: String,
    pub handle: String,
    pub name: String,
}

/// The lines that name a channel, and the numbers of those that could not be read. Empty lines and
/// comments are neither.
pub fn parse(text: &str) -> (Vec<ManualChannelLine>, Vec<i32>) {
    let mut channels = Vec::new();
    let mut unread = Vec::new();
    let text = text.replace("\r\n", "\n").replace('\r', "\n");
    for (at, line) in text.split('\n').enumerate() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let number = at as i32 + 1;
        match parse_line(number, line) {
            Some(channel) => channels.push(channel),
            None => unread.push(number),
        }
    }
    (channels, unread)
}

pub fn parse_line(number: i32, line: &str) -> Option<ManualChannelLine> {
    let line = line.trim();
    let words: Vec<&str> = line.split(char::is_whitespace).filter(|word| !word.is_empty()).collect();
    let first = *words.first()?;

    if let Some(found) = address(first) {
        return Some(ManualChannelLine {
            line: number,
            text: line.to_owned(),
            name: clean_name(&line[first.len()..]),
            ..found
        });
    }

    let last = *words.last()?;
    if words.len() > 1 {
        if let Some(found) = address(last) {
            let at = line.rfind(last).unwrap_or(0);
            return Some(ManualChannelLine {
                line: number,
                text: line.to_owned(),
                name: clean_name(&line[..at]),
                ..found
            });
        }
    }
    None
}

const GENERIC_PARTS: [&str; 18] = [
    "index",
    "playlist",
    "master",
    "main",
    "live",
    "stream",
    "streams",
    "chunklist",
    "manifest",
    "hls",
    "dash",
    "mono",
    "tracks-v1a1",
    "video",
    "tv",
    "channel",
    "play",
    "output",
];

/// A name for a stream the line gave none for: the last meaningful part of its path ("trt1" from
/// .../trt1/index.m3u8), else its host.
pub fn name_from_address(address: &str) -> String {
    let Ok(uri) = url::Url::parse(address) else { return address.to_owned() };

    for part in uri.path().split('/').filter(|part| !part.is_empty()).rev() {
        let unescaped = unescape_data_string(part);
        let word = file_name_without_extension(&unescaped).trim();
        if word.chars().count() > 1
            && !word.chars().all(channel_names::is_digit)
            && !GENERIC_PARTS.iter().any(|generic| generic.eq_ignore_ascii_case(word))
        {
            return word.to_owned();
        }
    }

    let host = uri.host_str().unwrap_or("");
    let host = match host.get(..4) {
        Some(head) if head.eq_ignore_ascii_case("www.") => &host[4..],
        _ => host,
    };
    if host.is_empty() {
        address.to_owned()
    } else {
        host.to_owned()
    }
}

fn address(word: &str) -> Option<ManualChannelLine> {
    let mut word = word.trim().trim_end_matches([',', ';']).to_owned();

    // The addresses this application stores, and channel pages written without their scheme.
    if let Some(slug) = kick::try_stream_slug(&word) {
        return Some(platform(ManualChannelKind::Kick, slug));
    }
    if let Some(login) = twitch::try_stream_login(&word) {
        return Some(platform(ManualChannelKind::Twitch, login));
    }
    if let Some(playlist) = youtube::stream_playlist(&word) {
        return Some(platform(ManualChannelKind::Youtube, playlist));
    }
    if let Some(channel) = youtube::live_channel(&word) {
        return Some(platform(ManualChannelKind::YoutubeLive, channel));
    }
    if let Some(playlist) = youtube::playlist_id_from_input(&word) {
        return Some(platform(ManualChannelKind::Youtube, playlist));
    }
    if let Some(channel) = youtube::live_channel_from_input(&word) {
        return Some(platform(ManualChannelKind::YoutubeLive, channel));
    }
    let bare_page = ["kick.com/", "www.kick.com/", "twitch.tv/", "www.twitch.tv/", "m.twitch.tv/"]
        .iter()
        .any(|page| word.get(..page.len()).is_some_and(|head| head.eq_ignore_ascii_case(page)));
    if !word.contains("://") && bare_page {
        word = format!("https://{word}");
    }

    // "://" keeps a name such as "Haber:TV" from reading as an address of its own.
    if !word.contains("://") {
        return None;
    }
    let uri = url::Url::parse(&word).ok().filter(|uri| uri.scheme() != "file")?;

    if matches!(uri.scheme(), "http" | "https") {
        let host = uri.host_str().unwrap_or("").to_lowercase();
        if host == "kick.com" || host == "www.kick.com" {
            return kick::slug_from_input(&word).map(|slug| platform(ManualChannelKind::Kick, slug));
        }
        if host == "twitch.tv" || host == "www.twitch.tv" || host == "m.twitch.tv" {
            return twitch::login_from_input(&word).map(|login| platform(ManualChannelKind::Twitch, login));
        }
        // Other YouTube pages are not streams either; creator pages above become a live-only channel.
        if matches!(
            host.as_str(),
            "youtube.com" | "www.youtube.com" | "m.youtube.com" | "music.youtube.com" | "youtu.be"
        ) {
            return None;
        }
        if host.is_empty() {
            return None;
        }
    }

    Some(ManualChannelLine {
        line: 0,
        text: String::new(),
        kind: ManualChannelKind::Stream,
        address: word,
        handle: String::new(),
        name: String::new(),
    })
}

fn platform(kind: ManualChannelKind, handle: String) -> ManualChannelLine {
    let address = match kind {
        ManualChannelKind::Kick => kick::stream_address(&handle),
        ManualChannelKind::Twitch => twitch::stream_address(&handle),
        ManualChannelKind::Youtube => youtube::stream_address(&handle),
        _ => youtube::live_stream_address(&handle),
    };
    ManualChannelLine { line: 0, text: String::new(), kind, address, handle, name: String::new() }
}

fn clean_name(text: &str) -> String {
    text.trim().trim_matches([',', ';', '-', '|', '·']).trim().to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pasted_lines() {
        let (pasted, unread) = parse(
            "https://kick.com/Apheliuss\r\n\
             https://www.twitch.tv/asiv0y  Asivoy TV\n\
             \n\
             # a comment\n\
             kick.com/chips/videos\n\
             TRT 1 https://tv-trt1.medya.trt.com.tr/master.m3u8\n\
             udp://@239.0.0.1:1234 Multicast\n\
             Haber:TV\n\
             https://example.com/live/trt1/index.m3u8\n\
             twitch://xqc",
        );
        assert_eq!(pasted.len(), 7);
        let p = &pasted[0];
        assert_eq!(
            (p.line, p.kind, p.address.as_str(), p.handle.as_str(), p.name.as_str()),
            (1, ManualChannelKind::Kick, "kick://apheliuss", "apheliuss", "")
        );
        let p = &pasted[1];
        assert_eq!(
            (p.kind, p.address.as_str(), p.name.as_str()),
            (ManualChannelKind::Twitch, "twitch://asiv0y", "Asivoy TV")
        );
        let p = &pasted[2];
        assert_eq!((p.line, p.kind, p.handle.as_str()), (5, ManualChannelKind::Kick, "chips"));
        let p = &pasted[3];
        assert_eq!(
            (p.kind, p.address.as_str(), p.name.as_str()),
            (ManualChannelKind::Stream, "https://tv-trt1.medya.trt.com.tr/master.m3u8", "TRT 1")
        );
        let p = &pasted[4];
        assert_eq!(
            (p.kind, p.address.as_str(), p.name.as_str()),
            (ManualChannelKind::Stream, "udp://@239.0.0.1:1234", "Multicast")
        );
        let p = &pasted[6];
        assert_eq!((p.kind, p.handle.as_str()), (ManualChannelKind::Twitch, "xqc"));
        assert_eq!(unread, vec![8]);

        assert_eq!(name_from_address(&pasted[5].address), "trt1");
        assert_eq!(name_from_address("https://www.example.com/live/index.m3u8"), "example.com");
        assert_eq!(name_from_address("not an address"), "not an address");
    }

    #[test]
    fn names_around_addresses() {
        let line = parse_line(3, "http://x/a.ts, Spor - ").unwrap();
        assert_eq!((line.line, line.name.as_str(), line.address.as_str()), (3, "Spor", "http://x/a.ts"));
        assert!(parse_line(1, "file:///C:/a.ts").is_none());
        assert!(parse_line(1, "https://kick.com/categories").is_none());
    }
}
