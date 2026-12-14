//! Resolves the public channel data and browser playback token Twitch gives its own web player.
//! The short-lived HLS address is never stored.

use std::hash::{BuildHasher, RandomState};
use std::sync::LazyLock;
use std::time::Duration;

use chrono::{DateTime, Utc};
use serde_json::{json, Value};

use super::ivs_llhls::{IvsLowLatencyHlsStream, IvsOptions, LogFn, QualitiesFn, QualityFn};
use super::models::IptvError;
use super::platform_playlist::PlatformKind;
use super::refresher::{
    escape_data_string, io_error, parse_date_time, transport_error, unescape_data_string, DEFAULT_USER_AGENT,
};

/// A public Twitch channel and the current address of its live stream, if it is live.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TwitchChannel {
    pub login: String,
    pub name: String,
    pub logo_url: String,
    pub playback_url: Option<String>,
    pub category: String,
    pub title: String,
    pub started_utc: Option<DateTime<Utc>>,
}

const PREFIX: &str = "twitch://";
const CLIENT_ID: &str = "kimne78kx3ncx6brgo4mv6wki5h1ko";
const RESERVED_PATHS: [&str; 12] = [
    "directory",
    "downloads",
    "drops",
    "inventory",
    "jobs",
    "p",
    "search",
    "settings",
    "subscriptions",
    "turbo",
    "videos",
    "wallet",
];
const QUERY: &str = r#"query AlptraPlayback($login: String!, $platform: String!, $playerType: String!) {
  user(login: $login) {
    login
    displayName
    profileImageURL(width: 300)
    stream {
      title
      createdAt
      game { displayName }
    }
  }
  streamPlaybackAccessToken(channelName: $login, params: { platform: $platform, playerBackend: "mediaplayer", playerType: $playerType }) {
    value
    signature
  }
}"#;

static HTTP: LazyLock<ureq::Agent> = LazyLock::new(|| {
    ureq::AgentBuilder::new()
        .timeout(Duration::from_secs(15))
        .redirects(50)
        .user_agent("Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 Chrome/143.0.0.0 Safari/537.36")
        .build()
});

pub fn stream_address(login: &str) -> String {
    format!("{PREFIX}{}", login.trim().to_lowercase())
}

pub fn channel_address(login: &str) -> String {
    format!("https://www.twitch.tv/{}", escape_data_string(login))
}

/// Accepts a channel name, @name, or a twitch.tv/name link.
pub fn login_from_input(input: &str) -> Option<String> {
    let mut text = input.trim().to_owned();
    if let Some(rest) = text.strip_prefix('@') {
        text = rest.to_owned();
    }

    if let Ok(uri) = url::Url::parse(&text) {
        let host = uri.host_str().unwrap_or("");
        let twitch = ["twitch.tv", "www.twitch.tv", "m.twitch.tv"].iter().any(|h| host.eq_ignore_ascii_case(h));
        if !matches!(uri.scheme(), "http" | "https") || !twitch {
            return None;
        }
        text = unescape_data_string(uri.path().split('/').find(|part| !part.is_empty()).unwrap_or(""));
        if RESERVED_PATHS.iter().any(|reserved| reserved.eq_ignore_ascii_case(&text)) {
            return None;
        }
    }

    let text = text.trim().trim_matches('/');
    let valid = (1..=25).contains(&text.chars().count()) && text.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
    valid.then(|| text.to_ascii_lowercase())
}

/// The login of a stored `twitch://login` address.
pub fn try_stream_login(address: &str) -> Option<String> {
    let rest = address.get(..PREFIX.len()).filter(|head| head.eq_ignore_ascii_case(PREFIX))?;
    login_from_input(&address[rest.len()..])
}

pub fn get_channel(login: &str) -> Result<TwitchChannel, IptvError> {
    let normal = login_from_input(login).ok_or_else(|| IptvError::new("The Twitch channel address is not valid."))?;

    let response = match HTTP
        .post("https://gql.twitch.tv/gql")
        .set("Client-ID", CLIENT_ID)
        .set("Referer", &channel_address(&normal))
        .set("Content-Type", "application/json")
        .send_bytes(&request_body(&normal))
    {
        Ok(response) => response,
        Err(ureq::Error::Status(404, _)) => return Err(IptvError::new("The Twitch channel was not found.")),
        Err(ureq::Error::Status(code, _)) => {
            return Err(IptvError::with_detail("Twitch refused the request", format!("HTTP {code}")))
        }
        Err(ureq::Error::Transport(transport)) => return Err(transport_error(transport)),
    };
    let mut body = Vec::new();
    std::io::Read::read_to_end(&mut response.into_reader(), &mut body).map_err(io_error)?;
    let root: Value = serde_json::from_slice(&body)
        .map_err(|e| IptvError::new("Twitch did not return channel information.").caused_by(e))?;
    channel_from_json(&root, &normal, random_player_number())
}

