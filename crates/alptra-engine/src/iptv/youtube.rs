//! Reads YouTube through the bundled yt-dlp: playlist videos and lengths, and a video's addresses at play time.
//! The database keeps only `youtube://playlist/ID`; addresses expire within hours and are fetched per start.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicI64, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::sync::{Mutex, OnceLock, RwLock};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::Result;
use chrono::{DateTime, TimeZone, Utc};
use serde_json::Value;

use super::models::IptvError;
use super::yt_dlp::{hidden_command, run_captured, Cancelled, Waited};
use super::{pot_provider, refresher, youtube_cache};

const PREFIX: &str = "youtube://playlist/";
const LIVE_PREFIX: &str = "youtube://channel/";

pub const AUTHENTICATION_SETTING_KEY: &str = "youtube_authentication";
pub const QUALITY_SETTING_KEY: &str = "youtube_quality";
pub const QUALITY_MODE_SETTING_KEY: &str = "youtube_quality_mode";
pub const CODEC_SETTING_KEY: &str = "youtube_codec";
pub const COOKIES_FILE_AUTHENTICATION: &str = "file";
pub const AUTOMATIC_QUALITY: i32 = 0;
pub const MAXIMUM_QUALITY: i32 = 1;
pub const FIXED_QUALITY: i32 = 2;
pub const TRANSITION_SECONDS_SETTING_KEY: &str = "youtube_transition_seconds";
pub const DEFAULT_TRANSITION_SECONDS: i32 = 3;
pub const QUICK_START_SETTING_KEY: &str = "youtube_quick_start";

/// The height a video is opened at when it starts quickly.
pub const START_HEIGHT: i32 = 360;

const VIDEO_FAILURE: &str = "YouTube did not return the video.";

/// One video of a playlist, with the length its schedule counts.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct YoutubeVideo {
    pub id: String,
    pub title: String,
    pub seconds: i32,
}

/// A YouTube playlist, only the videos that can be played and have a length.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct YoutubePlaylist {
    pub id: String,
    pub title: String,
    pub channel: String,
    pub logo_url: String,
    pub videos: Vec<YoutubeVideo>,
}

impl YoutubePlaylist {
    pub fn total_seconds(&self) -> i64 {
        self.videos.iter().map(|v| v.seconds as i64).sum()
    }
}

/// A YouTube creator and the broadcast it has on air right now.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct YoutubeLiveChannel {
    pub handle: String,
    pub name: String,
    pub logo_url: String,
    pub video_id: Option<String>,
    pub title: String,
    pub started_utc: Option<DateTime<Utc>>,
}

/// Where a video is played from: picture and sound come apart on YouTube, as two addresses.
/// `audio_url` is None where one address holds both.
#[derive(Clone, Debug, PartialEq)]
pub struct YoutubeMedia {
    pub video_id: String,
    pub video_url: String,
    pub audio_url: Option<String>,
    pub user_agent: String,
    pub width: i32,
    pub height: i32,
    pub seconds: f64,
    pub resolved_utc: DateTime<Utc>,
    /// The sound in each language a video is dubbed in; empty for a video with one.
    pub audio_tracks: Vec<YoutubeAudioTrack>,
    /// The language of `audio_url`, the one YouTube plays by default.
    pub audio_language: Option<String>,
    /// The subtitles uploaded with the video, and the captions made of its original language.
    pub subtitles: Vec<YoutubeSubtitleTrack>,
    /// A small picture of the same kind to open the video with while the one asked for is made ready;
    /// None where the picture asked for is small already.
    pub start: Option<YoutubeStartPicture>,
    /// Every picture that can take the place of `video_url` with the same sound: one per height, tallest
    /// first. Empty where picture and sound came as one file.
    pub pictures: Vec<YoutubeStartPicture>,
    /// What the quality menu offers: for each height one picture of each codec, tallest first.
    pub choices: Vec<YoutubeStartPicture>,
    /// Read back from the media cache rather than asked of YouTube.
    pub cached: bool,
    pub used_account: bool,
    pub picture: Option<YoutubeStartPicture>,
}

impl YoutubeMedia {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        video_id: &str,
        video_url: &str,
        audio_url: Option<String>,
        user_agent: &str,
        width: i32,
        height: i32,
        seconds: f64,
        resolved_utc: DateTime<Utc>,
    ) -> Self {
        Self {
            video_id: video_id.into(),
            video_url: video_url.into(),
            audio_url,
            user_agent: user_agent.into(),
            width,
            height,
            seconds,
            resolved_utc,
            audio_tracks: Vec::new(),
            audio_language: None,
            subtitles: Vec::new(),
            start: None,
            pictures: Vec::new(),
            choices: Vec::new(),
            cached: false,
            used_account: false,
            picture: None,
        }
    }

    pub fn with_picture(&self, picture: &YoutubeStartPicture) -> Self {
        Self {
            video_url: picture.video_url.clone(),
            width: picture.width,
            height: picture.height,
            picture: Some(picture.clone()),
            used_account: picture.used_account.unwrap_or(self.used_account),
            audio_url: picture.audio_url.clone().or_else(|| self.audio_url.clone()),
            user_agent: picture.user_agent.clone().unwrap_or_else(|| self.user_agent.clone()),
            ..self.clone()
        }
    }
}

/// A picture of a video without its sound.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct YoutubeStartPicture {
    pub video_url: String,
    pub width: i32,
    pub height: i32,
    pub codec: String,
    pub format_id: String,
    /// Reported video bitrate in kb/s, not measured network throughput.
    pub bitrate_kbps: f64,
    pub premium: bool,
    pub used_account: Option<bool>,
    pub audio_url: Option<String>,
    pub user_agent: Option<String>,
}

impl YoutubeStartPicture {
    pub fn new(video_url: &str, width: i32, height: i32) -> Self {
        Self { video_url: video_url.into(), width, height, ..Default::default() }
    }
}

/// A video's sound in one language. `original` is the language it was made in.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct YoutubeAudioTrack {
    pub language: String,
    pub name: String,
    pub url: String,
    pub original: bool,
}

/// A video's subtitles in one language, as WebVTT. `automatic` for captions YouTube made itself.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct YoutubeSubtitleTrack {
    pub language: String,
    pub name: String,
    pub url: String,
    pub automatic: bool,
}

// --- settings ---

static PREFERRED_CODEC: RwLock<String> = RwLock::new(String::new());
static TOOL_DIRECTORY: RwLock<Option<PathBuf>> = RwLock::new(None);
static AUTHENTICATION: RwLock<String> = RwLock::new(String::new());
static ROBOT_CHECK_COOKIES_FILE: RwLock<Option<PathBuf>> = RwLock::new(None);
static COOKIES_FILE: RwLock<Option<PathBuf>> = RwLock::new(None);
static MAXIMUM_HEIGHT: AtomicI32 = AtomicI32::new(0);
static QUALITY_MODE: AtomicI32 = AtomicI32::new(0);
static TRANSITION_SECONDS: AtomicI32 = AtomicI32::new(DEFAULT_TRANSITION_SECONDS);
static QUICK_START: AtomicBool = AtomicBool::new(true);
static FILE_FALLBACKS: Mutex<Option<HashMap<String, i64>>> = Mutex::new(None);
/// Videos whose Premium picture would not play: they are left without one a while.
static PREMIUM_FALLBACKS: Mutex<Option<HashMap<String, i64>>> = Mutex::new(None);
/// Until when the account is used from the first asking: YouTube asked this connection to prove it is
/// not a bot, and asking without it first would only be refused again.
static ACCOUNT_FIRST_UNTIL: AtomicI64 = AtomicI64::new(0);

fn read<T: Clone>(lock: &RwLock<T>) -> T {
    lock.read().unwrap_or_else(|e| e.into_inner()).clone()
}

fn write<T>(lock: &RwLock<T>, value: T) {
    *lock.write().unwrap_or_else(|e| e.into_inner()) = value;
}

/// Milliseconds on a monotonic clock.
fn tick() -> i64 {
    static START: OnceLock<Instant> = OnceLock::new();
    START.get_or_init(Instant::now).elapsed().as_millis() as i64 + 1
}

pub fn preferred_codec() -> String {
    read(&PREFERRED_CODEC)
}

pub fn set_preferred_codec(codec: &str) {
    write(&PREFERRED_CODEC, codec.to_owned());
}

pub fn normalize_codec(codec: Option<&str>) -> String {
    match codec {
        Some(c @ ("av01" | "vp9" | "avc1")) => c.to_owned(),
        _ => String::new(),
    }
}

/// yt-dlp's own folder, set by the application; otherwise it is looked for on PATH.
pub fn tool_directory() -> Option<PathBuf> {
    read(&TOOL_DIRECTORY)
}

pub fn set_tool_directory(folder: Option<PathBuf>) {
    write(&TOOL_DIRECTORY, folder);
}

/// Empty for an anonymous request, or "file" for cookies made by the application's own sign-in.
pub fn authentication() -> String {
    read(&AUTHENTICATION)
}

pub fn set_authentication(value: &str) {
    let value =
        if value.eq_ignore_ascii_case(COOKIES_FILE_AUTHENTICATION) { COOKIES_FILE_AUTHENTICATION } else { "" };
    write(&AUTHENTICATION, value.to_owned());
}

