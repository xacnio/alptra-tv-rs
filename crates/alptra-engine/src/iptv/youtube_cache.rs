//! A video's addresses cached on disk until they expire (about six hours), so reopening a video skips the 2-3 s
//! yt-dlp call, in this run or the next. An address that will not open is forgotten.

use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{OnceLock, RwLock};
use std::thread;
use std::time::{Duration as StdDuration, SystemTime, UNIX_EPOCH};

use chrono::{DateTime, Duration, SecondsFormat, TimeZone, Utc};
use regex::Regex;
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};

use super::refresher;
use super::youtube::{
    self, YoutubeAudioTrack, YoutubeMedia, YoutubeStartPicture, YoutubeSubtitleTrack,
};
use super::yt_dlp::{hex, with_suffix};

/// Bumped when the request shape changes beyond formats and account, so older cached addresses are ignored.
const ASKING_VERSION: &str = "12";

static DIRECTORY: RwLock<Option<PathBuf>> = RwLock::new(None);
static SWEPT: AtomicBool = AtomicBool::new(false);

/// Addresses this close to expiring are asked for again: a long video must not run out of them while it plays.
fn margin() -> Duration {
    Duration::hours(1)
}

/// Addresses that do not say when they expire are kept as long as the window kept them in memory.
fn undated_age() -> Duration {
    Duration::hours(2)
}

/// Where the addresses are kept; nothing is kept while it is not set.
pub fn directory() -> Option<PathBuf> {
    DIRECTORY.read().unwrap_or_else(|e| e.into_inner()).clone().filter(|d| !d.as_os_str().is_empty())
}

pub fn set_directory(folder: Option<PathBuf>) {
    *DIRECTORY.write().unwrap_or_else(|e| e.into_inner()) = folder;
}

/// `cache\youtube` in the data folder.
pub fn default_directory() -> PathBuf {
    crate::data_folder::root().join("cache").join("youtube")
}

fn expire_pattern() -> &'static Regex {
    static PATTERN: OnceLock<Regex> = OnceLock::new();
    PATTERN.get_or_init(|| Regex::new(r"(?:[?&]expire=|/expire/)(\d{9,11})").unwrap())
}

/// When the first of a video's addresses expires; None where none says.
pub fn expires_utc(media: &YoutubeMedia) -> Option<DateTime<Utc>> {
    let urls = [Some(&media.video_url), media.audio_url.as_ref(), media.start.as_ref().map(|s| &s.video_url)]
        .into_iter()
        .flatten()
        .chain(media.audio_tracks.iter().map(|t| &t.url));
    urls.filter_map(|url| url_expires_utc(url)).min()
}

pub(crate) fn url_expires_utc(url: &str) -> Option<DateTime<Utc>> {
    let digits = expire_pattern().captures(url)?.get(1)?.as_str();
    Utc.timestamp_opt(digits.parse().ok()?, 0).single()
}

/// Whether addresses can still be opened, and played through, from now.
pub fn still_good(media: &YoutubeMedia, now: DateTime<Utc>) -> bool {
    match expires_utc(media) {
        Some(expires) => expires - now > margin(),
        None => now - media.resolved_utc < undated_age(),
    }
}

pub fn read(video_id: &str, formats: &str, now: DateTime<Utc>) -> Option<YoutubeMedia> {
    let file = file_for(video_id, formats).filter(|f| f.is_file())?;
    let text = fs::read_to_string(&file).ok()?;
    let Ok(media) = parse(&text) else {
        return None;
    };
    if let Some(media) = media.filter(|m| m.video_id == video_id && still_good(m, now)) {
        return Some(media);
    }
    let _ = fs::remove_file(&file);
    None
}

pub fn write(media: &YoutubeMedia, formats: &str) {
    // Only what YouTube gives when it is not limiting: HLS. A whole file is what a limited (429) or
    // signed-in asking got, and kept it would have been played for hours after the limit went.
    let Some(file) = file_for(&media.video_id, formats) else {
        return;
    };
    let hls = media.video_url.contains("/hls_playlist/") || media.video_url.to_lowercase().contains(".m3u8");
    if expires_utc(media).is_none() || !hls {
        return;
    }
    let written = (|| -> std::io::Result<()> {
        if let Some(parent) = file.parent() {
            fs::create_dir_all(parent)?;
        }
        let temporary = with_suffix(&file, ".new");
        fs::write(&temporary, serialize(media))?;
        fs::rename(&temporary, &file)
    })();
    if written.is_ok() {
        sweep_once();
    }
}

