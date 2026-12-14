use std::fmt;

use chrono::{DateTime, Utc};

use super::{channel_names, kick, twitch};

/// Where a list of internet channels comes from.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum IptvSourceKind {
    #[default]
    M3u = 0,
    Xtream = 1,
    /// A channel entered by the user rather than read from a playlist.
    Manual = 2,
}

impl IptvSourceKind {
    pub fn from_i64(value: i64) -> Self {
        match value {
            1 => Self::Xtream,
            2 => Self::Manual,
            _ => Self::M3u,
        }
    }
}

/// One playlist the user added. An empty `epg_url` means the guide comes from the source itself.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IptvSource {
    pub id: i64,
    pub kind: IptvSourceKind,
    pub name: String,
    pub url: String,
    pub username: String,
    pub password: String,
    pub epg_url: String,
    pub updated_utc: Option<DateTime<Utc>>,
    pub last_error: String,
    pub channels: i32,
    pub programmes: i32,
    pub single_connection: bool,
}

impl IptvSource {
    pub fn new(id: i64, kind: IptvSourceKind, name: &str, url: &str, username: &str, password: &str, epg_url: &str) -> Self {
        Self {
            id,
            kind,
            name: name.into(),
            url: url.into(),
            username: username.into(),
            password: password.into(),
            epg_url: epg_url.into(),
            updated_utc: None,
            last_error: String::new(),
            channels: 0,
            programmes: 0,
            single_connection: true,
        }
    }
}

/// One entry of a playlist as it was read, before it is stored.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PlaylistEntry {
    pub name: String,
    pub group: String,
    pub logo_url: String,
    pub stream_url: String,
    pub tvg_id: String,
    pub tvg_name: String,
    pub is_radio: bool,
    pub user_agent: String,
    pub referrer: String,
    pub language_codes: String,
    pub catchup_mode: String,
    pub catchup_source: String,
    pub catchup_days: i32,
    pub catchup_seconds: i32,
    pub catchup_start_unix: i64,
}

/// A channel entered by the user, with the row id used to remove it again.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ManualIptvChannel {
    pub id: i64,
    pub name: String,
    pub stream_url: String,
}

/// A stored channel, known by its source and name: a refresh writes the list again.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct IptvChannel {
    pub source_id: i64,
    pub position: i32,
    pub name: String,
    pub group: String,
    pub logo_url: String,
    pub stream_url: String,
    pub epg_key: String,
    pub is_radio: bool,
    pub favourite: bool,
    pub user_agent: String,
    pub referrer: String,
    pub hidden: bool,
    pub group_hidden: bool,
    pub alias: String,
    pub tvg_id: String,
    pub language_codes: String,
    pub catchup_mode: String,
    pub catchup_source: String,
    pub catchup_days: i32,
    pub catchup_seconds: i32,
    pub catchup_start_unix: i64,
}

impl IptvChannel {
    /// ISO language codes from the playlist or iptv-org metadata.
    pub fn languages(&self) -> Vec<&str> {
        self.language_codes.split(';').map(str::trim).filter(|s| !s.is_empty()).collect()
    }

    /// The country the provider files the channel under: iptv-org carries it in the channel id
    /// ("100NEWS.ua@SD"), other lists often in the channel name or group.
    pub fn country(&self) -> Option<String> {
        channel_names::country_from_tvg_id(&self.tvg_id).or_else(|| channel_names::country_of(&self.name, &self.group))
    }

    /// The name the list shows: the user's own for it, or else the provider's without the country
    /// in front, "TR • ATV HD" shown as "ATV HD".
    pub fn display_name(&self) -> String {
        if !self.alias.is_empty() {
            return self.alias.clone();
        }
        let name = channel_names::without_country(&self.name);
        if kick::try_stream_slug(&self.stream_url).is_some() {
            format!("Kick · {name}")
        } else if twitch::try_stream_login(&self.stream_url).is_some() {
            format!("Twitch · {name}")
        } else {
            name
        }
    }
}

/// A list of the user's own: channels of both lists, in the user's order.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CustomList {
    pub id: i64,
    pub name: String,
    pub count: i32,
}

/// Where channels are put among their group's.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IptvPlace {
    Top,
    Bottom,
    Before,
    After,
}

/// A playlist's group, in the order the list shows it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IptvGroup {
    pub source_id: i64,
    pub source_name: String,
    pub title: String,
    pub channels: i32,
    pub hidden: bool,
}

/// Where a group or a channel is moved to, among the ones shown.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IptvMove {
    Up,
    Down,
    Top,
    Bottom,
}

/// One programme of the guide.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IptvProgramme {
    pub start_utc: DateTime<Utc>,
    pub end_utc: DateTime<Utc>,
    pub title: String,
    pub description: String,
}

impl IptvProgramme {
    pub fn covers(&self, moment: DateTime<Utc>) -> bool {
        moment >= self.start_utc && moment < self.end_utc
    }
}

/// What is on now and next on one channel.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct IptvNowNext {
    pub now: Option<IptvProgramme>,
    pub next: Option<IptvProgramme>,
}

/// What a refresh is doing: an English stage text, translated where shown, and optional counts.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct IptvProgress {
    pub stage: String,
    pub count: i64,
    pub total: i64,
}

/// How a refresh ended. `error`: nothing changed; `guide_error`: channels stored, guide not.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct IptvRefreshResult {
    pub channels: i32,
    pub programmes: i32,
    pub error: Option<String>,
    pub guide_error: Option<String>,
}

/// A failure worth telling the user about: a fixed English message the interface translates, and a detail kept as is.
#[derive(Debug)]
pub struct IptvError {
    pub message: String,
    pub detail: String,
    pub source: Option<anyhow::Error>,
}

impl IptvError {
    pub fn new(message: impl Into<String>) -> Self {
        Self { message: message.into(), detail: String::new(), source: None }
    }

    pub fn with_detail(message: impl Into<String>, detail: impl Into<String>) -> Self {
        Self { message: message.into(), detail: detail.into(), source: None }
    }

    pub fn caused_by(mut self, source: impl Into<anyhow::Error>) -> Self {
        self.source = Some(source.into());
        self
    }

    pub fn spelled(&self) -> String {
        if self.detail.is_empty() { self.message.clone() } else { format!("{}: {}", self.message, self.detail) }
    }
}

impl fmt::Display for IptvError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.spelled())
    }
}

impl std::error::Error for IptvError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        self.source.as_ref().map(|e| e.as_ref() as &(dyn std::error::Error + 'static))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn channel(name: &str, group: &str, stream_url: &str) -> IptvChannel {
        IptvChannel { name: name.into(), group: group.into(), stream_url: stream_url.into(), ..Default::default() }
    }

    #[test]
    fn country_and_display_name() {
        assert_eq!(channel("ATV", "Germany ⭐ Kino", "").country().as_deref(), Some("DE"));
        let shown = channel("TR : ATV HD", "", "");
        assert_eq!((shown.country().as_deref(), shown.display_name().as_str()), (Some("TR"), "ATV HD"));
        let mut org = channel("100% News", "", "");
        org.tvg_id = "100NEWS.ua@SD".into();
        assert_eq!(org.country().as_deref(), Some("UA"));
        assert_eq!(channel("Streamer", "", "kick://streamer").display_name(), "Kick · Streamer");
        assert_eq!(channel("StreamerTwo", "", "twitch://streamertwo").display_name(), "Twitch · StreamerTwo");
        let mut own = channel("TR: ATV", "", "kick://x");
        own.alias = "Mine".into();
        assert_eq!(own.display_name(), "Mine");
    }
}