/// The cookies the robot check left in the application's own browser, no account. Given to yt-dlp when
/// it asks without an account, where it exists.
pub fn robot_check_cookies_file() -> Option<PathBuf> {
    read(&ROBOT_CHECK_COOKIES_FILE)
}

pub fn set_robot_check_cookies_file(file: Option<PathBuf>) {
    write(&ROBOT_CHECK_COOKIES_FILE, file);
}

/// A Netscape cookies file owned by the application.
pub fn cookies_file() -> Option<PathBuf> {
    read(&COOKIES_FILE)
}

pub fn set_cookies_file(file: Option<PathBuf>) {
    write(&COOKIES_FILE, file);
}

/// Zero for automatic or best available, otherwise the user's maximum picture height.
pub fn maximum_height() -> i32 {
    MAXIMUM_HEIGHT.load(Ordering::SeqCst)
}

pub fn set_maximum_height(height: i32) {
    MAXIMUM_HEIGHT.store(height, Ordering::SeqCst);
}

/// `AUTOMATIC_QUALITY`, `MAXIMUM_QUALITY` or `FIXED_QUALITY`.
pub fn quality_mode() -> i32 {
    QUALITY_MODE.load(Ordering::SeqCst)
}

pub fn set_quality_mode(mode: i32) {
    QUALITY_MODE.store(mode, Ordering::SeqCst);
}

/// How long one video of a playlist channel takes to give way to the next.
pub fn transition_seconds() -> i32 {
    TRANSITION_SECONDS.load(Ordering::SeqCst)
}

pub fn set_transition_seconds(seconds: i32) {
    TRANSITION_SECONDS.store(seconds, Ordering::SeqCst);
}

/// Videos open at `START_HEIGHT` and move up to the quality asked for once they play.
pub fn quick_start() -> bool {
    QUICK_START.load(Ordering::SeqCst)
}

pub fn set_quick_start(value: bool) {
    QUICK_START.store(value, Ordering::SeqCst);
}

/// The data folder's places for cookies, kept addresses, fetched yt-dlp releases and the token provider.
pub fn use_data_folder() {
    let root = crate::data_folder::root();
    set_cookies_file(Some(root.join("youtube-cookies.txt")));
    set_robot_check_cookies_file(Some(root.join("youtube-robot-check-cookies.txt")));
    youtube_cache::set_directory(Some(youtube_cache::default_directory()));
    super::yt_dlp::set_updates_directory(Some(super::yt_dlp::default_updates_directory()));
    pot_provider::set_directory(Some(pot_provider::default_directory()));
}

/// A robot check was passed: what was taken for a limit is asked again at once.
pub fn forget_limits() {
    ACCOUNT_FIRST_UNTIL.store(0, Ordering::SeqCst);
}

fn fallback_until(map: &Mutex<Option<HashMap<String, i64>>>, video_id: &str) -> Option<i64> {
    map.lock().unwrap_or_else(|e| e.into_inner()).as_ref().and_then(|m| m.get(video_id).copied())
}

fn set_fallback(map: &Mutex<Option<HashMap<String, i64>>>, video_id: &str, until: Option<i64>) {
    let mut guard = map.lock().unwrap_or_else(|e| e.into_inner());
    let entries = guard.get_or_insert_with(HashMap::new);
    match until {
        Some(until) => entries.insert(video_id.to_owned(), until),
        None => entries.remove(video_id),
    };
}

/// A stream that would not play: an account's is not asked for first any longer; an anonymous whole
/// file is left for HLS for that video a while.
pub fn report_playback_failure(media: &YoutubeMedia) {
    if media.picture.as_ref().is_some_and(|p| p.premium) {
        set_fallback(&PREMIUM_FALLBACKS, &media.video_id, Some(tick() + 10 * 60_000));
    } else if media.used_account {
        ACCOUNT_FIRST_UNTIL.store(0, Ordering::SeqCst);
    } else {
        set_fallback(&FILE_FALLBACKS, &media.video_id, Some(tick() + 5 * 60_000));
    }
}

// --- addresses ---

pub fn stream_address(playlist_id: &str) -> String {
    format!("{PREFIX}{playlist_id}")
}

/// Stable address kept for a creator's live broadcast channel.
pub fn live_stream_address(handle: &str) -> String {
    format!("{LIVE_PREFIX}{handle}")
}

pub fn playlist_address(playlist_id: &str) -> String {
    format!("https://www.youtube.com/playlist?list={}", escape_data(playlist_id))
}

fn strip_prefix_ignore_case<'a>(text: &'a str, prefix: &str) -> Option<&'a str> {
    let head = text.get(..prefix.len())?;
    head.eq_ignore_ascii_case(prefix).then(|| &text[prefix.len()..])
}

pub fn stream_playlist(address: &str) -> Option<String> {
    let id = strip_prefix_ignore_case(address, PREFIX)?.trim_matches('/');
    is_playlist_id(id).then(|| id.to_owned())
}

/// Reads the creator identity kept by `live_stream_address`.
pub fn live_channel(address: &str) -> Option<String> {
    let value = unescape_data(strip_prefix_ignore_case(address, LIVE_PREFIX)?.trim_matches('/'));
    is_channel_handle(&value).then_some(value)
}

fn web_url(input: &str) -> Option<url::Url> {
    let mut text = input.trim().to_owned();
    if !text.contains("://") {
        text = format!("https://{text}");
    }
    let uri = url::Url::parse(&text).ok()?;
    matches!(uri.scheme(), "http" | "https").then_some(uri)
}

/// Accepts a playlist link (youtube.com/playlist?list=..., watch links with list=, youtu.be, music.youtube.com).
/// Mixes (RD...), Watch Later and Liked are per-account and keep changing, so they are refused.
pub fn playlist_id_from_input(input: &str) -> Option<String> {
    let uri = web_url(input)?;
    let host = uri.host_str()?.to_lowercase();
    if !matches!(host.as_str(), "youtube.com" | "www.youtube.com" | "m.youtube.com" | "music.youtube.com" | "youtu.be")
    {
        return None;
    }
    for pair in uri.query().unwrap_or_default().split('&').filter(|p| !p.is_empty()) {
        if let Some(equals) = pair.find('=').filter(|&e| e > 0) {
            if &pair[..equals] == "list" {
                let id = unescape_data(&pair[equals + 1..]);
                return is_playlist_id(&id).then_some(id);
            }
        }
    }
    None
}

/// Accepts a creator's @handle or /channel/UC... page. The stored address opens that creator's /live
/// page, which yt-dlp resolves only while a broadcast is on air.
pub fn live_channel_from_input(input: &str) -> Option<String> {
    let text = input.trim();
    if text.starts_with('@') && is_channel_handle(text) {
        return Some(text.to_owned());
    }
    let uri = web_url(text)?;
    let host = uri.host_str()?.to_lowercase();
    if !matches!(host.as_str(), "youtube.com" | "www.youtube.com" | "m.youtube.com") {
        return None;
    }
    let parts: Vec<&str> = uri.path().split('/').filter(|p| !p.is_empty()).collect();
    if parts.len() == 1 && parts[0].starts_with('@') && is_channel_handle(parts[0]) {
        return Some(parts[0].to_owned());
    }
    if parts.len() == 2 && parts[0].eq_ignore_ascii_case("channel") && is_channel_handle(parts[1]) {
        return Some(parts[1].to_owned());
    }
    None
}