/// Every kept set of a video's addresses: one of them would not open.
pub fn forget(video_id: &str) {
    let Some(folder) = directory().filter(|f| f.is_dir()) else {
        return;
    };
    if !safe_id(video_id) {
        return;
    }
    let prefix = format!("{}-", video_id.to_lowercase());
    if let Ok(entries) = fs::read_dir(folder) {
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().to_lowercase();
            if name.starts_with(&prefix) && name.ends_with(".json") {
                let _ = fs::remove_file(entry.path());
            }
        }
    }
}

/// Once a run, what has expired since goes.
fn sweep_once() {
    if SWEPT.swap(true, Ordering::SeqCst) {
        return;
    }
    let Some(folder) = directory() else {
        return;
    };
    thread::spawn(move || {
        let Some(old) = SystemTime::now().checked_sub(StdDuration::from_secs(8 * 60 * 60)) else {
            return;
        };
        let Ok(entries) = fs::read_dir(folder) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let is_json = path.extension().is_some_and(|e| e.eq_ignore_ascii_case("json"));
            if is_json && entry.metadata().and_then(|m| m.modified()).is_ok_and(|written| written < old) {
                let _ = fs::remove_file(path);
            }
        }
    });
}

fn safe_id(video_id: &str) -> bool {
    (1..=64).contains(&video_id.len())
        && video_id.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

/// .NET ticks (100 ns since 0001-01-01) of a file time.
fn ticks(time: SystemTime) -> i64 {
    const UNIX_TICKS: i64 = 621_355_968_000_000_000;
    match time.duration_since(UNIX_EPOCH) {
        Ok(after) => UNIX_TICKS + (after.as_nanos() / 100) as i64,
        Err(before) => UNIX_TICKS - (before.duration().as_nanos() / 100) as i64,
    }
}

/// One file for each video and way of asking for it: the formats and the account change what comes back.
fn file_for(video_id: &str, formats: &str) -> Option<PathBuf> {
    let folder = directory()?;
    if !safe_id(video_id) {
        return None;
    }
    let mut session = youtube::authentication();
    if !youtube::authentication_arguments().is_empty() {
        let cookies = fs::metadata(youtube::cookies_file()?).ok()?;
        session += &format!("\n{}\n{}", ticks(cookies.modified().ok()?), cookies.len());
    }
    let codec = youtube::normalize_codec(Some(&youtube::preferred_codec()));
    let hash = Sha256::digest(format!("{ASKING_VERSION}\n{formats}\n{session}\n{codec}").as_bytes());
    Some(folder.join(format!("{video_id}-{}.json", hex(&hash[..8]))))
}

pub(crate) fn serialize(media: &YoutubeMedia) -> String {
    let mut root = Map::new();
    root.insert("videoId".into(), json!(media.video_id));
    root.insert("videoUrl".into(), json!(media.video_url));
    root.insert("audioUrl".into(), json!(media.audio_url));
    root.insert("userAgent".into(), json!(media.user_agent));
    root.insert("width".into(), json!(media.width));
    root.insert("height".into(), json!(media.height));
    root.insert("seconds".into(), json!(media.seconds));
    root.insert("resolved".into(), json!(media.resolved_utc.to_rfc3339_opts(SecondsFormat::AutoSi, false)));
    root.insert("audioLanguage".into(), json!(media.audio_language));
    root.insert("usedAccount".into(), json!(media.used_account));
    if let Some(picture) = &media.picture {
        root.insert("picture".into(), picture_json(picture));
    }
    if let Some(start) = &media.start {
        root.insert("start".into(), picture_json(start));
    }
    root.insert("pictures".into(), Value::Array(media.pictures.iter().map(picture_json).collect()));
    root.insert("choices".into(), Value::Array(media.choices.iter().map(picture_json).collect()));
    root.insert(
        "audioTracks".into(),
        Value::Array(
            media
                .audio_tracks
                .iter()
                .map(|t| json!({"language": t.language, "name": t.name, "url": t.url, "original": t.original}))
                .collect(),
        ),
    );
    root.insert(
        "subtitles".into(),
        Value::Array(
            media
                .subtitles
                .iter()
                .map(|t| json!({"language": t.language, "name": t.name, "url": t.url, "automatic": t.automatic}))
                .collect(),
        ),
    );
    Value::Object(root).to_string()
}

/// None where the file names no video; Err where it is no JSON at all.
pub(crate) fn parse(text: &str) -> Result<Option<YoutubeMedia>, serde_json::Error> {
    let root: Value = serde_json::from_str(text)?;
    let (Some(video_id), Some(video_url)) =
        (str_of(&root, "videoId").filter(|v| !v.is_empty()), str_of(&root, "videoUrl").filter(|v| !v.is_empty()))
    else {
        return Ok(None);
    };
    let resolved = str_of(&root, "resolved")
        .and_then(|r| DateTime::parse_from_rfc3339(r).ok())
        .map(|r| r.with_timezone(&Utc))
        .unwrap_or(DateTime::<Utc>::MIN_UTC);
    let mut media = YoutubeMedia::new(
        video_id,
        video_url,
        str_of(&root, "audioUrl").map(str::to_owned),
        str_of(&root, "userAgent").unwrap_or(refresher::DEFAULT_USER_AGENT),
        number(&root, "width"),
        number(&root, "height"),
        root.get("seconds").and_then(Value::as_f64).unwrap_or(0.0),
        resolved,
    );
    let picture_at = |name: &str| {
        root.get(name)
            .filter(|p| p.is_object() && str_of(p, "videoUrl").is_some_and(|u| !u.is_empty()))
            .map(read_picture)
    };
    let pictures_in = |name: &str| -> Vec<YoutubeStartPicture> {
        items(&root, name)
            .iter()
            .filter(|i| str_of(i, "videoUrl").is_some_and(|u| !u.is_empty()))
            .map(read_picture)
            .collect()
    };
    let owned = |item: &Value, name: &str| str_of(item, name).unwrap_or_default().to_owned();
    media.audio_language = str_of(&root, "audioLanguage").map(str::to_owned);
    media.used_account = root.get("usedAccount") == Some(&Value::Bool(true));
    media.picture = picture_at("picture");
    media.start = picture_at("start");
    media.pictures = pictures_in("pictures");
    media.choices = pictures_in("choices");
    media.audio_tracks = items(&root, "audioTracks")
        .iter()
        .map(|i| YoutubeAudioTrack {
            language: owned(i, "language"),
            name: owned(i, "name"),
            url: owned(i, "url"),
            original: i.get("original") == Some(&Value::Bool(true)),
        })
        .collect();
    media.subtitles = items(&root, "subtitles")
        .iter()
        .map(|i| YoutubeSubtitleTrack {
            language: owned(i, "language"),
            name: owned(i, "name"),
            url: owned(i, "url"),
            automatic: i.get("automatic") == Some(&Value::Bool(true)),
        })
        .collect();
    media.cached = true;
    Ok(Some(media))
}

fn picture_json(picture: &YoutubeStartPicture) -> Value {
    let mut item = Map::new();
    item.insert("videoUrl".into(), json!(picture.video_url));
    item.insert("width".into(), json!(picture.width));
    item.insert("height".into(), json!(picture.height));
    item.insert("codec".into(), json!(picture.codec));
    item.insert("formatId".into(), json!(picture.format_id));
    item.insert("bitrateKbps".into(), json!(picture.bitrate_kbps));
    item.insert("premium".into(), json!(picture.premium));
    if let Some(account) = picture.used_account {
        item.insert("usedAccount".into(), json!(account));
    }
    if let Some(audio) = &picture.audio_url {
        item.insert("audioUrl".into(), json!(audio));
    }
    if let Some(agent) = &picture.user_agent {
        item.insert("userAgent".into(), json!(agent));
    }
    Value::Object(item)
}

fn read_picture(item: &Value) -> YoutubeStartPicture {
    YoutubeStartPicture {
        video_url: str_of(item, "videoUrl").unwrap_or_default().into(),
        width: number(item, "width"),
        height: number(item, "height"),
        codec: str_of(item, "codec").unwrap_or_default().into(),
        format_id: str_of(item, "formatId").unwrap_or_default().into(),
        bitrate_kbps: item.get("bitrateKbps").and_then(Value::as_f64).unwrap_or(0.0),
        premium: item.get("premium") == Some(&Value::Bool(true)),
        used_account: item.get("usedAccount").and_then(Value::as_bool),
        audio_url: str_of(item, "audioUrl").map(str::to_owned),
        user_agent: str_of(item, "userAgent").map(str::to_owned),
    }
}

fn items<'a>(root: &'a Value, name: &str) -> &'a [Value] {
    root.get(name).and_then(Value::as_array).map(Vec::as_slice).unwrap_or_default()
}

