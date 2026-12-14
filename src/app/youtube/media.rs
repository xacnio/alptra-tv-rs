//! Video stream URLs as the window uses them: stream and audio selection, player options and failure handling.

use std::time::Duration;

use alptra_engine::catalog::languages;
use alptra_engine::iptv::youtube::{self, YoutubeAudioTrack, YoutubeMedia, YoutubeStartPicture, YoutubeSubtitleTrack};
use alptra_engine::iptv::IptvError;
use alptra_player::Options;

/// Player buffer for YouTube videos: VOD streams are stable, and a live-sized buffer delayed every change.
pub const BUFFER: Duration = Duration::from_millis(500);

/// Failure message when the stream opened but could not seek to the scheduled position.
pub const SEEK_FAILED: &str = "seek failed";

/// Why a video's stream URLs could not be resolved.
#[derive(Clone, Debug)]
pub struct MediaError {
    pub spelled: String,
    /// YouTube asked this connection to prove it is not a robot.
    pub limiting: bool,
}

impl MediaError {
    pub fn from_error(error: &anyhow::Error) -> Self {
        match error.downcast_ref::<IptvError>() {
            Some(known) => {
                Self { spelled: known.spelled(), limiting: known.message.starts_with("YouTube is limiting") }
            }
            None => Self { spelled: format!("{error:#}"), limiting: false },
        }
    }
}

/// YouTube HLS: segmented, seeks on its own.
pub fn is_hls(url: &str) -> bool {
    url.get(..8).is_some_and(|s| s.eq_ignore_ascii_case("https://"))
        && (url.contains("/hls_playlist/") || url.to_ascii_lowercase().contains(".m3u8"))
}

pub fn forbidden(error: &str) -> bool {
    error.contains("403") || error.to_ascii_lowercase().contains("forbidden")
}

/// Next lower height; zero below the lowest.
pub fn lower_height(height: i32) -> i32 {
    match height {
        h if h > 2160 => 2160,
        h if h > 1440 => 1440,
        h if h > 1080 => 1080,
        h if h > 720 => 720,
        h if h > 480 => 480,
        h if h > 360 => 360,
        _ => 0,
    }
}

/// Stream to play: the bar's chosen height or the nearest below, in the chosen codec if any;
/// yt-dlp's default when nothing is chosen.
pub fn picture_for(media: &YoutubeMedia, height_choice: i32, codec_choice: Option<&str>) -> YoutubeMedia {
    if height_choice <= 0 || media.pictures.is_empty() && media.choices.is_empty() {
        return media.clone();
    }
    let tallest_below = |list: &[YoutubeStartPicture], codec: Option<&str>| {
        list.iter()
            .filter(|p| p.height <= height_choice && codec.is_none_or(|c| youtube::codec_family(&p.codec) == c))
            .max_by_key(|p| p.height)
            .cloned()
    };
    let lowest = |list: &[YoutubeStartPicture]| list.iter().min_by_key(|p| p.height).cloned();
    let picture = codec_choice.and_then(|family| tallest_below(&media.choices, Some(family))).or_else(|| {
        if media.pictures.is_empty() {
            tallest_below(&media.choices, None).or_else(|| lowest(&media.choices))
        } else {
            tallest_below(&media.pictures, None).or_else(|| lowest(&media.pictures))
        }
    });
    match picture {
        Some(picture) if picture.video_url != media.video_url => media.with_picture(&picture),
        _ => media.clone(),
    }
}

/// YouTube tags languages with a region (en-US, zh-Hans); the settings store the bare language.
pub fn same_language(youtube: &str, wanted: &str) -> bool {
    youtube.eq_ignore_ascii_case(wanted)
        || languages::same(youtube.split('-').next(), wanted.split('-').next().unwrap_or(wanted))
}

/// Track for a language: exact match first, then the same base language.
pub fn match_language<'a, T>(tracks: &'a [T], language: impl Fn(&T) -> &str, wanted: &str) -> Option<&'a T> {
    tracks
        .iter()
        .find(|t| language(t).eq_ignore_ascii_case(wanted))
        .or_else(|| tracks.iter().find(|t| same_language(language(t), wanted)))
}

/// Initial audio track: the chosen language, else the first preferred one available (none if the original
/// audio already is one), else YouTube's default.
pub fn audio_track_for<'a>(
    media: &'a YoutubeMedia,
    chosen: Option<&str>,
    preferred: &[String],
) -> Option<&'a YoutubeAudioTrack> {
    if media.audio_tracks.is_empty() {
        return None;
    }
    if let Some(chosen) = chosen {
        return match_language(&media.audio_tracks, |t| &t.language, chosen);
    }
    for wanted in preferred.iter().filter(|w| !w.is_empty()) {
        if media.audio_language.as_deref().is_some_and(|playing| same_language(playing, wanted)) {
            return None;
        }
        if let Some(track) = match_language(&media.audio_tracks, |t| &t.language, wanted) {
            return Some(track);
        }
    }
    None
}