fn is_playlist_id(id: &str) -> bool {
    (10..=64).contains(&id.chars().count())
        && !id.starts_with("RD")
        && !matches!(id, "WL" | "LL" | "LM")
        && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

fn is_channel_handle(value: &str) -> bool {
    (3..=128).contains(&value.chars().count())
        && value.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.' | '@'))
        && (value.starts_with('@') || value.starts_with("UC"))
}

/// Percent-encodes everything but the unreserved characters, as .NET's Uri.EscapeDataString.
pub(crate) fn escape_data(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

/// Decodes %XX sequences; others are left as they are.
pub(crate) fn unescape_data(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            let digit = |b: u8| (b as char).to_digit(16);
            if let (Some(high), Some(low)) = (digit(bytes[i + 1]), digit(bytes[i + 2])) {
                out.push((high * 16 + low) as u8);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8(out).unwrap_or_else(|e| String::from_utf8_lossy(e.as_bytes()).into_owned())
}

// --- asking ---

pub fn get_playlist(playlist_id: &str, cancel: &AtomicBool) -> Result<YoutubePlaylist> {
    let arguments = ["--flat-playlist".to_owned(), "-J".to_owned(), playlist_address(playlist_id)];
    let json = run(&arguments, Duration::from_secs(3 * 60), "YouTube did not return the playlist.", cancel)?;
    Ok(parse_playlist(playlist_id, &json)?)
}

/// Finds the channel's broadcast at its live page. An offline creator is a normal result with no video id,
/// not a channel that can accidentally start an old upload.
pub fn get_live_channel(handle: &str, cancel: &AtomicBool) -> Result<YoutubeLiveChannel> {
    if !is_channel_handle(handle) {
        return Err(IptvError::new("The YouTube channel address is not valid.").into());
    }
    let path = if handle.starts_with('@') {
        format!("https://www.youtube.com/{}/live", escape_data(handle))
    } else {
        format!("https://www.youtube.com/channel/{}/live", escape_data(handle))
    };
    let arguments = ["-J".to_owned(), "--no-playlist".to_owned(), path];
    match run(&arguments, Duration::from_secs(60), "The YouTube channel could not be read.", cancel) {
        Ok(json) => Ok(parse_live_channel(handle, &json)?),
        Err(e) => {
            if let Some(known) = e.downcast_ref::<IptvError>() {
                let detail = known.detail.to_lowercase();
                if detail.contains("not currently live") || detail.contains("no video") {
                    return Ok(YoutubeLiveChannel {
                        handle: handle.into(),
                        name: handle.into(),
                        logo_url: String::new(),
                        video_id: None,
                        title: String::new(),
                        started_utc: None,
                    });
                }
            }
            Err(e)
        }
    }
}

pub(crate) fn parse_live_channel(handle: &str, json: &str) -> Result<YoutubeLiveChannel, IptvError> {
    let root: Value = serde_json::from_str(json).map_err(|e| {
        IptvError::with_detail("The YouTube channel could not be read.", e.to_string()).caused_by(e)
    })?;
    let live = text(&root, "live_status") == Some("is_live");
    let video = if live { text(&root, "id").map(str::to_owned) } else { None };
    // `thumbnail` is the stable JPG chosen for the video; the last of `thumbnails` is often a transient
    // WebP live marker that some decoders fail on.
    let mut logo = text(&root, "thumbnail").unwrap_or_default().to_owned();
    if logo.is_empty() {
        for thumbnail in array(&root, "thumbnails") {
            if let Some(url) = text(thumbnail, "url").filter(|u| !u.is_empty()) {
                if !url.to_lowercase().contains(".webp") {
                    logo = url.to_owned();
                }
            }
        }
    }
    let started = root
        .get("release_timestamp")
        .filter(|v| v.is_number())
        .and_then(|v| v.as_i64().or_else(|| v.as_f64().map(|f| f as i64)))
        .and_then(|s| Utc.timestamp_opt(s, 0).single());
    Ok(YoutubeLiveChannel {
        handle: handle.into(),
        name: text(&root, "channel").or_else(|| text(&root, "uploader")).unwrap_or(handle).to_owned(),
        logo_url: logo,
        video_id: video,
        title: text(&root, "title").unwrap_or_default().to_owned(),
        started_utc: started,
    })
}

/// A video's addresses. VOD HLS is preferred: whole-file variants look seekable, but the player can spend tens
/// of seconds building their remote index. HTTPS is the fallback for videos without HLS.
pub fn resolve(
    video_id: &str,
    maximum_height: i32,
    fixed_height: bool,
    use_cache: bool,
    cancel: &AtomicBool,
) -> Result<YoutubeMedia> {
    let hls_only = fallback_until(&FILE_FALLBACKS, video_id).is_some_and(|until| tick() < until);
    if !hls_only {
        set_fallback(&FILE_FALLBACKS, video_id, None);
    }
    let formats = formats(maximum_height, fixed_height, hls_only);
    if use_cache {
        if let Some(kept) = youtube_cache::read(video_id, &formats, Utc::now()) {
            return Ok(kept);
        }
    }

    let arguments = [
        "-J".to_owned(),
        "--no-playlist".to_owned(),
        "-f".to_owned(),
        formats.clone(),
        format!("https://www.youtube.com/watch?v={}", escape_data(video_id)),
    ];

    // A Premium account's own pictures come only with the account. It is asked at the same time as the
    // anonymous request, which keeps HLS and every rung, and its Premium pictures take their height's place.
    let premium_allowed = fallback_until(&PREMIUM_FALLBACKS, video_id).is_none_or(|until| tick() >= until);
    if premium_allowed {
        set_fallback(&PREMIUM_FALLBACKS, video_id, None);
    }
    let ask_premium = premium_allowed
        && !hls_only
        && (maximum_height <= 0 || maximum_height >= 1080)
        && !authentication_arguments().is_empty();
    let premium_stop = AtomicBool::new(false);
    let timeout = Duration::from_secs(60);

    let (media, premium_unknown) = thread::scope(|scope| {
        let (sender, answer) = mpsc::channel::<Result<String>>();
        let asking = ask_premium.then(|| {
            let (arguments, premium_stop) = (&arguments, &premium_stop);
            scope.spawn(move || {
                let _ = sender.send(run_once(arguments, timeout, VIDEO_FAILURE, cancel, Some(premium_stop), true));
            })
        });

        let result = (|| -> Result<(YoutubeMedia, bool)> {
            let (json, used_account) = run_with_session(&arguments, timeout, VIDEO_FAILURE, cancel)?;
            let mut parsed = parse_media(video_id, &json, maximum_height, hls_only)?;
            parsed.used_account = used_account;
            let media = stamp_session(parsed);
            if asking.is_some() && !media.used_account && has_full_hd_upload(&media) {
                with_premium_answer(media, &answer, maximum_height, cancel)
            } else if asking.is_some() && !media.used_account && media.pictures.is_empty() {
                // Limited (429), YouTube may still answer anonymously with one small file of picture and
                // sound: the account's answer, already on its way, is taken instead where it has more.
                account_instead(media, &answer, maximum_height, hls_only, cancel)
            } else {
                Ok((media, false))
            }
        })();

        premium_stop.store(true, Ordering::SeqCst);
        if let Some(asking) = asking {
            let _ = asking.join();
        }
        result
    })?;

    if use_cache && !premium_unknown {
        youtube_cache::write(&media, &formats);
    }
    Ok(media)
}

/// Premium pictures exist only for an upload of 1080p or more, not for its upscaled rungs.
fn has_full_hd_upload(media: &YoutubeMedia) -> bool {
    media.pictures.iter().any(|p| p.height >= 1080 && !p.format_id.ends_with("-sr"))
}

/// The account's answer, waited for six seconds more at most. None: it did not come in time.
fn wait_answer(answer: &Receiver<Result<String>>, cancel: &AtomicBool) -> Result<Option<Result<String>>> {
    let until = Instant::now() + Duration::from_secs(6);
    loop {
        if cancel.load(Ordering::SeqCst) {
            return Err(Cancelled.into());
        }
        let left = until.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Ok(None);
        }
        match answer.recv_timeout(left.min(Duration::from_millis(50))) {
            Ok(result) => return Ok(Some(result)),
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => return Ok(None),
        }
    }
}

/// The account's answer, waited for a few seconds more at most; nothing changes without it. Unknown: the
/// account did not answer, and the anonymous answer is not kept, so the next asking tries it again.
fn with_premium_answer(
    anonymous: YoutubeMedia,
    answer: &Receiver<Result<String>>,
    maximum_height: i32,
    cancel: &AtomicBool,
) -> Result<(YoutubeMedia, bool)> {
    let Some(result) = wait_answer(answer, cancel)? else {
        return Ok((anonymous, true));
    };
    match result.and_then(|json| Ok(parse_media(&anonymous.video_id, &json, maximum_height, false)?)) {
        Ok(account) => Ok((with_premium(&anonymous, account, maximum_height), false)),
        Err(e) if e.is::<IptvError>() => Ok((anonymous, true)),
        Err(e) => Err(e),
    }
}

fn account_instead(
    anonymous: YoutubeMedia,
    answer: &Receiver<Result<String>>,
    maximum_height: i32,
    hls_only: bool,
    cancel: &AtomicBool,
) -> Result<(YoutubeMedia, bool)> {
    let Some(result) = wait_answer(answer, cancel)? else {
        return Ok((anonymous, true));
    };
    match result.and_then(|json| Ok(parse_media(&anonymous.video_id, &json, maximum_height, hls_only)?)) {
        Ok(mut account) => {
            account.used_account = true;
            let account = stamp_session(account);
            Ok(if account.pictures.is_empty() { (anonymous, false) } else { (account, false) })
        }
        Err(e) if e.is::<IptvError>() => Ok((anonymous, true)),
        Err(e) => Err(e),
    }
}

/// The anonymous pictures, each height the account has a Premium picture of taking that one instead; the
/// chosen picture too, where its height has one.
pub(crate) fn with_premium(anonymous: &YoutubeMedia, mut account: YoutubeMedia, maximum_height: i32) -> YoutubeMedia {
    account.used_account = true;
    let account = stamp_session(account);
    let mut premium: Vec<(i32, YoutubeStartPicture)> = Vec::new();
    for p in account.pictures.iter().filter(|p| {
        p.premium && p.used_account == Some(true) && (maximum_height <= 0 || p.height <= maximum_height)
    }) {
        match premium.iter_mut().find(|(h, _)| *h == p.height) {
            Some((_, best)) => {
                let rank = |q: &YoutubeStartPicture| (codec_preferred(&q.codec), q.bitrate_kbps);
                if rank(p) > rank(best) {
                    *best = p.clone();
                }
            }
            None => premium.push((p.height, p.clone())),
        }
    }
    if premium.is_empty() || account.video_id != anonymous.video_id {
        return anonymous.clone();
    }

    let mut pictures: Vec<YoutubeStartPicture> = anonymous
        .pictures
        .iter()
        .map(|p| match premium.iter().find(|(h, _)| *h == p.height) {
            Some((_, better)) if !codec_preferred(&p.codec) || codec_preferred(&better.codec) => better.clone(),
            _ => p.clone(),
        })
        .chain(
            premium
                .iter()
                .filter(|(h, _)| anonymous.pictures.iter().all(|a| a.height != *h))
                .map(|(_, p)| p.clone()),
        )
        .collect();
    pictures.sort_by_key(|p| std::cmp::Reverse(p.height));

    // In the menu, each of the account's Premium pictures takes the place of its height and codec.
    let premium_choices: Vec<&YoutubeStartPicture> =
        account.choices.iter().filter(|p| p.premium && p.used_account == Some(true)).collect();
    let mut choices: Vec<YoutubeStartPicture> = anonymous
        .choices
        .iter()
        .filter(|c| {
            !premium_choices.iter().any(|p| p.height == c.height && codec_family(&p.codec) == codec_family(&c.codec))
        })
        .cloned()
        .chain(premium_choices.iter().map(|p| (*p).clone()))
        .collect();
    sort_choices(&mut choices);

    let chosen = pictures.iter().find(|p| p.premium && p.height == anonymous.height).cloned();
    let mut result = match chosen {
        Some(chosen) => anonymous.with_picture(&chosen),
        None => anonymous.clone(),
    };
    result.pictures = pictures;
    result.choices = choices;
    result
}

fn sort_choices(choices: &mut [YoutubeStartPicture]) {
    choices.sort_by(|a, b| b.height.cmp(&a.height).then(codec_order(&a.codec).cmp(&codec_order(&b.codec))));
}

fn stamp_session(mut media: YoutubeMedia) -> YoutubeMedia {
    let (account, audio, agent) = (media.used_account, media.audio_url.clone(), media.user_agent.clone());
    let stamp = |picture: &mut YoutubeStartPicture| {
        picture.used_account = Some(account);
        picture.audio_url = audio.clone();
        picture.user_agent = Some(agent.clone());
    };
    media.picture.iter_mut().for_each(stamp);
    media.start.iter_mut().for_each(stamp);
    media.pictures.iter_mut().for_each(stamp);
    media.choices.iter_mut().for_each(stamp);
    media
}

pub(crate) fn formats(maximum_height: i32, fixed_height: bool, hls_only: bool) -> String {
    formats_for(&normalize_codec(Some(&preferred_codec())), maximum_height, fixed_height, hls_only)
}

fn formats_for(preference: &str, maximum_height: i32, fixed_height: bool, hls_only: bool) -> String {
    let codec_filter =
        if preference == "vp9" { "[vcodec~='^(vp9|vp09)']".to_owned() } else { format!("[vcodec^={preference}]") };
    let one = |protocol: &str, height: &str, codec: &str| {
        format!(
            "bv*{height}{codec}[protocol={protocol}]+ba[protocol={protocol}]/b{height}{codec}[protocol={protocol}]"
        )
    };
    let both = |height: &str| {
        let mut text = String::new();
        if !preference.is_empty() {
            text += &one("m3u8_native", height, &codec_filter);
            text += "/";
            if !hls_only {
                text += &one("https", height, &codec_filter);
                text += "/";
            }
        }
        text += &one("m3u8_native", height, "");
        if !hls_only {
            text += "/";
            text += &one("https", height, "");
        }
        text
    };

    if maximum_height <= 0 {
        return both("");
    }
    let ceiling = format!("[height<={maximum_height}]");
    if !fixed_height {
        return both(&ceiling);
    }
    // Some uploads skip a rung (1080p then 480p). Fixed never chooses above the requested height; the
    // closest lower one remains a fallback instead of making the video unplayable.
    let exact = format!("[height={maximum_height}]");
    format!("{}/{}", both(&exact), both(&ceiling))
}

pub(crate) fn parse_playlist(playlist_id: &str, json: &str) -> Result<YoutubePlaylist, IptvError> {
    let root: Value = serde_json::from_str(json).map_err(|e| {
        IptvError::with_detail("YouTube did not return the playlist.", e.to_string()).caused_by(e)
    })?;
    let mut videos = Vec::new();
    for entry in array(&root, "entries") {
        // A private or deleted video comes without a length, and a live or upcoming one has none to schedule.
        let Some(id) = text(entry, "id").filter(|i| !i.is_empty()) else {
            continue;
        };
        let Some(duration) = entry.get("duration").and_then(Value::as_f64) else {
            continue;
        };
        if matches!(text(entry, "live_status"), Some("is_live" | "is_upcoming")) {
            continue;
        }
        let seconds = duration.round_ties_even() as i32;
        if seconds > 0 {
            videos.push(YoutubeVideo { id: id.into(), title: text(entry, "title").unwrap_or(id).into(), seconds });
        }
    }
    if videos.is_empty() {
        return Err(IptvError::new("The YouTube playlist has no video that can be played."));
    }

    let mut logo = String::new();
    for thumbnail in array(&root, "thumbnails") {
        if let Some(url) = text(thumbnail, "url").filter(|u| !u.is_empty()) {
            logo = url.into();
        }
    }
    Ok(YoutubePlaylist {
        id: playlist_id.into(),
        title: text(&root, "title").filter(|t| !t.is_empty()).unwrap_or(playlist_id).into(),
        channel: text(&root, "channel").or_else(|| text(&root, "uploader")).unwrap_or_default().into(),
        logo_url: logo,
        videos,
    })
}

pub(crate) fn parse_media(
    video_id: &str,
    json: &str,
    maximum_height: i32,
    hls_only: bool,
) -> Result<YoutubeMedia, IptvError> {
    let root: Value = serde_json::from_str(json)
        .map_err(|e| IptvError::with_detail(VIDEO_FAILURE, e.to_string()).caused_by(e))?;
    let seconds = root.get("duration").and_then(Value::as_f64).unwrap_or(0.0);

    let (mut video_url, mut audio_url, mut user_agent, mut audio_language, mut sound_protocol) =
        (None::<String>, None::<String>, None::<String>, None::<String>, None::<String>);
    let (mut picture_protocol, mut picture_codec) = (None::<String>, None::<String>);
    let (mut width, mut height) = (0, 0);
    let owned = |v: Option<&str>| v.map(str::to_owned);
    if let Some(requested) = root.get("requested_formats").and_then(Value::as_array) {
        for format in requested {
            let has_video = text(format, "vcodec").is_some_and(|v| v != "none");
            if has_video && video_url.is_none() {
                video_url = owned(text(format, "url"));
                width = number(format, "width");
                height = number(format, "height");
                if user_agent.is_none() {
                    user_agent = header_user_agent(format);
                }
                if sound_protocol.is_none() {
                    sound_protocol = owned(text(format, "protocol"));
                }
                picture_protocol = owned(text(format, "protocol"));
                picture_codec = owned(text(format, "vcodec"));
            } else if !has_video && audio_url.is_none() {
                audio_url = owned(text(format, "url"));
                audio_language = owned(text(format, "language"));
                if user_agent.is_none() {
                    user_agent = header_user_agent(format);
                }
                sound_protocol = owned(text(format, "protocol"));
            }
        }
    } else if let Some(single) = text(&root, "url").filter(|u| !u.is_empty()) {
        video_url = Some(single.into());
        width = number(&root, "width");
        height = number(&root, "height");
        user_agent = header_user_agent(&root);
        sound_protocol = owned(text(&root, "protocol"));
    }

    // Prefer seekable HLS at the same size, but the tallest HLS rung is not always the tallest picture: some older
    // uploads expose 144-480p as HLS and upscaled 720/1080p only as HTTPS. The HLS sound stays with that picture.
    if !hls_only && audio_url.is_some() {
        let higher = higher_https_picture_of(&root, height, maximum_height, picture_codec.as_deref());
        if let Some((higher, codec)) = higher {
            video_url = Some(higher.video_url);
            width = higher.width;
            height = higher.height;
            picture_protocol = Some("https".into());
            picture_codec = Some(codec);
        }
    }

    let Some(video_url) = video_url else {
        return Err(IptvError::with_detail(VIDEO_FAILURE, "no playable format"));
    };

    let mut media = YoutubeMedia::new(
        video_id,
        &video_url,
        audio_url.clone(),
        user_agent.as_deref().unwrap_or(refresher::DEFAULT_USER_AGENT),
        width,
        height,
        seconds,
        Utc::now(),
    );
    media.audio_tracks = audio_tracks_of(&root, sound_protocol.as_deref().unwrap_or("m3u8_native"));
    media.audio_language = audio_language.or_else(|| owned(text(&root, "language")));
    media.subtitles = subtitles_of(&root);
    media.picture = match root.get("formats").and_then(Value::as_array) {
        Some(all) => all.iter().find(|f| text(f, "url") == Some(video_url.as_str())).map(picture_of),
        None => Some(picture_of(&root)),
    };
    if let (Some(_), Some(protocol)) = (&audio_url, &picture_protocol) {
        media.start = start_picture_of(&root, protocol, picture_codec.as_deref(), height);
        media.pictures = pictures_of(
            &root,
            protocol,
            picture_codec.as_deref(),
            &YoutubeStartPicture::new(&video_url, width, height),
        );
        media.choices = choices_of(&root, protocol, &video_url);
    }
    Ok(media)
}

/// A picture higher than the selected HLS rung that YouTube exposes only as a whole HTTPS file. Highest
/// resolution wins; at the same resolution the richer stream wins.
fn higher_https_picture_of(
    root: &Value,
    selected_height: i32,
    maximum_height: i32,
    selected_codec: Option<&str>,
) -> Option<(YoutubeStartPicture, String)> {
    let mut best: Option<(YoutubeStartPicture, String, f64)> = None;
    for format in root.get("formats").and_then(Value::as_array)? {
        let height = number(format, "height");
        if height < selected_height
            || height == selected_height && !is_premium(format)
            || maximum_height > 0 && height > maximum_height
            || text(format, "protocol") != Some("https")
        {
            continue;
        }
        let Some(codec) = text(format, "vcodec").filter(|c| !c.is_empty() && *c != "none") else {
            continue;
        };
        if text(format, "acodec").is_some_and(|a| a != "none") || !text(format, "url").is_some_and(|u| !u.is_empty())
        {
            continue;
        }

        let rate = rate(format) + if is_premium(format) { 1_000_000.0 } else { 0.0 };
        if selected_codec.is_some_and(|s| codec_preferred(s) && !codec_preferred(codec)) {
            continue;
        }
        let preferred = codec_preferred(codec);
        if let Some((picture, known_codec, known_rate)) = &best {
            let known_preferred = codec_preferred(known_codec);
            if known_preferred && !preferred
                || known_preferred == preferred
                    && (picture.height > height || picture.height == height && *known_rate >= rate)
            {
                continue;
            }
        }
        best = Some((picture_of(format), codec.to_owned(), rate));
    }
    best.map(|(picture, codec, _)| (picture, codec))
}

/// The codec family a menu shows: "av01", "vp9" (spelled vp09 in HLS), "avc1", or the codec's first letters.
pub fn codec_family(codec: &str) -> String {
    let lower = codec.to_lowercase();
    if lower.starts_with("av01") {
        "av01".into()
    } else if lower.starts_with("vp9") || lower.starts_with("vp09") {
        "vp9".into()
    } else if lower.starts_with("avc") {
        "avc1".into()
    } else {
        lower.chars().take(4).collect()
    }
}

fn codec_order(codec: &str) -> i32 {
    match codec_family(codec).as_str() {
        "av01" => 0,
        "vp9" => 1,
        "avc1" => 2,
        _ => 3,
    }
}

fn soundless_video(format: &Value) -> Option<(&str, &str)> {
    let vcodec = text(format, "vcodec").filter(|v| *v != "none")?;
    if text(format, "acodec").is_some_and(|a| a != "none") {
        return None;
    }
    let url = text(format, "url").filter(|u| !u.is_empty())?;
    Some((vcodec, url))
}

/// One soundless picture for each height and codec: Premium first, then the transport of the one playing
/// (HLS seeks by segment), then the richest. The one yt-dlp chose stands for its height and codec.
pub(crate) fn choices_of(root: &Value, protocol: &str, chosen_url: &str) -> Vec<YoutubeStartPicture> {
    let Some(formats) = root.get("formats").and_then(Value::as_array) else {
        return Vec::new();
    };
    let mut best: Vec<((i32, String), YoutubeStartPicture, f64)> = Vec::new();
    for format in formats {
        let height = number(format, "height");
        let Some((vcodec, url)) = soundless_video(format).filter(|(v, _)| !v.is_empty()) else {
            continue;
        };
        if !matches!(text(format, "protocol"), Some("https" | "m3u8_native")) || height <= 0 {
            continue;
        }
        let rank = if url == chosen_url {
            f64::MAX
        } else {
            (if is_premium(format) { 1e9 } else { 0.0 })
                + (if text(format, "protocol") == Some(protocol) { 1e7 } else { 0.0 })
                + rate(format)
        };
        let key = (height, codec_family(vcodec));
        match best.iter_mut().find(|(k, _, _)| *k == key) {
            Some((_, _, known)) if *known >= rank => {}
            Some(entry) => {
                entry.1 = picture_of(format);
                entry.2 = rank;
            }
            None => best.push((key, picture_of(format), rank)),
        }
    }
    let mut pictures: Vec<YoutubeStartPicture> = best.into_iter().map(|(_, p, _)| p).collect();
    sort_choices(&mut pictures);
    pictures
}

/// The pictures a video can switch between: one soundless picture per height, including HTTPS-only upscaled
/// formats while automatic playback uses HLS. The selected transport and codec win at the same height.
pub(crate) fn pictures_of(
    root: &Value,
    protocol: &str,
    codec: Option<&str>,
    chosen: &YoutubeStartPicture,
) -> Vec<YoutubeStartPicture> {
    let family = family_of(codec);
    let all: &[Value] = root.get("formats").and_then(Value::as_array).map(Vec::as_slice).unwrap_or_default();
    struct Best {
        height: i32,
        picture: YoutubeStartPicture,
        same_protocol: bool,
        same_codec: bool,
        rate: f64,
    }
    let mut best: Vec<Best> = Vec::new();
    for format in all {
        let height = number(format, "height");
        let Some((vcodec, _)) = soundless_video(format) else {
            continue;
        };
        if !matches!(text(format, "protocol"), Some("https" | "m3u8_native")) || height <= 0 {
            continue;
        }
        let same_protocol = text(format, "protocol") == Some(protocol);
        let same_codec = !family.is_empty() && starts_with_ignore_case(vcodec, &family);
        let rate = rate(format) + if is_premium(format) { 1_000_000.0 } else { 0.0 };
        let entry = Best { height, picture: picture_of(format), same_protocol, same_codec, rate };
        match best.iter_mut().find(|b| b.height == height) {
            Some(known) => {
                let (kp, vp) = (codec_preferred(&known.picture.codec), codec_preferred(vcodec));
                let keep = kp && !vp
                    || kp == vp
                        && (known.same_protocol && !same_protocol
                            || known.same_protocol == same_protocol
                                && (known.same_codec && !same_codec
                                    || known.same_codec == same_codec && known.rate >= rate));
                if !keep {
                    *known = entry;
                }
            }
            None => best.push(entry),
        }
    }

    // The one yt-dlp chose stands for its height.
    if chosen.height > 0 {
        let selected = all
            .iter()
            .find(|f| text(f, "url") == Some(chosen.video_url.as_str()))
            .map(picture_of)
            .unwrap_or_else(|| chosen.clone());
        let entry =
            Best { height: chosen.height, picture: selected, same_protocol: true, same_codec: true, rate: f64::MAX };
        match best.iter_mut().find(|b| b.height == chosen.height) {
            Some(known) => *known = entry,
            None => best.push(entry),
        }
    }

    let mut pictures: Vec<YoutubeStartPicture> = best.into_iter().map(|b| b.picture).collect();
    pictures.sort_by_key(|p| std::cmp::Reverse(p.height));
    pictures
}

/// The soundless picture to open a video with: same transport as the chosen one (so it seeks the same way),
/// tallest up to `START_HEIGHT`, same codec where possible. None where it would be no smaller.
pub(crate) fn start_picture_of(
    root: &Value,
    protocol: &str,
    codec: Option<&str>,
    height: i32,
) -> Option<YoutubeStartPicture> {
    if height <= START_HEIGHT {
        return None;
    }
    let formats = root.get("formats").and_then(Value::as_array)?;
    let family = family_of(codec);
    let mut best: Option<(YoutubeStartPicture, bool)> = None;
    for format in formats {
        let format_height = number(format, "height");
        let Some((vcodec, _)) = soundless_video(format) else {
            continue;
        };
        if text(format, "protocol") != Some(protocol) || format_height <= 0 || format_height > START_HEIGHT {
            continue;
        }
        let same_codec = !family.is_empty() && starts_with_ignore_case(vcodec, &family);
        if let Some((picture, known_same)) = &best {
            if picture.height > format_height || picture.height == format_height && (*known_same || !same_codec) {
                continue;
            }
        }
        best = Some((picture_of(format), same_codec));
    }
    best.map(|(picture, _)| picture)
}

fn family_of(codec: Option<&str>) -> String {
    match codec {
        Some(c) if c.chars().count() >= 4 => c.chars().take(4).collect(),
        _ => String::new(),
    }
}

fn starts_with_ignore_case(text: &str, prefix: &str) -> bool {
    text.to_lowercase().starts_with(&prefix.to_lowercase())
}

/// A video's dubbed sounds: the richest sound-only format per named language, on the same transport as the
/// picture's own sound (a whole-file sound beside an HLS picture froze it). Empty for one language.
pub(crate) fn audio_tracks_of(root: &Value, protocol: &str) -> Vec<YoutubeAudioTrack> {
    let Some(formats) = root.get("formats").and_then(Value::as_array) else {
        return Vec::new();
    };
    let mut best: Vec<(String, f64, YoutubeAudioTrack)> = Vec::new();
    for format in formats {
        // HLS sounds name no codec at all; only a picture, or "no sound", rules one out.
        if text(format, "vcodec") != Some("none") || text(format, "acodec") == Some("none") {
            continue;
        }
        let Some(language) = text(format, "language").filter(|l| !l.is_empty()) else {
            continue;
        };
        let Some(url) = text(format, "url").filter(|u| !u.is_empty()) else {
            continue;
        };
        if text(format, "protocol") != Some(protocol) {
            continue;
        }
        let rate = rate(format);
        let known = best.iter().position(|(l, _, _)| l.eq_ignore_ascii_case(language));
        if known.is_some_and(|i| best[i].1 >= rate) {
            continue;
        }

        // "Turkish, low", "Türkçe - dubbed", "English (US) original (default), medium": the language is
        // before the comma or the dash.
        let note = text(format, "format_note").unwrap_or(language);
        let mut name = note.split(',').next().unwrap_or_default().split(" - ").next().unwrap_or_default().to_owned();
        let original = note.to_lowercase().contains("original")
            || format.get("language_preference").and_then(Value::as_i64).is_some_and(|p| p > 0);
        for word in ["(default)", "original", "dubbed"] {
            name = replace_ignore_case(&name, word, "");
        }
        let track = YoutubeAudioTrack {
            language: language.into(),
            name: language_named(name.trim(), language),
            url: url.into(),
            original,
        };
        match known {
            Some(i) => best[i] = (best[i].0.clone(), rate, track),
            None => best.push((language.into(), rate, track)),
        }
    }

    if best.len() < 2 {
        return Vec::new();
    }
    let mut tracks: Vec<YoutubeAudioTrack> = best.into_iter().map(|(_, _, t)| t).collect();
    tracks.sort_by(|a, b| b.original.cmp(&a.original).then_with(|| culture_cmp(&a.name, &b.name)));
    tracks
}

fn replace_ignore_case(text: &str, word: &str, with: &str) -> String {
    let lower = text.to_lowercase();
    let word_lower = word.to_lowercase();
    if lower.len() != text.len() {
        return text.replace(word, with);
    }
    let mut out = String::new();
    let mut at = 0;
    while let Some(found) = lower[at..].find(&word_lower) {
        out.push_str(&text[at..at + found]);
        out.push_str(with);
        at += found + word.len();
    }
    out.push_str(&text[at..]);
    out
}

/// Names compared as a reader would sort them: case set aside first.
fn culture_cmp(a: &str, b: &str) -> std::cmp::Ordering {
    a.to_lowercase().cmp(&b.to_lowercase()).then_with(|| a.cmp(b))
}

/// A sound's language as YouTube names it; where it gives only the code, the language's own name.
fn language_named(name: &str, code: &str) -> String {
    if !name.is_empty() && !name.eq_ignore_ascii_case(code) {
        return name.to_owned();
    }
    let lower = code.to_lowercase();
    let native = native_language_name(&lower).or_else(|| native_language_name(lower.split('-').next()?));
    match native {
        Some(native) => {
            let mut chars = native.chars();
            chars.next().map(|first| first.to_uppercase().chain(chars).collect()).unwrap_or_else(|| code.to_owned())
        }
        None => code.to_owned(),
    }
}

fn native_language_name(code: &str) -> Option<&'static str> {
    Some(match code {
        "af" => "Afrikaans",
        "am" => "አማርኛ",
        "ar" => "العربية",
        "az" => "azərbaycan",
        "be" => "беларуская",
        "bg" => "български",
        "bn" => "বাংলা",
        "bs" => "bosanski",
        "ca" => "català",
        "cs" => "čeština",
        "cy" => "Cymraeg",
        "da" => "dansk",
        "de" => "Deutsch",
        "el" => "Ελληνικά",
        "en" => "English",
        "es" => "español",
        "et" => "eesti",
        "eu" => "euskara",
        "fa" => "فارسی",
        "fi" => "suomi",
        "fil" => "Filipino",
        "fr" => "français",
        "ga" => "Gaeilge",
        "gl" => "galego",
        "gu" => "ગુજરાતી",
        "he" | "iw" => "עברית",
        "hi" => "हिन्दी",
        "hr" => "hrvatski",
        "hu" => "magyar",
        "hy" => "հայերեն",
        "id" => "Indonesia",
        "is" => "íslenska",
        "it" => "italiano",
        "ja" => "日本語",
        "ka" => "ქართული",
        "kk" => "қазақ тілі",
        "km" => "ខ្មែរ",
        "kn" => "ಕನ್ನಡ",
        "ko" => "한국어",
        "ky" => "кыргызча",
        "lo" => "ລາວ",
        "lt" => "lietuvių",
        "lv" => "latviešu",
        "mk" => "македонски",
        "ml" => "മലയാളം",
        "mn" => "монгол",
        "mr" => "मराठी",
        "ms" => "Melayu",
        "my" => "မြန်မာ",
        "nb" | "no" => "norsk bokmål",
        "ne" => "नेपाली",
        "nl" => "Nederlands",
        "pa" => "ਪੰਜਾਬੀ",
        "pl" => "polski",
        "pt" => "português",
        "ro" => "română",
        "ru" => "русский",
        "si" => "සිංහල",
        "sk" => "slovenčina",
        "sl" => "slovenščina",
        "sq" => "shqip",
        "sr" => "српски",
        "sv" => "svenska",
        "sw" => "Kiswahili",
        "ta" => "தமிழ்",
        "te" => "తెలుగు",
        "th" => "ไทย",
        "tr" => "Türkçe",
        "uk" => "українська",
        "ur" => "اردو",
        "uz" => "o‘zbek",
        "vi" => "Tiếng Việt",
        "zh" => "中文",
        "zh-hans" | "zh-cn" => "中文（简体）",
        "zh-hant" | "zh-tw" => "中文（繁體）",
        "zu" => "isiZulu",
        _ => return None,
    })
}

fn codec_preferred(codec: &str) -> bool {
    let preferred = normalize_codec(Some(&preferred_codec()));
    !preferred.is_empty()
        && (starts_with_ignore_case(codec, &preferred) || preferred == "vp9" && starts_with_ignore_case(codec, "vp09"))
}

fn is_premium(format: &Value) -> bool {
    text(format, "format_note").is_some_and(|n| n.to_lowercase().contains("premium"))
}

fn picture_of(format: &Value) -> YoutubeStartPicture {
    let bitrate = match format.get("vbr").and_then(Value::as_f64) {
        Some(vbr) => vbr,
        None if text(format, "acodec") == Some("none") => format.get("tbr").and_then(Value::as_f64).unwrap_or(0.0),
        None => 0.0,
    };
    YoutubeStartPicture {
        video_url: text(format, "url").unwrap_or_default().into(),
        width: number(format, "width"),
        height: number(format, "height"),
        codec: text(format, "vcodec").unwrap_or_default().into(),
        format_id: text(format, "format_id").unwrap_or_default().into(),
        bitrate_kbps: bitrate,
        premium: is_premium(format),
        ..Default::default()
    }
}

/// How rich a stream is: its bitrate where it says, otherwise its format number, which for YouTube's HLS
/// sounds rises with quality (233, 234).
fn rate(format: &Value) -> f64 {
    for name in ["abr", "tbr"] {
        if let Some(value) = format.get(name).and_then(Value::as_f64) {
            return value;
        }
    }
    text(format, "format_id")
        .and_then(|id| id.split('-').next())
        .and_then(|first| first.trim().parse::<i32>().ok())
        .map(|n| n as f64 / 1000.0)
        .unwrap_or(0.0)
}

/// A video's subtitles: every language uploaded with it, and YouTube's own captions of the language it was
/// made in. The captions translated into every other language are left out; they are well over a hundred.
pub(crate) fn subtitles_of(root: &Value) -> Vec<YoutubeSubtitleTrack> {
    let mut tracks = Vec::new();
    if let Some(uploaded) = root.get("subtitles").and_then(Value::as_object) {
        for (language, entries) in uploaded {
            if language == "live_chat" {
                continue;
            }
            if let Some((url, name)) = web_vtt(entries) {
                tracks.push(YoutubeSubtitleTrack {
                    language: language.clone(),
                    name: name.unwrap_or(language).into(),
                    url: url.into(),
                    automatic: false,
                });
            }
        }
    }
    if let Some(automatic) = root.get("automatic_captions").and_then(Value::as_object) {
        for (language, entries) in automatic {
            let Some(code) = language.strip_suffix("-orig") else {
                continue;
            };
            if let Some((url, name)) = web_vtt(entries) {
                tracks.push(YoutubeSubtitleTrack {
                    language: code.into(),
                    name: name.unwrap_or(code).replace(" (Original)", ""),
                    url: url.into(),
                    automatic: true,
                });
            }
        }
    }
    tracks.sort_by(|a, b| a.automatic.cmp(&b.automatic).then_with(|| culture_cmp(&a.name, &b.name)));
    tracks
}

fn web_vtt(entries: &Value) -> Option<(&str, Option<&str>)> {
    entries
        .as_array()?
        .iter()
        .find_map(|entry| {
            let url = text(entry, "url").filter(|u| !u.is_empty())?;
            (text(entry, "ext") == Some("vtt")).then(|| (url, text(entry, "name")))
        })
}

// --- yt-dlp ---

/// The account is used only where YouTube requires it: signed in, yt-dlp gets no HLS or upscaled rungs, only
/// whole files that get refused (403). So videos are asked for anonymously first, and with the account only
/// for a bot check, an age limit or members-only content.
fn run(arguments: &[String], timeout: Duration, failure: &str, cancel: &AtomicBool) -> Result<String> {
    Ok(run_with_session(arguments, timeout, failure, cancel)?.0)
}

fn run_with_session(
    arguments: &[String],
    timeout: Duration,
    failure: &str,
    cancel: &AtomicBool,
) -> Result<(String, bool)> {
    request_session(!authentication_arguments().is_empty(), |account| {
        run_once(arguments, timeout, failure, cancel, None, account)
    })
}

pub(crate) fn request_session(
    account: bool,
    mut request: impl FnMut(bool) -> Result<String>,
) -> Result<(String, bool)> {
    if !account {
        return Ok((request(false)?, false));
    }
    if tick() >= ACCOUNT_FIRST_UNTIL.load(Ordering::SeqCst) {
        match request(false) {
            Ok(json) => return Ok((json, false)),
            Err(e) => {
                let Some(known) = e.downcast_ref::<IptvError>().filter(|k| wants_account(k)) else {
                    return Err(e);
                };
                if known.message.starts_with("YouTube is limiting") {
                    ACCOUNT_FIRST_UNTIL.store(tick() + 30 * 60_000, Ordering::SeqCst);
                }
            }
        }
    }
    Ok((request(true)?, true))
}

/// YouTube will not give this without a sign-in.
pub(crate) fn wants_account(error: &IptvError) -> bool {
    let inner = error.source.as_ref().map(|e| e.to_string()).unwrap_or_default();
    let said = format!("{} {} {}", error.message, error.detail, inner).to_lowercase();
    error.message.starts_with("YouTube is limiting")
        || ["sign in", "members", "age-restricted", "inappropriate", "private video", "login"]
            .iter()
            .any(|word| said.contains(word))
}

fn temporary_cookies_path() -> PathBuf {
    use std::collections::hash_map::RandomState;
    use std::hash::{BuildHasher, Hasher};
    let mut hasher = RandomState::new().build_hasher();
    hasher.write_u128(Utc::now().timestamp_nanos_opt().unwrap_or_default() as u128);
    let high = hasher.finish();
    hasher.write_u32(std::process::id());
    let low = hasher.finish();
    std::env::temp_dir().join(format!("alptra-yt-cookies-{high:016x}{low:016x}.txt"))
}

fn run_once(
    arguments: &[String],
    timeout: Duration,
    failure: &str,
    cancel: &AtomicBool,
    also_stop: Option<&AtomicBool>,
    use_account: bool,
) -> Result<String> {
    let tool = find_tool().ok_or_else(|| IptvError::new("yt-dlp was not found."))?;
    let mut command = hidden_command(&tool);
    // A JavaScript runtime is enabled only where one is found: deno is yt-dlp's default, node is common.
    command.args(["--ignore-config", "--no-warnings", "--encoding", "utf-8", "--js-runtimes", "node"]);

    let mut cookies_copy: Option<PathBuf> = None;
    let cookie_source = if use_account { cookies_file() } else { robot_check_cookies_file() };
    if let Some(passed) = cookie_source.filter(|p| !p.as_os_str().is_empty() && p.is_file()) {
        // A copy of its own: yt-dlp writes its cookies back as it ends, and two at once would overwrite each other.
        let copy = temporary_cookies_path();
        match std::fs::copy(&passed, &copy) {
            Ok(_) => {
                command.arg("--cookies").arg(&copy);
                cookies_copy = Some(copy);
            }
            Err(e) if use_account => {
                return Err(IptvError::with_detail(failure, "The saved session could not be read.").caused_by(e).into());
            }
            Err(_) => {}
        }
    }
    // Tokens for the streams, as YouTube's own player has.
    command.args(pot_provider::yt_dlp_arguments());
    command.args(arguments);

    let stops: Vec<&AtomicBool> = std::iter::once(cancel).chain(also_stop).collect();
    let waited = run_captured(&mut command, timeout, &stops);
    if let Some(copy) = &cookies_copy {
        let _ = std::fs::remove_file(copy);
    }
    let waited =
        waited.map_err(|e| IptvError::with_detail("yt-dlp could not be started.", e.to_string()).caused_by(e))?;

    match waited {
        Waited::Cancelled if cancel.load(Ordering::SeqCst) => Err(Cancelled.into()),
        Waited::Cancelled | Waited::TimedOut => {
            Err(IptvError::with_detail(failure, "yt-dlp did not answer in time").into())
        }
        Waited::Exited { code, stdout, stderr } => {
            if code == 0 && !stdout.is_empty() {
                return Ok(stdout);
            }
            let detail = stderr
                .split('\n')
                .map(str::trim)
                .filter(|l| !l.is_empty())
                .rfind(|l| l.starts_with("ERROR:"))
                .map(clean_error)
                .unwrap_or_else(|| format!("exit code {code}"));
            // Too many requests from one address, and YouTube asks it to prove it is a person. yt-dlp's own
            // advice is for its command line; it is kept for the log only.
            if detail.to_lowercase().contains("not a bot") || stderr.contains("HTTP Error 429") {
                let message = if use_account {
                    "YouTube did not accept the saved sign-in. Update it in IPTV settings."
                } else {
                    "YouTube is limiting requests from this connection. Sign in to YouTube in IPTV settings."
                };
                return Err(IptvError::new(message).caused_by(anyhow::anyhow!(detail)).into());
            }
            Err(IptvError::with_detail(failure, detail).into())
        }
    }
}

pub(crate) fn authentication_arguments() -> Vec<String> {
    if authentication().trim().to_lowercase() == COOKIES_FILE_AUTHENTICATION {
        if let Some(file) = cookies_file().filter(|f| !f.as_os_str().is_empty() && f.is_file()) {
            return vec!["--cookies".into(), file.to_string_lossy().into_owned()];
        }
    }
    Vec::new()
}

/// Whether one Netscape cookie-file line belongs to YouTube's sign-in.
pub fn is_youtube_cookie_line(line: &str) -> bool {
    let fields: Vec<&str> = line.split('\t').collect();
    if fields.len() != 7 {
        return false;
    }
    let mut domain = fields[0];
    domain = domain.strip_prefix("#HttpOnly_").unwrap_or(domain);
    let domain = domain.trim_start_matches('.').to_lowercase();
    ["youtube.com", "google.com", "googlevideo.com"]
        .iter()
        .any(|site| domain == *site || domain.ends_with(&format!(".{site}")))
}

/// "ERROR: [youtube] abc: Video unavailable. This video is private" -> "Video unavailable. This video is private".
pub(crate) fn clean_error(line: &str) -> String {
    let mut text = line.get("ERROR:".len()..).unwrap_or_default().trim();
    if text.starts_with('[') {
        if let Some(close) = text.find(']').filter(|&c| c > 0) {
            if let Some(colon) = text[close..].find(": ").map(|c| c + close).filter(|&c| c > 0) {
                text = &text[colon + 2..];
            }
        }
    }
    let chars: Vec<char> = text.chars().collect();
    if chars.len() > 200 {
        chars[..200].iter().collect()
    } else {
        text.to_owned()
    }
}

pub fn find_tool() -> Option<PathBuf> {
    use super::yt_dlp::TOOL;
    if let Some(folder) = tool_directory().filter(|f| !f.as_os_str().is_empty()) {
        let tool = folder.join(TOOL);
        if tool.is_file() {
            return Some(tool);
        }
    }
    let path = std::env::var_os("PATH").unwrap_or_default();
    std::env::split_paths(&path)
        .filter(|d| !d.as_os_str().is_empty())
        .map(|d| d.join(TOOL))
        .find(|candidate| candidate.is_file())
}

fn header_user_agent(format: &Value) -> Option<String> {
    format.get("http_headers").and_then(|h| text(h, "User-Agent")).map(str::to_owned)
}

fn text<'a>(item: &'a Value, name: &str) -> Option<&'a str> {
    item.get(name)?.as_str()
}