fn str_of<'a>(item: &'a Value, name: &str) -> Option<&'a str> {
    item.get(name)?.as_str()
}

fn number(item: &Value, name: &str) -> i32 {
    item.get(name).and_then(Value::as_i64).and_then(|n| i32::try_from(n).ok()).unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(expire: i64) -> YoutubeMedia {
        let mut media = YoutubeMedia::new(
            "vid_1",
            &format!("https://x/hls_playlist/expire/{expire}/a"),
            Some(format!("https://x/a?expire={}&x=1", expire + 100)),
            "UA",
            1280,
            720,
            61.5,
            Utc.timestamp_opt(1_700_000_000, 0).unwrap(),
        );
        media.audio_language = Some("en".into());
        media.picture = Some(YoutubeStartPicture {
            codec: "avc1".into(),
            used_account: Some(false),
            ..YoutubeStartPicture::new(&media.video_url, 1280, 720)
        });
        media.pictures = vec![YoutubeStartPicture::new("p", 640, 360)];
        media.audio_tracks =
            vec![YoutubeAudioTrack { language: "tr".into(), name: "Türkçe".into(), url: "u".into(), original: true }];
        let subtitle = YoutubeSubtitleTrack { language: "de".into(), name: "D".into(), url: "s".into(), automatic: false };
        media.subtitles = vec![subtitle];
        media
    }

    #[test]
    fn reads_what_it_wrote() {
        let media = sample(1_800_000_000);
        let back = parse(&serialize(&media)).unwrap().unwrap();
        assert!(back.cached);
        assert_eq!(YoutubeMedia { cached: false, ..back }, media);
        assert_eq!(parse(r#"{"videoId":""}"#).unwrap(), None);
        assert!(parse("{").is_err());
    }

    #[test]
    fn expiry_comes_from_the_earliest_address() {
        let media = sample(1_800_000_000);
        assert_eq!(expires_utc(&media).unwrap().timestamp(), 1_800_000_000);
        let now = Utc.timestamp_opt(1_800_000_000 - 7200, 0).unwrap();
        assert!(still_good(&media, now));
        assert!(!still_good(&media, now + Duration::minutes(61)));
        assert_eq!(url_expires_utc("https://x/?expire=12"), None);
    }

    #[test]
    fn keeps_and_forgets_in_its_folder() {
        let dir = tempfile::tempdir().unwrap();
        set_directory(Some(dir.path().to_owned()));
        let far = Utc::now().timestamp() + 6 * 3600;
        let media = sample(far);
        write(&media, "f");
        let kept = read("vid_1", "f", Utc::now()).unwrap();
        assert!(kept.cached);
        assert!(read("vid_1", "other", Utc::now()).is_none());
        forget("vid_1");
        assert!(read("vid_1", "f", Utc::now()).is_none());

        let mut whole = sample(far);
        whole.video_url = format!("https://x/videoplayback?expire={far}");
        write(&whole, "f");
        assert!(read("vid_1", "f", Utc::now()).is_none());
        set_directory(None);
    }
}
