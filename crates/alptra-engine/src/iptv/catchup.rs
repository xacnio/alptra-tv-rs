//! Channels a provider keeps an archive of, and the address of a moment in it.
//!
//! The server sends the requested moment like any stream, so archived channels never need the memory buffer.
//! The address form comes from the playlist (catchup="...") or the account kind (one form per Xtream panel).

use chrono::{DateTime, TimeDelta, Utc};

use super::models::IptvChannel;
use super::refresher::escape_data_string;

/// The playlist gives a whole address with the times to fill in.
pub const TEMPLATE: &str = "default";

/// The live address with the times added to its query.
pub const SHIFT: &str = "shift";

/// Flussonic and the servers that copy it: the last part of the path names the moment.
pub const FLUSSONIC: &str = "flussonic";

/// An Xtream panel: /timeshift/user/pass/minutes/Y-m-d:H-i/id.ts
pub const XTREAM: &str = "xc";

/// What a playlist may call each way, including the older names.
pub fn mode(named: Option<&str>) -> &'static str {
    match named.unwrap_or("").trim().to_lowercase().as_str() {
        "default" | "append" | "vod" => TEMPLATE,
        "shift" | "timeshift" => SHIFT,
        "flussonic" | "flussonic-hls" | "flussonic-ts" | "fs" => FLUSSONIC,
        "xc" | "xtream" | "xtream-codes" => XTREAM,
        _ => "",
    }
}

/// Whether this channel has an archive to go back through.
pub fn has(channel: &IptvChannel) -> bool {
    !channel.catchup_mode.is_empty() && window(channel) > TimeDelta::zero()
}

/// The provider's advertised window: catchup-time in seconds where given, else catchup-days.
pub fn window(channel: &IptvChannel) -> TimeDelta {
    window_at(channel, Utc::now())
}

fn window_at(channel: &IptvChannel, now: DateTime<Utc>) -> TimeDelta {
    let maximum = if channel.catchup_seconds > 0 {
        TimeDelta::seconds(channel.catchup_seconds as i64)
    } else {
        TimeDelta::days(channel.catchup_days as i64)
    };
    if channel.catchup_start_unix <= 0 {
        return maximum;
    }
    let Some(start) = DateTime::from_timestamp(channel.catchup_start_unix, 0) else { return maximum };
    let accumulated = now - start;
    accumulated.clamp(TimeDelta::zero(), maximum.max(TimeDelta::zero()))
}

/// The address of a moment in the archive: where it starts, and how long is wanted from there.
/// None where the channel has no archive, or the moment is outside what the provider keeps.
pub fn address(channel: &IptvChannel, start_utc: DateTime<Utc>, length: TimeDelta) -> Option<String> {
    address_at(channel, start_utc, length, Utc::now())
}

fn address_at(
    channel: &IptvChannel,
    start_utc: DateTime<Utc>,
    length: TimeDelta,
    now: DateTime<Utc>,
) -> Option<String> {
    let window = window_at(channel, now);
    if channel.catchup_mode.is_empty() || window <= TimeDelta::zero() {
        return None;
    }
    if start_utc >= now || start_utc < now - window {
        return None;
    }

    let mut length = if length <= TimeDelta::zero() { TimeDelta::hours(4) } else { length };
    // Never past the live edge: a server asked for the future answers with an error or nothing.
    if start_utc + length > now {
        length = now - start_utc;
    }

    let source = if channel.catchup_source.is_empty() { &channel.stream_url } else { &channel.catchup_source };
    match channel.catchup_mode.as_str() {
        TEMPLATE | XTREAM => Some(fill(source, start_utc, length, now)),
        SHIFT => Some(with_query(&channel.stream_url, start_utc, now)),
        FLUSSONIC => flussonic_address(&channel.stream_url, start_utc, length),
        _ => None,
    }
}

/// The address a playlist gives, with its places filled in, under every name seen in the wild.
fn fill(source: &str, start: DateTime<Utc>, length: TimeDelta, now: DateTime<Utc>) -> String {
    let end = start + length;
    let mut built = source.to_owned();
    let mut put = |name: &str, value: String| {
        built = built.replace(&format!("${{{name}}}"), &value).replace(&format!("{{{name}}}"), &value);
    };

    put("start", unix(start));
    put("utc", unix(start));
    put("timestamp", unix(start));
    put("end", unix(end));
    put("utcend", unix(end));
    put("lutc", unix(now));
    put("now", unix(now));
    put("duration", length.num_seconds().to_string());
    put("durmin", length.num_minutes().to_string());
    put("offset", (now - start).num_seconds().to_string());

    // The broken-out date and time, which the Xtream panels use.
    put("Y", start.format("%Y").to_string());
    put("m", start.format("%m").to_string());
    put("d", start.format("%d").to_string());
    put("H", start.format("%H").to_string());
    put("M", start.format("%M").to_string());
    put("S", start.format("%S").to_string());
    built
}

/// The live address with the moment added to its query, as the "shift" way asks.
fn with_query(stream_url: &str, start: DateTime<Utc>, now: DateTime<Utc>) -> String {
    let join = if stream_url.contains('?') { '&' } else { '?' };
    format!("{stream_url}{join}utc={}&lutc={}", unix(start), unix(now))
}