fn number(item: &Value, name: &str) -> i32 {
    item.get(name).and_then(Value::as_f64).map(|v| v as i32).unwrap_or(0)
}

fn array<'a>(item: &'a Value, name: &str) -> &'a [Value] {
    item.get(name).and_then(Value::as_array).map(Vec::as_slice).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_addresses_and_links() {
        assert_eq!(stream_playlist(&stream_address("PLabcdefghij")), Some("PLabcdefghij".into()));
        assert_eq!(stream_playlist("youtube://playlist/RDabcdefghij"), None);
        assert_eq!(live_channel("youtube://channel/%40someone/"), Some("@someone".into()));
        assert_eq!(live_channel("youtube://channel/xy"), None);
        assert_eq!(
            playlist_id_from_input("youtube.com/watch?v=x&list=PL_0123456789-x"),
            Some("PL_0123456789-x".into())
        );
        assert_eq!(playlist_id_from_input("https://music.youtube.com/playlist?list=WL"), None);
        assert_eq!(playlist_id_from_input("https://example.com/playlist?list=PL0123456789"), None);
        assert_eq!(live_channel_from_input("@Some.One"), Some("@Some.One".into()));
        assert_eq!(live_channel_from_input("https://www.youtube.com/@abc/"), Some("@abc".into()));
        assert_eq!(live_channel_from_input("youtube.com/channel/UC123456"), Some("UC123456".into()));
        assert_eq!(live_channel_from_input("youtube.com/c/abc"), None);
        assert_eq!(playlist_address("a b@"), "https://www.youtube.com/playlist?list=a%20b%40");
        assert_eq!(unescape_data("%40a%2"), "@a%2");
    }

    #[test]
    fn builds_format_selectors() {
        assert_eq!(
            formats_for("", 0, false, true),
            "bv*[protocol=m3u8_native]+ba[protocol=m3u8_native]/b[protocol=m3u8_native]"
        );
        let fixed = formats_for("vp9", 720, true, false);
        assert!(fixed.starts_with(
            "bv*[height=720][vcodec~='^(vp9|vp09)'][protocol=m3u8_native]+ba[protocol=m3u8_native]/"
        ));
        assert!(fixed.contains("/bv*[height<=720][vcodec~='^(vp9|vp09)'][protocol=m3u8_native]"));
        assert!(fixed.ends_with("/b[height<=720][protocol=https]"));
        assert!(formats_for("avc1", 1080, false, false).starts_with("bv*[height<=1080][vcodec^=avc1]"));
    }

    #[test]
    fn cleans_errors_and_cookie_lines() {
        assert_eq!(clean_error("ERROR: [youtube] abc: Video unavailable. Private"), "Video unavailable. Private");
        assert_eq!(clean_error("ERROR: plain"), "plain");
        assert!(is_youtube_cookie_line("#HttpOnly_.youtube.com\tTRUE\t/\tTRUE\t0\tSID\tx"));
        assert!(is_youtube_cookie_line(".accounts.google.com\tTRUE\t/\tTRUE\t0\tSID\tx"));
        assert!(!is_youtube_cookie_line(".notyoutube.com\tTRUE\t/\tTRUE\t0\tSID\tx"));
        assert!(!is_youtube_cookie_line("youtube.com\tTRUE"));
    }

    #[test]
    fn parses_a_playlist() {
        let json = r#"{"title":"","channel":null,"uploader":"Up","thumbnails":[{"url":"a"},{"url":"b"}],
            "entries":[{"id":"v1","title":"One","duration":2.5},{"id":"v2","duration":null},
            {"id":"v3","duration":30,"live_status":"is_upcoming"},{"id":"v4","duration":3.5}]}"#;
        let playlist = parse_playlist("PLx", json).unwrap();
        assert_eq!(playlist.title, "PLx");
        assert_eq!(playlist.channel, "Up");
        assert_eq!(playlist.logo_url, "b");
        assert_eq!(playlist.videos.len(), 2);
        assert_eq!(playlist.videos[0].seconds, 2);
        assert_eq!(playlist.videos[1].title, "v4");
        assert_eq!(playlist.videos[1].seconds, 4);
        assert_eq!(playlist.total_seconds(), 6);
        assert!(parse_playlist("x", r#"{"entries":[]}"#).is_err());
        assert_eq!(parse_playlist("x", "{").unwrap_err().message, "YouTube did not return the playlist.");
    }

    #[test]
    fn parses_a_live_channel() {
        let json = r#"{"live_status":"is_live","id":"vid","uploader":"Name","title":"Now",
            "thumbnails":[{"url":"x.jpg"},{"url":"y.webp"}],"release_timestamp":1700000000}"#;
        let channel = parse_live_channel("@h", json).unwrap();
        assert_eq!(channel.video_id.as_deref(), Some("vid"));
        assert_eq!(channel.name, "Name");
        assert_eq!(channel.logo_url, "x.jpg");
        assert_eq!(channel.started_utc.unwrap().timestamp(), 1_700_000_000);
    }

    fn media_json() -> String {
        r#"{"duration":100.5,"language":"en",
          "requested_formats":[
            {"vcodec":"avc1.4d401f","url":"hls480","width":854,"height":480,"protocol":"m3u8_native",
             "http_headers":{"User-Agent":"UA"}},
            {"vcodec":"none","acodec":"mp4a","url":"aud","language":"en","protocol":"m3u8_native"}],
          "formats":[
            {"format_id":"230","vcodec":"avc1.4d401e","url":"hls360","width":640,"height":360,"protocol":"m3u8_native","tbr":700},
            {"format_id":"231","vcodec":"avc1.4d401f","url":"hls480","width":854,"height":480,"protocol":"m3u8_native","tbr":1200},
            {"format_id":"398-sr","vcodec":"av01.0.05M.08","acodec":"none","url":"https720","width":1280,"height":720,"protocol":"https","vbr":900},
            {"format_id":"233","vcodec":"none","acodec":"mp4a","url":"a-en","language":"en","protocol":"m3u8_native","format_note":"English original (default)"},
            {"format_id":"234","vcodec":"none","acodec":"mp4a","url":"a-tr","language":"tr","protocol":"m3u8_native","format_note":"tr"},
            {"format_id":"18","vcodec":"avc1","acodec":"mp4a","url":"muxed","height":360,"protocol":"https"}],
          "subtitles":{"live_chat":[{"ext":"json","url":"c"}],"de":[{"ext":"srv3","url":"s"},{"ext":"vtt","url":"de.vtt","name":"Deutsch"}]},
          "automatic_captions":{"en-orig":[{"ext":"vtt","url":"en.vtt","name":"English (Original)"}],"fr":[{"ext":"vtt","url":"fr"}]}}"#
            .into()
    }

    #[test]
    fn parses_media_and_takes_a_higher_file_picture() {
        let media = parse_media("vid", &media_json(), 0, false).unwrap();
        assert_eq!(media.video_url, "https720");
        assert_eq!((media.width, media.height), (1280, 720));
        assert_eq!(media.audio_url.as_deref(), Some("aud"));
        assert_eq!(media.user_agent, "UA");
        assert_eq!(media.audio_language.as_deref(), Some("en"));
        assert_eq!(media.picture.as_ref().unwrap().format_id, "398-sr");
        assert!(media.start.is_none());
        let heights: Vec<i32> = media.pictures.iter().map(|p| p.height).collect();
        assert_eq!(heights, vec![720, 480, 360]);
        assert_eq!(media.choices.len(), 3);
        assert_eq!(media.audio_tracks.len(), 2);
        assert_eq!(media.audio_tracks[0].language, "en");
        assert!(media.audio_tracks[0].original);
        assert_eq!(media.audio_tracks[0].name, "English");
        assert_eq!(media.audio_tracks[1].name, "Türkçe");
        assert_eq!(media.subtitles.len(), 2);
        assert_eq!(media.subtitles[0].url, "de.vtt");
        assert_eq!(media.subtitles[1].name, "English");
        assert!(media.subtitles[1].automatic);

        let hls = parse_media("vid", &media_json(), 0, true).unwrap();
        assert_eq!(hls.video_url, "hls480");
        assert_eq!(hls.start.as_ref().unwrap().video_url, "hls360");
        assert_eq!(hls.pictures.first().unwrap().height, 720);
        assert!(parse_media("vid", "{}", 0, false).unwrap_err().detail.contains("no playable format"));
    }

    #[test]
    fn premium_pictures_take_their_heights_place() {
        let mut anonymous = YoutubeMedia::new("v", "p1080", Some("a".into()), "UA", 1920, 1080, 1.0, Utc::now());
        anonymous.pictures = vec![
            YoutubeStartPicture { codec: "avc1".into(), ..YoutubeStartPicture::new("p1080", 1920, 1080) },
            YoutubeStartPicture { codec: "avc1".into(), ..YoutubeStartPicture::new("p720", 1280, 720) },
        ];
        anonymous.choices = anonymous.pictures.clone();
        let mut account = YoutubeMedia::new("v", "x", Some("b".into()), "UA2", 1920, 1080, 1.0, Utc::now());
        let premium = YoutubeStartPicture {
            codec: "vp9".into(),
            premium: true,
            bitrate_kbps: 5000.0,
            ..YoutubeStartPicture::new("prem", 1920, 1080)
        };
        account.pictures = vec![premium.clone()];
        account.choices = vec![premium];
        let merged = with_premium(&anonymous, account, 0);
        assert_eq!(merged.video_url, "prem");
        assert!(merged.used_account);
        assert_eq!(merged.audio_url.as_deref(), Some("b"));
        assert_eq!(merged.pictures[0].video_url, "prem");
        assert_eq!(merged.pictures[1].video_url, "p720");
        assert_eq!(merged.choices.len(), 3);
        assert_eq!(merged.choices[0].codec, "vp9");
    }

    #[test]
    fn asks_with_the_account_only_when_needed() {
        let refused = || -> Result<String> {
            Err(IptvError::with_detail("x", "Sign in to confirm your age").into())
        };
        let mut asked = Vec::new();
        let answer = request_session(true, |account| {
            asked.push(account);
            if account { Ok("ok".into()) } else { refused() }
        })
        .unwrap();
        assert_eq!(answer, ("ok".to_owned(), true));
        assert_eq!(asked, vec![false, true]);

        let failed = request_session(true, |_| Err(IptvError::with_detail("x", "Video unavailable").into()));
        assert!(failed.is_err());
        assert!(wants_account(&IptvError::new("YouTube is limiting requests")));
        assert!(!wants_account(&IptvError::with_detail("x", "Video unavailable")));
    }
}