/// "1080p · AV1 · ~4.2 Mb/s · Premium", as the quality menu names a picture.
pub fn picture_description(picture: &YoutubeStartPicture) -> String {
    let lower = picture.codec.to_ascii_lowercase();
    let codec = if lower.starts_with("av01") {
        "AV1".to_owned()
    } else if lower.starts_with("vp9") || lower.starts_with("vp09") {
        "VP9".to_owned()
    } else if lower.starts_with("avc") {
        "H.264".to_owned()
    } else {
        picture.codec.clone()
    };
    let mut text = format!("{}p", picture.height);
    if !codec.is_empty() {
        text.push_str(&format!(" · {codec}"));
    }
    if picture.bitrate_kbps > 0.0 {
        let mbps = format!("{:.2}", picture.bitrate_kbps / 1000.0);
        let mbps = mbps.trim_end_matches('0').trim_end_matches('.');
        text.push_str(&format!(" · ~{mbps} Mb/s"));
    }
    if picture.premium {
        text.push_str(" · Premium");
    }
    text
}

fn set_option(options: &mut Vec<(String, String)>, key: &str, value: &str) {
    options.retain(|(k, _)| k != key);
    options.push((key.into(), value.into()));
}

/// Player options: a small probe (HLS headers say enough), audio as a second input, and bounded range reads.
/// FFmpeg's open-ended request is throttled to near playback speed and seeks by reading; `request_size` makes
/// a seek a new ranged request and `short_seek_size` reads through short forward jumps.
pub fn shape_options(options: &mut Options, video_url: &str, audio_url: Option<&str>) {
    options.min_buffer = BUFFER;
    options.force_format = None;
    set_option(&mut options.format_options, "probesize", "500000");
    set_option(&mut options.format_options, "analyzeduration", "500000");
    if !is_hls(video_url) || audio_url.is_some_and(|a| !is_hls(a)) {
        set_option(&mut options.format_options, "request_size", "10485760");
        set_option(&mut options.format_options, "short_seek_size", "262144");
    }
    options.audio_input = audio_url.map(str::to_owned);
}

/// Watch page URL of a video, at a time and in its playlist.
pub fn watch_address(video_id: &str, playlist_id: Option<&str>, at: u64) -> String {
    let mut address = format!("https://www.youtube.com/watch?v={}", escape(video_id));
    if let Some(list) = playlist_id {
        address.push_str(&format!("&list={}", escape(list)));
    }
    address.push_str(&format!("&t={at}s"));
    address
}

pub fn thumbnail_address(video_id: &str) -> String {
    format!("https://i.ytimg.com/vi/{}/mqdefault.jpg", escape(video_id))
}

/// Percent-encodes everything but unreserved characters.
pub fn escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