/// Flussonic names the moment in the path: the last part of a live address becomes the archive one.
fn flussonic_address(stream_url: &str, start: DateTime<Utc>, length: TimeDelta) -> Option<String> {
    let cut = stream_url.rfind('/')?;
    if cut == 0 {
        return None;
    }
    let stem = &stream_url[..cut];
    let mut last = &stream_url[cut + 1..];
    let tail = match last.find('?') {
        Some(query) => {
            let tail = &last[query..];
            last = &last[..query];
            tail
        }
        None => "",
    };

    let seconds = length.num_seconds().max(1);
    let at = unix(start);
    let archive = match last {
        "index.m3u8" | "video.m3u8" | "playlist.m3u8" | "mono.m3u8" => format!("archive-{at}-{seconds}.m3u8"),
        "index.ts" | "mpegts" => format!("archive-{at}-{seconds}.ts"),
        _ if last.to_ascii_lowercase().ends_with(".m3u8") => format!("archive-{at}-{seconds}.m3u8"),
        _ => format!("archive-{at}-{seconds}.ts"),
    };
    Some(format!("{stem}/{archive}{tail}"))
}

fn unix(moment: DateTime<Utc>) -> String {
    moment.timestamp().to_string()
}

/// The address an Xtream panel wants, the same for every channel on it: minutes into the past,
/// the moment, and the stream's number. Kept on the channel so nothing needs the account later.
pub fn xtream_template(host: &str, user: &str, password: &str, stream_id: &str) -> String {
    format!(
        "{}/timeshift/{}/{}/{{durmin}}/{{Y}}-{{m}}-{{d}}:{{H}}-{{M}}/{stream_id}.ts",
        host.trim_end_matches('/'),
        escape_data_string(user),
        escape_data_string(password)
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn channel(mode: &str, source: &str, stream: &str) -> IptvChannel {
        IptvChannel {
            stream_url: stream.into(),
            catchup_mode: mode.into(),
            catchup_source: source.into(),
            catchup_days: 3,
            ..Default::default()
        }
    }

    fn at(text: &str) -> DateTime<Utc> {
        DateTime::parse_from_rfc3339(text).unwrap().with_timezone(&Utc)
    }

    #[test]
    fn modes() {
        assert_eq!(mode(Some(" Append ")), TEMPLATE);
        assert_eq!(mode(Some("flussonic-hls")), FLUSSONIC);
        assert_eq!(mode(Some("xtream-codes")), XTREAM);
        assert_eq!(mode(Some("other")), "");
        assert_eq!(mode(None), "");
    }

    #[test]
    fn windows() {
        let now = at("2026-01-01T12:00:00Z");
        let mut c = channel(SHIFT, "", "http://x/live");
        assert_eq!(window_at(&c, now), TimeDelta::days(3));
        c.catchup_seconds = 300;
        assert_eq!(window_at(&c, now), TimeDelta::seconds(300));
        c.catchup_start_unix = now.timestamp() - 100;
        assert_eq!(window_at(&c, now), TimeDelta::seconds(100));
        c.catchup_start_unix = now.timestamp() + 100;
        assert_eq!(window_at(&c, now), TimeDelta::zero());
    }

    #[test]
    fn addresses() {
        let now = at("2026-01-01T12:00:00Z");
        let start = at("2026-01-01T10:30:00Z");
        let template = channel(TEMPLATE, "http://x/a?s={utc}&e=${end}&d={durmin}&t={Y}{m}{d}{H}{M}{S}", "");
        assert_eq!(
            address_at(&template, start, TimeDelta::hours(4), now).unwrap(),
            format!("http://x/a?s={}&e={}&d=90&t=20260101103000", start.timestamp(), now.timestamp())
        );
        let shift = channel(SHIFT, "", "http://x/live.ts?k=1");
        assert_eq!(
            address_at(&shift, start, TimeDelta::hours(1), now).unwrap(),
            format!("http://x/live.ts?k=1&utc={}&lutc={}", start.timestamp(), now.timestamp())
        );
        let fs = channel(FLUSSONIC, "", "http://x/ch/index.m3u8?token=a");
        assert_eq!(
            address_at(&fs, start, TimeDelta::hours(1), now).unwrap(),
            format!("http://x/ch/archive-{}-3600.m3u8?token=a", start.timestamp())
        );
        let fs = channel(FLUSSONIC, "", "http://x/ch/mpegts");
        assert!(address_at(&fs, start, TimeDelta::zero(), now).unwrap().ends_with("-5400.ts"));
        assert_eq!(address_at(&shift, at("2025-01-01T00:00:00Z"), TimeDelta::hours(1), now), None);
        assert_eq!(address_at(&shift, now, TimeDelta::hours(1), now), None);
    }

    #[test]
    fn xtream() {
        assert_eq!(
            xtream_template("http://h:80/", "u s", "p@", "12"),
            "http://h:80/timeshift/u%20s/p%40/{durmin}/{Y}-{m}-{d}:{H}-{M}/12.ts"
        );
    }
}
