//! Turns Kick and Twitch channel pages in an ordinary playlist into stable player addresses with public channel
//! data. A failed lookup never breaks the rest of the playlist.

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc;

use chrono::{DateTime, TimeDelta, Utc};

use super::models::{IptvProgramme, IptvProgress, PlaylistEntry};
use super::refresher::check;
use super::{kick, twitch};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PlatformKind {
    Kick,
    Twitch,
}

impl fmt::Display for PlatformKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Kick => "Kick",
            Self::Twitch => "Twitch",
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct PlatformAddress {
    pub kind: PlatformKind,
    pub name: String,
}

impl PlatformAddress {
    pub fn new(kind: PlatformKind, name: impl Into<String>) -> Self {
        Self { kind, name: name.into() }
    }

    pub fn key(&self) -> String {
        format!("{}:{}", self.kind.to_string().to_lowercase(), self.name)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PlatformProgrammeUpdate {
    pub epg_key: String,
    pub programme: Option<IptvProgramme>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PlatformChannelData {
    pub name: String,
    pub logo_url: String,
    pub category: String,
    pub title: String,
    pub started_utc: Option<DateTime<Utc>>,
    pub live: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PlatformPlaylistResult {
    pub entries: Vec<PlaylistEntry>,
    pub programmes: Vec<PlatformProgrammeUpdate>,
}

/// Looks a platform channel up; the default asks Kick or Twitch.
pub type PlatformResolver<'a> = &'a (dyn Fn(&PlatformAddress) -> anyhow::Result<PlatformChannelData> + Sync);

const LOOKUPS_AT_ONCE: usize = 4;

pub fn try_address(stream_url: &str) -> Option<PlatformAddress> {
    if let Some(slug) = kick::try_stream_slug(stream_url) {
        return Some(PlatformAddress::new(PlatformKind::Kick, slug));
    }
    if let Some(login) = twitch::try_stream_login(stream_url) {
        return Some(PlatformAddress::new(PlatformKind::Twitch, login));
    }
    let web = url::Url::parse(stream_url.trim()).is_ok_and(|uri| matches!(uri.scheme(), "http" | "https"));
    if web {
        if let Some(slug) = kick::slug_from_input(stream_url) {
            return Some(PlatformAddress::new(PlatformKind::Kick, slug));
        }
        if let Some(login) = twitch::login_from_input(stream_url) {
            return Some(PlatformAddress::new(PlatformKind::Twitch, login));
        }
    }
    None
}

pub fn enrich(
    entries: Vec<PlaylistEntry>,
    progress: Option<&dyn Fn(IptvProgress)>,
    cancel: &AtomicBool,
    resolver: Option<PlatformResolver<'_>>,
) -> anyhow::Result<PlatformPlaylistResult> {
    let mut addresses: Vec<PlatformAddress> = Vec::new();
    let mut seen = HashSet::new();
    for entry in &entries {
        if let Some(address) = try_address(&entry.stream_url) {
            if seen.insert(address.key().to_lowercase()) {
                addresses.push(address);
            }
        }
    }
    if addresses.is_empty() {
        return Ok(PlatformPlaylistResult { entries, programmes: Vec::new() });
    }

    let resolver = resolver.unwrap_or(&resolve);
    let total = addresses.len() as i64;
    let report = |done: i64| {
        if let Some(progress) = progress {
            progress(IptvProgress { stage: "Reading platform channels: {0} of {1}".into(), count: done, total });
        }
    };
    report(0);

    let mut details: HashMap<String, PlatformChannelData> = HashMap::new();
    let next = AtomicUsize::new(0);
    std::thread::scope(|scope| {
        let (sender, receiver) = mpsc::channel();
        for _ in 0..LOOKUPS_AT_ONCE.min(addresses.len()) {
            let sender = sender.clone();
            let (next, addresses) = (&next, &addresses);
            scope.spawn(move || loop {
                if cancel.load(Ordering::Relaxed) {
                    break;
                }
                let at = next.fetch_add(1, Ordering::Relaxed);
                let Some(address) = addresses.get(at) else { break };
                // A failed lookup keeps the normalized channel: opening it later tries again and can
                // then show the platform's own error.
                let found = resolver(address).ok();
                if sender.send((address.key().to_lowercase(), found)).is_err() {
                    break;
                }
            });
        }
        drop(sender);

        let mut done = 0;
        for (key, found) in receiver {
            if let Some(found) = found {
                details.insert(key, found);
            }
            done += 1;
            report(done);
        }
    });
    check(cancel)?;

    let mut normalized = Vec::with_capacity(entries.len());
    let mut emitted = HashSet::new();
    for entry in entries {
        let Some(address) = try_address(&entry.stream_url) else {
            normalized.push(entry);
            continue;
        };
        // A semicolon group list makes one entry per membership; platform channels keep their own group.
        let key = address.key();
        if !emitted.insert(key.to_lowercase()) {
            continue;
        }
        let found = details.get(&key.to_lowercase());
        let logo = found.map(|f| f.logo_url.clone()).filter(|logo| !logo.is_empty());
        let name = found.map(|f| f.name.clone()).filter(|name| !name.is_empty());
        normalized.push(PlaylistEntry {
            group: address.kind.to_string(),
            logo_url: logo.unwrap_or(entry.logo_url.clone()),
            stream_url: stream_address(&address),
            tvg_id: key,
            tvg_name: name.unwrap_or(entry.tvg_name.clone()),
            is_radio: false,
            referrer: channel_address(&address),
            ..entry
        });
    }

    let now = Utc::now();
    let programmes = addresses
        .iter()
        .filter_map(|address| details.get(&address.key().to_lowercase()).map(|found| (address, found)))
        .map(|(address, found)| {
            let title = programme_title(&found.category, &found.title);
            PlatformProgrammeUpdate {
                epg_key: address.key(),
                programme: (found.live && !title.is_empty()).then(|| IptvProgramme {
                    start_utc: found.started_utc.filter(|started| *started <= now).unwrap_or(now),
                    end_utc: now + TimeDelta::days(1),
                    title,
                    description: address.kind.to_string(),
                }),
            }
        })
        .collect();

    Ok(PlatformPlaylistResult { entries: normalized, programmes })
}

fn resolve(address: &PlatformAddress) -> anyhow::Result<PlatformChannelData> {
    Ok(match address.kind {
        PlatformKind::Kick => {
            let channel = kick::get_channel(&address.name)?;
            PlatformChannelData {
                live: channel.playback_url.is_some(),
                name: channel.name,
                logo_url: channel.logo_url,
                category: channel.category,
                title: channel.title,
                started_utc: channel.started_utc,
            }
        }
        PlatformKind::Twitch => {
            let channel = twitch::get_channel(&address.name)?;
            PlatformChannelData {
                live: channel.playback_url.is_some(),
                name: channel.name,
                logo_url: channel.logo_url,
                category: channel.category,
                title: channel.title,
                started_utc: channel.started_utc,
            }
        }
    })
}

fn stream_address(address: &PlatformAddress) -> String {
    match address.kind {
        PlatformKind::Kick => kick::stream_address(&address.name),
        PlatformKind::Twitch => twitch::stream_address(&address.name),
    }
}

fn channel_address(address: &PlatformAddress) -> String {
    match address.kind {
        PlatformKind::Kick => kick::channel_address(&address.name),
        PlatformKind::Twitch => twitch::channel_address(&address.name),
    }
}

fn programme_title(category: &str, title: &str) -> String {
    match (category.trim(), title.trim()) {
        ("", "") => String::new(),
        (category, "") => category.to_owned(),
        ("", title) => title.to_owned(),
        (category, title) => format!("{category} · {title}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    fn entry(name: &str, group: &str, logo: &str, url: &str, tvg_id: &str) -> PlaylistEntry {
        PlaylistEntry {
            name: name.into(),
            group: group.into(),
            logo_url: logo.into(),
            stream_url: url.into(),
            tvg_id: tvg_id.into(),
            ..Default::default()
        }
    }

    #[test]
    fn addresses() {
        assert_eq!(
            try_address("https://kick.com/Streamer"),
            Some(PlatformAddress::new(PlatformKind::Kick, "streamer"))
        );
        assert_eq!(
            try_address("https://twitch.tv/StreamerTwo/videos"),
            Some(PlatformAddress::new(PlatformKind::Twitch, "streamertwo"))
        );
        assert_eq!(try_address("https://example.com/live.m3u8"), None);
        assert_eq!(try_address("streamer"), None);
        assert_eq!(PlatformAddress::new(PlatformKind::Twitch, "a").key(), "twitch:a");
    }

    #[test]
    fn platform_links_fetched_once_normalized_and_grouped() {
        let lookups = AtomicUsize::new(0);
        let resolver = |address: &PlatformAddress| -> anyhow::Result<PlatformChannelData> {
            lookups.fetch_add(1, Ordering::Relaxed);
            Ok(PlatformChannelData {
                name: format!("{} display", address.name),
                logo_url: format!("https://images.example/{}.png", address.name),
                category: "Just Chatting".into(),
                title: "Live now".into(),
                started_utc: Some(Utc::now() - TimeDelta::minutes(5)),
                live: true,
            })
        };
        let reports = RefCell::new(Vec::new());
        let progress = |p: IptvProgress| reports.borrow_mut().push(p.count);
        let result = enrich(
            vec![
                entry("Kick from list", "Entertainment", "old.png", "https://kick.com/TestKick", ""),
                entry("Kick from list", "Family", "old.png", "https://kick.com/TestKick", ""),
                entry("Twitch from list", "Gaming", "", "https://twitch.tv/TestTwitch/videos", ""),
                entry("Ordinary", "News", "", "https://example.com/live.m3u8", "ordinary"),
            ],
            Some(&progress),
            &AtomicBool::new(false),
            Some(&resolver),
        )
        .unwrap();

        assert_eq!(lookups.load(Ordering::Relaxed), 2);
        let shape: Vec<(&str, &str, &str, &str)> = result
            .entries
            .iter()
            .map(|e| (e.name.as_str(), e.group.as_str(), e.stream_url.as_str(), e.tvg_id.as_str()))
            .collect();
        assert_eq!(
            shape,
            vec![
                ("Kick from list", "Kick", "kick://testkick", "kick:testkick"),
                ("Twitch from list", "Twitch", "twitch://testtwitch", "twitch:testtwitch"),
                ("Ordinary", "News", "https://example.com/live.m3u8", "ordinary"),
            ]
        );
        assert_eq!(result.entries[0].logo_url, "https://images.example/testkick.png");
        assert_eq!(result.entries[0].referrer, "https://kick.com/testkick");
        assert_eq!(result.programmes.len(), 2);
        assert!(result
            .programmes
            .iter()
            .all(|update| update.programme.as_ref().is_some_and(|p| p.title == "Just Chatting · Live now")));
        assert_eq!(*reports.borrow(), vec![0, 1, 2]);
    }

    #[test]
    fn failed_lookups_keep_the_channel() {
        let resolver = |_: &PlatformAddress| -> anyhow::Result<PlatformChannelData> { anyhow::bail!("offline") };
        let result =
            enrich(vec![entry("K", "G", "old.png", "kick://abc", "")], None, &AtomicBool::new(false), Some(&resolver))
                .unwrap();
        assert_eq!(result.entries[0].logo_url, "old.png");
        assert_eq!(result.entries[0].group, "Kick");
        assert!(result.programmes.is_empty());
    }

    #[test]
    fn titles() {
        assert_eq!(programme_title(" Chess ", ""), "Chess");
        assert_eq!(programme_title("", "T"), "T");
        assert_eq!(programme_title("", " "), "");
    }
}