/// Initial subtitles: the chosen language (empty for none), else the first preferred one available;
/// uploaded subtitles before automatic captions.
pub fn subtitle_track_for<'a>(
    media: &'a YoutubeMedia,
    chosen: Option<&str>,
    preferred: &[String],
) -> Option<&'a YoutubeSubtitleTrack> {
    if media.subtitles.is_empty() || chosen == Some("") {
        return None;
    }
    let uploaded: Vec<YoutubeSubtitleTrack> = media.subtitles.iter().filter(|t| !t.automatic).cloned().collect();
    let pick = |wanted: &str| {
        match_language(&uploaded, |t| &t.language, wanted)
            .and_then(|found| media.subtitles.iter().find(|t| t.url == found.url))
            .or_else(|| match_language(&media.subtitles, |t| &t.language, wanted))
    };
    match chosen {
        Some(chosen) => pick(chosen),
        None => preferred.iter().filter(|w| !w.is_empty()).find_map(|wanted| pick(wanted)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Utc;

    fn picture(url: &str, height: i32, codec: &str) -> YoutubeStartPicture {
        YoutubeStartPicture { codec: codec.into(), ..YoutubeStartPicture::new(url, height * 16 / 9, height) }
    }

    fn media() -> YoutubeMedia {
        let mut media = YoutubeMedia::new("v", "u1080", Some("a".into()), "ua", 1920, 1080, 60.0, Utc::now());
        media.pictures = vec![picture("u1080", 1080, "av01"), picture("u720", 720, "av01"), picture("u360", 360, "avc1")];
        media.choices = vec![
            picture("u1080", 1080, "av01"),
            picture("v1080", 1080, "vp9"),
            picture("u720", 720, "av01"),
            picture("h720", 720, "avc1"),
            picture("u360", 360, "avc1"),
        ];
        media
    }

    #[test]
    fn pictures_by_the_choice() {
        let m = media();
        assert_eq!(picture_for(&m, 0, None).video_url, "u1080");
        assert_eq!(picture_for(&m, 720, None).video_url, "u720");
        assert_eq!(picture_for(&m, 900, None).height, 720);
        assert_eq!(picture_for(&m, 720, Some("avc1")).video_url, "h720");
        assert_eq!(picture_for(&m, 1080, Some("vp9")).video_url, "v1080");
        // Below the lowest: the lowest.
        assert_eq!(picture_for(&m, 144, None).video_url, "u360");
        assert_eq!(picture_for(&m, 720, None).picture.as_ref().map(|p| p.height), Some(720));
    }

    #[test]
    fn rungs_and_failures() {
        assert_eq!(lower_height(1080), 720);
        assert_eq!(lower_height(721), 720);
        assert_eq!(lower_height(4320), 2160);
        assert_eq!(lower_height(360), 0);
        assert!(forbidden("Server returned 403 Forbidden (access denied)"));
        assert!(forbidden("HTTP 403"));
        assert!(!forbidden("Connection timed out"));
        assert!(is_hls("https://manifest.googlevideo.com/api/manifest/hls_playlist/expire/1/index.m3u8"));
        assert!(!is_hls("https://rr1.googlevideo.com/videoplayback?itag=137"));
    }

    #[test]
    fn sound_by_language() {
        let mut m = media();
        let track = |language: &str| YoutubeAudioTrack {
            language: language.into(),
            name: language.into(),
            url: format!("a-{language}"),
            original: language == "en-US",
        };
        m.audio_tracks = vec![track("en-US"), track("de"), track("tr")];
        m.audio_language = Some("en-US".into());
        assert_eq!(audio_track_for(&m, Some("de"), &[]).map(|t| t.url.as_str()), Some("a-de"));
        assert_eq!(audio_track_for(&m, None, &["tur".into()]).map(|t| t.url.as_str()), Some("a-tr"));
        // Original audio is already the wanted language.
        assert!(audio_track_for(&m, None, &["en".into(), "tr".into()]).is_none());
        assert!(audio_track_for(&m, None, &[]).is_none());
    }

    #[test]
    fn subtitles_by_language() {
        let mut m = media();
        let track = |language: &str, automatic: bool| YoutubeSubtitleTrack {
            language: language.into(),
            name: language.into(),
            url: format!("s-{language}-{automatic}"),
            automatic,
        };
        m.subtitles = vec![track("en", true), track("en-GB", false), track("tr", true)];
        assert_eq!(subtitle_track_for(&m, Some("en"), &[]).map(|t| t.url.as_str()), Some("s-en-GB-false"));
        assert_eq!(subtitle_track_for(&m, None, &["tur".into()]).map(|t| t.url.as_str()), Some("s-tr-true"));
        assert_eq!(subtitle_track_for(&m, None, &["de".into(), "eng".into()]).map(|t| t.url.as_str()), Some("s-en-GB-false"));
        assert!(subtitle_track_for(&m, Some(""), &["en".into()]).is_none());
        assert!(subtitle_track_for(&m, None, &[]).is_none());
    }

    #[test]
    fn options_for_whole_files_and_hls() {
        let mut options = Options::default();
        shape_options(&mut options, "https://rr1.googlevideo.com/videoplayback?x", Some("https://rr1.googlevideo.com/a"));
        let has = |o: &Options, k: &str| o.format_options.iter().any(|(key, _)| key == k);
        assert!(has(&options, "request_size") && has(&options, "short_seek_size"));
        assert_eq!(options.format_options.iter().filter(|(k, _)| k == "probesize").count(), 1);
        assert_eq!(options.audio_input.as_deref(), Some("https://rr1.googlevideo.com/a"));
        let mut hls = Options::default();
        shape_options(&mut hls, "https://x/hls_playlist/a/index.m3u8", None);
        assert!(!has(&hls, "request_size"));
        assert_eq!(hls.min_buffer, BUFFER);
    }

    #[test]
    fn descriptions_and_addresses() {
        let mut p = picture("u", 1080, "av01.0.08M.08");
        p.bitrate_kbps = 4200.0;
        p.premium = true;
        assert_eq!(picture_description(&p), "1080p · AV1 · ~4.2 Mb/s · Premium");
        assert_eq!(picture_description(&picture("u", 720, "vp09.00")), "720p · VP9");
        assert_eq!(watch_address("a b", Some("PL1"), 61), "https://www.youtube.com/watch?v=a%20b&list=PL1&t=61s");
    }
}