fn channel_from_json(root: &Value, normal: &str, player: u32) -> Result<TwitchChannel, IptvError> {
    if !root.is_object() || root.get("errors").and_then(Value::as_array).is_some_and(|errors| !errors.is_empty()) {
        return Err(IptvError::new("Twitch did not return channel information."));
    }
    let data = root.get("data").unwrap_or(&Value::Null);
    let user = data
        .get("user")
        .filter(|user| user.is_object())
        .ok_or_else(|| IptvError::new("The Twitch channel was not found."))?;

    let stream = user.get("stream").unwrap_or(&Value::Null);
    let token = data.get("streamPlaybackAccessToken").unwrap_or(&Value::Null);
    let signature = text(token, "signature");
    let value = text(token, "value");
    let playback = (stream.is_object() && !signature.is_empty() && !value.is_empty()).then(|| {
        format!(
            "https://usher.ttvnw.net/api/v2/channel/hls/{}.m3u8?platform=android&p={player}\
             &allow_source=true&allow_audio_only=true&playlist_include_framerate=true\
             &multigroup_video=true&supported_codecs=h264&fast_bread=true&sig={}&token={}",
            escape_data_string(normal),
            escape_data_string(&signature),
            escape_data_string(&value)
        )
    });

    let game = stream.get("game").unwrap_or(&Value::Null);
    let returned = text(user, "login");
    let display = text(user, "displayName");
    Ok(TwitchChannel {
        login: if returned.is_empty() { normal.to_owned() } else { returned },
        name: if display.is_empty() { normal.to_owned() } else { display },
        logo_url: text(user, "profileImageURL"),
        playback_url: playback,
        category: text(game, "displayName"),
        title: text(stream, "title"),
        started_utc: parse_date_time(&text(stream, "createdAt"), false),
    })
}

/// A number from 1 to 999 999 for the playback address, as the web player sends.
fn random_player_number() -> u32 {
    let random = RandomState::new().hash_one(std::time::SystemTime::now());
    (random % 999_999) as u32 + 1
}

/// Opens a Twitch channel through its low-latency HLS as one MPEG-TS stream from the live edge.
/// Twitch swaps the playlist during an advert, which can leave a general player on its last frame.
pub fn open_live_stream(
    playback_url: &str,
    log: Option<LogFn>,
    maximum_height: i32,
    quality_changed: Option<QualityFn>,
    qualities_found: Option<QualitiesFn>,
) -> anyhow::Result<IvsLowLatencyHlsStream> {
    IvsLowLatencyHlsStream::new(
        PlatformKind::Twitch,
        playback_url,
        DEFAULT_USER_AGENT,
        IvsOptions {
            log,
            quick_start_height: 360,
            maximum_height,
            quality_changed,
            qualities_found,
            ..Default::default()
        },
    )
}

fn request_body(login: &str) -> Vec<u8> {
    let body = json!({
        "operationName": "AlptraPlayback",
        "variables": { "login": login, "platform": "android", "playerType": "mobile_feed" },
        "query": QUERY,
    });
    serde_json::to_vec(&body).unwrap_or_default()
}

fn text(item: &Value, name: &str) -> String {
    item.get(name).and_then(Value::as_str).unwrap_or("").to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn logins() {
        assert_eq!(login_from_input("@StreamerTwo").as_deref(), Some("streamertwo"));
        assert_eq!(login_from_input("https://www.twitch.tv/StreamerTwo?x=1").as_deref(), Some("streamertwo"));
        assert_eq!(login_from_input("https://www.twitch.tv/videos/123"), None);
        assert_eq!(login_from_input("https://example.com/streamertwo"), None);
        assert_eq!(login_from_input("with-dash"), None);
        assert_eq!(try_stream_login("twitch://streamertwo").as_deref(), Some("streamertwo"));
        assert_eq!(stream_address("StreamerTwo"), "twitch://streamertwo");
        assert_eq!(channel_address("streamertwo"), "https://www.twitch.tv/streamertwo");
    }

    #[test]
    fn channel_json() {
        let json: Value = serde_json::from_str(
            r#"{"data":{"user":{"login":"streamertwo","displayName":"StreamerTwo","profileImageURL":"p.png",
            "stream":{"title":"Live","createdAt":"2026-01-01T10:00:00Z","game":{"displayName":"Chess"}}},
            "streamPlaybackAccessToken":{"value":"{\"a\":1}","signature":"abc"}}}"#,
        )
        .unwrap();
        let channel = channel_from_json(&json, "streamertwo", 7).unwrap();
        assert_eq!(channel.category, "Chess");
        assert_eq!(
            channel.playback_url.as_deref(),
            Some(
                "https://usher.ttvnw.net/api/v2/channel/hls/streamertwo.m3u8?platform=android&p=7&allow_source=true\
                 &allow_audio_only=true&playlist_include_framerate=true&multigroup_video=true&supported_codecs=h264\
                 &fast_bread=true&sig=abc&token=%7B%22a%22%3A1%7D"
            )
        );
        let missing: Value = serde_json::from_str(r#"{"data":{"user":null}}"#).unwrap();
        assert_eq!(channel_from_json(&missing, "x", 1).unwrap_err().message, "The Twitch channel was not found.");
        let errors: Value = serde_json::from_str(r#"{"errors":[{"message":"x"}]}"#).unwrap();
        assert!(channel_from_json(&errors, "x", 1).is_err());
    }

    #[test]
    fn body_keeps_field_order() {
        let body = String::from_utf8(request_body("abc")).unwrap();
        assert!(
            body.starts_with(r#"{"operationName":"AlptraPlayback","variables":{"login":"abc","platform":"android""#)
        );
    }
}
