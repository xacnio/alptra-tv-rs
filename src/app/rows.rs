//! The channel list's rows and how the lists are put together and narrowed, apart from the window.

use std::collections::{BTreeSet, HashMap};

use alptra_engine::catalog::{category_codes, Category, Channel, NowNext, Satellite};
use alptra_engine::iptv::store::IptvStore;
use alptra_engine::iptv::{CustomList, IptvChannel, IptvNowNext, IptvSource};
use alptra_engine::lists::channel_inventory;
use alptra_engine::lists::{channel_keys, mixed_order, MixedSources};
use alptra_engine::share::share_receivers::WantedChannel;
use alptra_engine::share::share_stores::ShareClientStore;
use chrono::{DateTime, FixedOffset, Utc};
use serde_json::{json, Value};

use crate::i18n::t;

/// Which channels the list shows; the stored value is the C# enum's.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ListSource {
    Satellite,
    Iptv,
    /// The satellite list, each channel with its internet variant, then the internet channels the dish lacks.
    Mixed,
    /// A list of the user's own.
    Custom,
}

impl ListSource {
    pub fn from_setting(value: i32) -> Self {
        match value {
            1 => Self::Iptv,
            2 => Self::Mixed,
            3 => Self::Custom,
            _ => Self::Satellite,
        }
    }

    pub fn setting(self) -> i32 {
        match self {
            Self::Satellite => 0,
            Self::Iptv => 1,
            Self::Mixed => 2,
            Self::Custom => 3,
        }
    }

    /// Satellite and internet channels together.
    pub fn combined(self) -> bool {
        matches!(self, Self::Mixed | Self::Custom)
    }
}

/// A channel as the list shows it.
#[derive(Clone, Debug)]
pub struct Row {
    pub key: String,
    pub number: i32,
    pub name: String,
    /// The satellite channel this row is; None for an internet channel.
    pub satellite: Option<Channel>,
    /// The internet channel this row is.
    pub iptv: Option<IptvChannel>,
    /// A satellite channel's variant on the internet lists, in the combined lists.
    pub backup: Option<IptvChannel>,
    pub favourite: bool,
    /// A channel of a paired server's list, shown when this PC has none of its own: how the servers are asked for it.
    pub network: Option<WantedChannel>,
}

impl Row {
    pub fn from_satellite(channel: Channel) -> Self {
        Self {
            key: channel_keys::satellite(channel.satellite_id, channel.service_id),
            number: channel.number,
            name: channel.name.clone(),
            favourite: channel.favourite,
            satellite: Some(channel),
            iptv: None,
            backup: None,
            network: None,
        }
    }

    pub fn from_iptv(channel: IptvChannel, number: i32) -> Self {
        Self {
            key: channel_keys::iptv(channel.source_id, &channel.name),
            number,
            name: channel.display_name(),
            favourite: channel.favourite,
            satellite: None,
            iptv: Some(channel),
            backup: None,
            network: None,
        }
    }

    /// The same channel under another number.
    pub fn numbered(&self, number: i32) -> Self {
        let mut copy = self.clone();
        copy.number = number;
        if let Some(channel) = copy.satellite.as_mut() {
            channel.number = number;
        }
        copy
    }

    pub fn is_iptv(&self) -> bool {
        self.iptv.is_some()
    }

    pub fn is_radio(&self) -> bool {
        match (&self.satellite, &self.iptv) {
            (Some(channel), _) => channel.is_radio(),
            (_, Some(channel)) => channel.is_radio,
            _ => false,
        }
    }

    pub fn has_video(&self) -> bool {
        match (&self.satellite, &self.iptv) {
            (Some(channel), _) => channel.has_video,
            (_, Some(channel)) => !channel.is_radio,
            _ => false,
        }
    }

    pub fn scrambled(&self) -> bool {
        self.satellite.as_ref().is_some_and(|channel| channel.scrambled)
    }

    pub fn service_id(&self) -> u16 {
        self.satellite.as_ref().map_or(0, |channel| channel.service_id)
    }

    pub fn categories(&self) -> Vec<i32> {
        self.satellite.as_ref().map_or_else(Vec::new, |channel| category_codes::parse(Some(&channel.categories)))
    }

    /// Up to two letters standing in for a missing logo.
    pub fn initials(&self) -> String {
        initials(&self.name)
    }
}

pub fn initials(name: &str) -> String {
    let words: Vec<&str> = name.split_whitespace().filter(|w| w.chars().any(char::is_alphanumeric)).collect();
    let first = |word: &str| word.chars().find(|c| c.is_alphanumeric()).map(|c| c.to_uppercase().collect::<String>());
    match words.as_slice() {
        [] => String::new(),
        [one] => one.chars().filter(|c| c.is_alphanumeric()).take(2).collect::<String>().to_uppercase(),
        [a, b, ..] => format!("{}{}", first(a).unwrap_or_default(), first(b).unwrap_or_default()),
    }
}

/// The kind filter: its stored value, and the name it goes by.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KindFilter {
    All,
    Tv,
    Radio,
    Favourites,
}

impl KindFilter {
    pub const EVERY: [KindFilter; 4] = [Self::All, Self::Tv, Self::Radio, Self::Favourites];

    pub fn parse(text: &str) -> Self {
        match text {
            "tv" => Self::Tv,
            "radio" => Self::Radio,
            "favourites" => Self::Favourites,
            _ => Self::All,
        }
    }

    pub fn value(self) -> &'static str {
        match self {
            Self::All => "all",
            Self::Tv => "tv",
            Self::Radio => "radio",
            Self::Favourites => "favourites",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::All => t("All"),
            Self::Tv => t("TV"),
            Self::Radio => t("Radio"),
            Self::Favourites => t("Favourites"),
        }
    }

    pub fn accepts(self, row: &Row) -> bool {
        match self {
            Self::All => true,
            Self::Tv => row.has_video(),
            Self::Radio => row.is_radio(),
            Self::Favourites => row.favourite,
        }
    }
}

/// The part of the list's view kept between runs, as the C# window stores it.
#[derive(Clone, Debug, PartialEq)]
pub struct ListView {
    pub filter: KindFilter,
    pub search: String,
    pub category: i32,
    pub iptv_group: Option<String>,
    pub scroll_offset: f64,
    pub iptv_source: Option<i64>,
    /// The internet channels' countries and broadcast languages to show, none for every one; "" stands for
    /// a channel with none. Kept under keys of their own, not in the view's JSON.
    pub countries: BTreeSet<String>,
    pub languages: BTreeSet<String>,
}

impl Default for ListView {
    fn default() -> Self {
        Self {
            filter: KindFilter::All,
            search: String::new(),
            category: category_codes::ALL,
            iptv_group: None,
            scroll_offset: 0.0,
            iptv_source: None,
            countries: BTreeSet::new(),
            languages: BTreeSet::new(),
        }
    }
}

impl ListView {
    pub const KEY: &'static str = "channel_list_view";

    /// System.Text.Json's names and shapes: PascalCase, a null group or source written out.
    pub fn from_json(text: &str) -> Option<Self> {
        let value: Value = serde_json::from_str(text).ok()?;
        let object = value.as_object()?;
        let offset = object.get("ScrollOffset").and_then(Value::as_f64).unwrap_or(0.0);
        Some(Self {
            filter: KindFilter::parse(object.get("Filter").and_then(Value::as_str).unwrap_or("all")),
            search: object.get("Search").and_then(Value::as_str).unwrap_or("").to_owned(),
            category: object
                .get("Category")
                .and_then(Value::as_i64)
                .and_then(|n| i32::try_from(n).ok())
                .unwrap_or(category_codes::ALL),
            iptv_group: object.get("IptvGroup").and_then(Value::as_str).map(str::to_owned),
            scroll_offset: if offset.is_finite() && offset >= 0.0 { offset } else { 0.0 },
            iptv_source: object.get("IptvSource").and_then(Value::as_i64),
            countries: BTreeSet::new(),
            languages: BTreeSet::new(),
        })
    }

    pub const COUNTRIES_KEY: &'static str = "country_filters";
    pub const LANGUAGES_KEY: &'static str = "language_filters";
    /// The legacy single country, "*" for all.
    pub const OLD_COUNTRY_KEY: &'static str = "country_filter";

    /// A set as the store keeps it: a JSON array of codes.
    pub fn read_set(text: &str) -> BTreeSet<String> {
        serde_json::from_str::<Vec<String>>(text).map(|codes| codes.into_iter().collect()).unwrap_or_default()
    }

    pub fn write_set(set: &BTreeSet<String>) -> String {
        Value::from(set.iter().cloned().collect::<Vec<_>>()).to_string()
    }

    /// Whether an internet channel is of a country and a language chosen; other rows always are.
    pub fn metadata_accepts(&self, row: &Row) -> bool {
        let Some(channel) = row.iptv.as_ref() else { return true };
        let country = self.countries.is_empty() || self.countries.contains(&channel.country().unwrap_or_default());
        let languages = channel.languages();
        let language = self.languages.is_empty()
            || if languages.is_empty() {
                self.languages.contains("")
            } else {
                languages.iter().any(|l| self.languages.contains(*l))
            };
        country && language
    }

    pub fn to_json(&self) -> String {
        json!({
            "Filter": self.filter.value(),
            "Search": self.search,
            "Category": self.category,
            "IptvGroup": self.iptv_group,
            "ScrollOffset": self.scroll_offset,
            "IptvSource": self.iptv_source,
        })
        .to_string()
    }

    /// Whether anything narrows the list besides the search.
    pub fn summary(&self, source: ListSource, sources: &[IptvSource], categories: &[Category]) -> Vec<String> {
        let mut parts = Vec::new();
        if self.filter != KindFilter::All {
            parts.push(self.filter.label().to_owned());
        }
        if source != ListSource::Satellite {
            if let Some(id) = self.iptv_source {
                parts.push(
                    sources
                        .iter()
                        .find(|s| s.id == id)
                        .map_or_else(|| t("Playlist").to_owned(), |s| crate::i18n::t_owned(&s.name)),
                );
            }
            if let Some(group) = &self.iptv_group {
                parts.push(group_name(Some(group)));
            }
            if !self.countries.is_empty() || !self.languages.is_empty() {
                parts.push(format!("{}/{}", self.countries.len(), self.languages.len()));
            }
        }
        if (source == ListSource::Satellite || source.combined()) && self.category != category_codes::ALL {
            parts.push(category_name(categories, self.category));
        }
        parts
    }
}

pub fn category_name(categories: &[Category], code: i32) -> String {
    categories.iter().find(|c| c.code == code).map_or_else(|| t("All categories").to_owned(), |c| c.name.clone())
}

/// A playlist group as the list names it: the known iptv-org categories translated.
pub fn group_name(group: Option<&str>) -> String {
    const KNOWN: [&str; 32] = [
        "Animation",
        "Auto",
        "Business",
        "Classic",
        "Comedy",
        "Cooking",
        "Culture",
        "Documentary",
        "Education",
        "Entertainment",
        "Family",
        "General",
        "Interactive",
        "Kids",
        "Legislative",
        "Lifestyle",
        "Movies",
        "Music",
        "News",
        "Outdoor",
        "Public",
        "Relax",
        "Religious",
        "Science",
        "Series",
        "Shop",
        "Sports",
        "Travel",
        "Undefined",
        "Weather",
        "Manual channels",
        "",
    ];
    match group {
        None => t("All groups").to_owned(),
        Some("") => t("No group").to_owned(),
        Some(name) if KNOWN.contains(&name) => crate::i18n::t_owned(name),
        Some(name) => name.to_owned(),
    }
}

/// Narrows the list shown, the C# window's ApplyFilter.
pub fn filter(all: &[Row], iptv: &[Row], source: ListSource, view: &ListView) -> Vec<Row> {
    let query = view.search.trim().to_lowercase();
    let internet_axis = view.iptv_source.is_some() || view.iptv_group.is_some();
    let base = if source == ListSource::Mixed && internet_axis { iptv } else { all };
    base.iter()
        .filter(|row| view.filter.accepts(row))
        .filter(|row| view.metadata_accepts(row))
        .filter(|row| {
            let own = row.iptv.as_ref();
            if source == ListSource::Iptv {
                let channel = own.expect("internet rows");
                view.iptv_source.is_none_or(|id| channel.source_id == id)
                    && view.iptv_group.as_ref().is_none_or(|group| &channel.group == group)
            } else if source.combined() && internet_axis {
                own.is_some_and(|channel| {
                    view.iptv_source.is_none_or(|id| channel.source_id == id)
                        && view.iptv_group.as_ref().is_none_or(|group| &channel.group == group)
                })
            } else if view.category != category_codes::ALL {
                (!source.combined() || own.is_none()) && row.categories().contains(&view.category)
            } else {
                true
            }
        })
        .filter(|row| query.is_empty() || row.name.to_lowercase().contains(&query))
        .cloned()
        .collect()
}

/// Everything the window lists, read in one go off the window's thread.
#[derive(Clone, Default)]
pub struct Lists {
    pub satellite: Vec<Row>,
    pub iptv: Vec<Row>,
    /// Every internet channel, hidden ones too: a list of one's own may hold one.
    pub every_iptv: Vec<IptvChannel>,
    pub mixed: Vec<Row>,
    pub custom: Vec<Row>,
    pub sources: Vec<IptvSource>,
    pub custom_lists: Vec<CustomList>,
    pub categories: Vec<Category>,
    pub satellites: HashMap<i32, Satellite>,
    pub satellite_guide: HashMap<u16, NowNext>,
    pub iptv_guide: HashMap<(i64, String), IptvNowNext>,
    pub has_catalog: bool,
    pub has_store: bool,
    /// The paired server whose list stands in for this PC's own, with its name.
    pub network_server: Option<(String, String)>,
    /// The country whose internet channels come first: the one chosen, else the one the list looks like.
    pub preferred_country: String,
}

impl Lists {
    /// The rows of the list a source shows.
    pub fn rows(&self, source: ListSource) -> &[Row] {
        match source {
            ListSource::Satellite => &self.satellite,
            ListSource::Iptv => &self.iptv,
            ListSource::Mixed => &self.mixed,
            ListSource::Custom => &self.custom,
        }
    }

    /// The programme on air, "21:00-22:00  Title", the satellite guide first and the playlist's after it.
    pub fn now_line(&self, row: &Row, source: ListSource, offset: FixedOffset) -> String {
        if let Some(channel) = &row.satellite {
            if let Some(now) = self.satellite_guide.get(&channel.service_id).and_then(|pair| pair.now.as_ref()) {
                return format!("{}  {}", now.local_range(offset), now.title);
            }
        }
        let internet = row.iptv.as_ref().or(if source.combined() { row.backup.as_ref() } else { None });
        if let Some(channel) = internet.filter(|c| !c.epg_key.is_empty()) {
            if let Some(now) =
                self.iptv_guide.get(&(channel.source_id, channel.epg_key.clone())).and_then(|pair| pair.now.as_ref())
            {
                return format!(
                    "{}-{}  {}",
                    now.start_utc.with_timezone(&offset).format("%H:%M"),
                    now.end_utc.with_timezone(&offset).format("%H:%M"),
                    now.title
                );
            }
        }
        String::new()
    }

    /// How far the programme of `now_line` has run at `now`, from the same guide.
    pub fn now_share(&self, row: &Row, source: ListSource, now: DateTime<Utc>) -> Option<f32> {
        let span = |start: DateTime<Utc>, end: DateTime<Utc>| {
            let total = (end - start).num_seconds().max(1) as f32;
            ((now - start).num_seconds() as f32 / total).clamp(0.0, 1.0)
        };
        if let Some(channel) = &row.satellite {
            if let Some(entry) = self.satellite_guide.get(&channel.service_id).and_then(|pair| pair.now.as_ref()) {
                return Some(span(entry.start_utc, entry.end_utc()));
            }
        }
        let internet = row.iptv.as_ref().or(if source.combined() { row.backup.as_ref() } else { None });
        let channel = internet.filter(|c| !c.epg_key.is_empty())?;
        let entry = self.iptv_guide.get(&(channel.source_id, channel.epg_key.clone())).and_then(|pair| pair.now.as_ref())?;
        Some(span(entry.start_utc, entry.end_utc))
    }
}

/// A programme for the banner: when it runs and what it is.
#[derive(Clone, Debug, PartialEq)]
pub struct Programme {
    pub start: DateTime<Utc>,
    pub end: DateTime<Utc>,
    pub title: String,
}

/// The banner's two lines and the programme's progress from a channel's schedule.
pub fn banner_lines(schedule: &[Programme], now: DateTime<Utc>, offset: FixedOffset) -> (String, String, Option<f32>) {
    let on_air = schedule
        .iter()
        .filter(|p| now >= p.start && now < p.end)
        .max_by_key(|p| p.start);
    let next = schedule.iter().find(|p| p.start > now);
    let now_line = on_air.map_or_else(String::new, |p| {
        format!("{}-{}  {}", p.start.with_timezone(&offset).format("%H:%M"), p.end.with_timezone(&offset).format("%H:%M"), p.title)
    });
    let next_line = next.map_or_else(String::new, |p| {
        format!("{}  {}  {}", t("Next"), p.start.with_timezone(&offset).format("%H:%M"), p.title)
    });
    let progress = on_air.map(|p| {
        let total = (p.end - p.start).num_seconds().max(1) as f32;
        ((now - p.start).num_seconds() as f32 / total).clamp(0.0, 1.0)
    });
    (now_line, next_line, progress)
}

/// The receiver's programme times are the broadcast's, in UTC; shown with the user's offset.
pub fn broadcast_local(time: &str, offset_minutes: i32) -> String {
    let mut parts = time.trim().split(':');
    let (Some(h), Some(m)) = (parts.next(), parts.next()) else { return time.to_owned() };
    let (Ok(h), Ok(m)) = (h.parse::<i32>(), m.parse::<i32>()) else { return time.to_owned() };
    if !(0..24).contains(&h) || !(0..60).contains(&m) {
        return time.to_owned();
    }
    let total = (h * 60 + m + offset_minutes).rem_euclid(24 * 60);
    format!("{:02}:{:02}", total / 60, total % 60)
}

pub fn offset_of(minutes: i32) -> FixedOffset {
    FixedOffset::east_opt(minutes.clamp(-14 * 60, 14 * 60) * 60).unwrap_or_else(|| FixedOffset::east_opt(0).unwrap())
}

/// The internet rows: the visible channels, numbered from one in the store's order.
pub fn iptv_rows(every: &[IptvChannel]) -> Vec<Row> {
    let mut number = 0;
    every
        .iter()
        .filter(|channel| !channel.hidden && !channel.group_hidden)
        .map(|channel| {
            number += 1;
            Row::from_iptv(channel.clone(), number)
        })
        .collect()
}

/// The mixed list: satellite rows at their numbers (or the mixed list's own), carrying their internet
/// source, then the internet channels no satellite channel takes, by the numbers given them.
pub fn mixed_rows(
    satellite: &[Row],
    iptv: &[Row],
    assignments: &HashMap<String, Option<IptvChannel>>,
    members: &[String],
    numbers: &HashMap<String, i32>,
) -> Vec<Row> {
    let mut rows = Vec::with_capacity(satellite.len() + members.len());
    for row in satellite {
        let number = numbers.get(&row.key).copied().unwrap_or(row.number);
        let mut copy = row.numbered(number);
        copy.backup = assignments.get(&row.key).cloned().flatten();
        rows.push(copy);
    }
    for row in iptv.iter().filter(|row| members.contains(&row.key)) {
        rows.push(row.numbered(numbers.get(&row.key).copied().unwrap_or(0)));
    }
    rows.sort_by_key(|row| (row.number <= 0, row.number));
    rows
}

/// Stands for the satellite of a paired server's channels.
pub const NETWORK_SATELLITE_ID: i32 = -2;

/// A paired server's list as rows: each channel given a service id of its own, odd and the same each time.
pub fn network_rows(store: &ShareClientStore, server_id: &str) -> Vec<Row> {
    use sha2::{Digest, Sha256};
    let (_, list) = store.channels(server_id);
    let favourites = store.favourites(server_id);
    let mut used = std::collections::HashSet::new();
    let mut rows = Vec::with_capacity(list.len());
    for shared in list.iter() {
        // 32768 odd ids in all: past them the search below would never end.
        if used.len() >= 16_000 {
            break;
        }
        let hash = Sha256::digest(shared.key.as_bytes());
        let mut id = u16::from_le_bytes([hash[0], hash[1]]) | 1;
        while !used.insert(id) {
            id = id.wrapping_add(2);
        }
        // "<satellite>:<frequency>:<polarisation>:<symbol rate>", read from the end.
        let parts: Vec<&str> = shared.carrier.split(':').collect();
        let (frequency, polarisation, symbol_rate) = if parts.len() >= 3 {
            let n = parts.len();
            (
                parts[n - 3].parse().unwrap_or(0),
                parts[n - 2].chars().next().map_or(' ', |c| c.to_ascii_uppercase()),
                parts[n - 1].parse().unwrap_or(0),
            )
        } else {
            (0, ' ', 0)
        };
        let channel = Channel {
            number: shared.number,
            position: -1,
            satellite_id: NETWORK_SATELLITE_ID,
            service_id: id,
            pmt_pid: 0x1fff,
            video_pid: 0x1fff,
            audio_pid: 0x1fff,
            teletext_pid: 0x1fff,
            ca_system_id: 0,
            ca_pid: 0x1fff,
            has_video: !shared.radio,
            has_audio: true,
            scrambled: shared.scrambled,
            favourite: favourites.contains(&shared.key),
            categories: String::new(),
            name: shared.name.clone(),
            transponder: alptra_engine::catalog::Transponder {
                satellite_id: NETWORK_SATELLITE_ID,
                position: -1,
                frequency_mhz: frequency,
                symbol_rate_ksps: symbol_rate,
                polarisation,
            },
        };
        let mut row = Row::from_satellite(channel);
        row.network = Some(WantedChannel {
            list_server_id: Some(server_id.to_owned()),
            key: Some(shared.key.clone()),
            orbital: shared.orbital,
            sid: shared.sid,
            tune: None,
        });
        rows.push(row);
    }
    rows
}

/// A list of one's own: its keys in order, numbered from one; a channel gone from its own list is left out.
pub fn custom_rows(
    keys: &[String],
    satellite: &[Row],
    every_iptv: &[IptvChannel],
    assignments: &HashMap<String, Option<IptvChannel>>,
) -> Vec<Row> {
    let mut rows = Vec::with_capacity(keys.len());
    for key in keys {
        if let Some(own) = satellite.iter().find(|row| &row.key == key) {
            let mut copy = own.numbered(rows.len() as i32 + 1);
            copy.backup = assignments.get(key).cloned().flatten();
            rows.push(copy);
        } else if let Some(channel) =
            every_iptv.iter().find(|channel| &channel_keys::iptv(channel.source_id, &channel.name) == key)
        {
            rows.push(Row::from_iptv(channel.clone(), rows.len() as i32 + 1));
        }
    }
    rows
}

/// Reads both stores and builds the list, writing only what the C# window writes: the guessed home country
/// and the mixed list's new numbers. `list_server`: the connected paired server whose list stands in.
pub fn load(source: ListSource, custom_list: i64, list_server: Option<String>, now: DateTime<Utc>) -> Lists {
    use alptra_engine::catalog::categories::CategoryEditor;
    use alptra_engine::catalog::ChannelCatalog;
    use alptra_engine::iptv::store::IptvKeys;

    let mut lists = Lists::default();
    let catalog = match ChannelCatalog::open(None) {
        Ok(catalog) => Some(catalog),
        Err(e) => {
            log::warn!("channel catalog unreadable: {e}");
            None
        }
    };
    let store = match IptvStore::open(None) {
        Ok(store) => Some(store),
        Err(e) => {
            log::warn!("iptv store unreadable: {e}");
            None
        }
    };
    let mut satellite_channels: Vec<Channel> = Vec::new();
    if let Some(catalog) = &catalog {
        lists.has_catalog = true;
        satellite_channels = catalog.channels().unwrap_or_else(|e| {
            log::warn!("channels unreadable: {e}");
            Vec::new()
        });
        let mut ids: Vec<i32> = satellite_channels.iter().map(|c| c.satellite_id).collect();
        ids.sort_unstable();
        ids.dedup();
        for id in &ids {
            if let Ok(Some(satellite)) = catalog.satellite(*id) {
                lists.satellites.insert(*id, satellite);
            }
        }
        lists.categories = CategoryEditor::open(None)
            .and_then(|editor| editor.categories_of_all(&ids))
            .unwrap_or_else(|e| {
                log::warn!("categories failed: {e}");
                Vec::new()
            });
        lists.satellite_guide = catalog.now_next(now).unwrap_or_default();
    }
    lists.satellite = satellite_channels.iter().cloned().map(Row::from_satellite).collect();
    // No channels of its own: the list of a paired server that is on and has one, a connected one first.
    if lists.satellite.is_empty() {
        let store = super::settings::sharing::share_client_store();
        let has_list = |id: &str| !store.channels(id).1.is_empty();
        let enabled = store.enabled();
        let wanted = list_server.and_then(|id| enabled.iter().find(|s| s.id == id && has_list(&s.id)).cloned());
        if let Some(server) = wanted.or_else(|| enabled.into_iter().find(|s| has_list(&s.id))) {
            lists.satellite = network_rows(&store, &server.id);
            log::info!("channel list: {} channels of {}", lists.satellite.len(), server.name);
            lists.network_server = Some((server.id, server.name));
        }
    }

    if let Some(store) = &store {
        lists.has_store = true;
        lists.sources = store.sources().unwrap_or_default();
        lists.every_iptv = store.channels().unwrap_or_else(|e| {
            log::warn!("iptv channels failed: {e}");
            Vec::new()
        });
        lists.iptv = iptv_rows(&lists.every_iptv);
        lists.custom_lists = store.custom_lists().unwrap_or_default();
        lists.iptv_guide = store.now_next(now).unwrap_or_default();
        lists.preferred_country = store
            .get_text(IptvKeys::PREFERRED_COUNTRY, "")
            .ok()
            .filter(|c| !c.is_empty())
            .or_else(|| store.get_text(IptvKeys::GUESSED_COUNTRY, "").ok())
            .unwrap_or_default();
        log::info!("iptv channels {}", lists.iptv.len());

        if source.combined() {
            let visible: Vec<IptvChannel> = lists.iptv.iter().filter_map(|row| row.iptv.clone()).collect();
            let names: Vec<(String, &str)> =
                lists.satellite.iter().map(|row| (row.key.clone(), row.name.as_str())).collect();
            let chosen = store.backup_choices().unwrap_or_default();
            let preferred = store.get_text(IptvKeys::PREFERRED_COUNTRY, "").unwrap_or_default();
            let guessed_before = store.get_text(IptvKeys::GUESSED_COUNTRY, "").unwrap_or_default();
            let sources = MixedSources::assign(&names, &visible, &chosen, &preferred, &guessed_before);
            if let Some(guessed) = sources.guessed_country().filter(|g| *g != guessed_before) {
                log::info!("mixed list: the satellite list looks {guessed}");
                if let Err(e) = store.set_text(IptvKeys::GUESSED_COUNTRY, guessed) {
                    log::warn!("mixed list: guessed country not kept: {e}");
                }
            }
            let assignments: HashMap<String, Option<IptvChannel>> =
                sources.assignments().iter().map(|(key, a)| (key.clone(), a.backup.clone())).collect();

            if source == ListSource::Mixed {
                let kept = store.mixed_places().unwrap_or_default();
                let members = channel_inventory::mixed_internet(&visible, &sources, &kept);
                let kinds = catalog.as_ref().and_then(|c| c.list_kinds().ok()).unwrap_or_default();
                let numbers = channel_inventory::mixed_numbers(store, &satellite_channels, &visible, &sources, &kinds)
                    .unwrap_or_else(|e| {
                        log::warn!("mixed list: numbers unreadable: {e}");
                        let numbered: Vec<mixed_order::Satellite> = lists
                            .satellite
                            .iter()
                            .map(|row| mixed_order::Satellite::new(row.key.clone(), row.number, false))
                            .collect();
                        mixed_order::number(&numbered, &members, &HashMap::new()).numbers
                    });
                lists.mixed = mixed_rows(&lists.satellite, &lists.iptv, &assignments, &members, &numbers);
                log::info!(
                    "mixed list: {} satellite, {} internet only",
                    lists.satellite.len(),
                    lists.mixed.len() - lists.satellite.len()
                );
            } else {
                let keys = store.custom_list_items(custom_list).unwrap_or_default();
                lists.custom = custom_rows(&keys, &lists.satellite, &lists.every_iptv, &assignments);
                log::info!("list {custom_list}: {} of {} channels shown", lists.custom.len(), keys.len());
            }
        }
    }
    lists
}

/// The programmes the banner reads for a channel: the dish's guide, else the playlist's.
pub fn schedule_of(row: &Row, source: ListSource, from: DateTime<Utc>) -> Vec<Programme> {
    use alptra_engine::catalog::ChannelCatalog;

    let mut programmes = Vec::new();
    if let Some(channel) = &row.satellite {
        if let Ok(catalog) = ChannelCatalog::open(None) {
            if let Ok(entries) = catalog.schedule(channel.service_id, from) {
                programmes = entries
                    .into_iter()
                    .map(|e| Programme { start: e.start_utc, end: e.start_utc + e.duration, title: e.title })
                    .collect();
            }
        }
    }
    if programmes.is_empty() {
        let internet = row.iptv.as_ref().or(if source.combined() { row.backup.as_ref() } else { None });
        if let Some(channel) = internet.filter(|c| !c.epg_key.is_empty()) {
            if let Ok(store) = IptvStore::open(None) {
                if let Ok(entries) = store.schedule(channel.source_id, &channel.epg_key, from) {
                    programmes = entries
                        .into_iter()
                        .map(|p| Programme { start: p.start_utc, end: p.end_utc, title: p.title })
                        .collect();
                }
            }
        }
    }
    programmes
}

#[cfg(test)]
mod tests {
    use super::*;
    use alptra_engine::catalog::Transponder;

    fn satellite(number: i32, sid: u16, name: &str) -> Row {
        Row::from_satellite(Channel {
            number,
            position: number,
            satellite_id: 1,
            service_id: sid,
            pmt_pid: 0,
            video_pid: 0,
            audio_pid: 0,
            teletext_pid: 0,
            ca_system_id: 0,
            ca_pid: 0,
            has_video: sid.is_multiple_of(2),
            has_audio: true,
            scrambled: false,
            favourite: sid == 4,
            categories: if sid == 2 { "5".into() } else { String::new() },
            name: name.into(),
            transponder: Transponder {
                satellite_id: 1,
                position: 0,
                frequency_mhz: 11000,
                symbol_rate_ksps: 30000,
                polarisation: 'H',
            },
        })
    }

    fn internet(source: i64, name: &str, group: &str) -> IptvChannel {
        IptvChannel { source_id: source, name: name.into(), group: group.into(), ..Default::default() }
    }

    #[test]
    fn list_source_round_trips() {
        for source in [ListSource::Satellite, ListSource::Iptv, ListSource::Mixed, ListSource::Custom] {
            assert_eq!(ListSource::from_setting(source.setting()), source);
        }
        assert_eq!(ListSource::from_setting(9), ListSource::Satellite);
        assert!(ListSource::Custom.combined() && !ListSource::Iptv.combined());
    }

    #[test]
    fn view_state_reads_what_csharp_writes() {
        let json = r#"{"Filter":"radio","Search":"trt","Category":5,"IptvGroup":null,"ScrollOffset":120.5,"IptvSource":7}"#;
        let view = ListView::from_json(json).unwrap();
        assert_eq!(view.filter, KindFilter::Radio);
        assert_eq!(view.search, "trt");
        assert_eq!(view.category, 5);
        assert_eq!(view.iptv_group, None);
        assert_eq!(view.iptv_source, Some(7));
        assert_eq!(ListView::from_json(&view.to_json()).unwrap(), view);
        let odd = ListView::from_json(r#"{"Filter":"odd","ScrollOffset":-3}"#).unwrap();
        assert_eq!(odd.filter, KindFilter::All);
        assert_eq!(odd.scroll_offset, 0.0);
        assert_eq!(odd.category, category_codes::ALL);
        assert!(ListView::from_json("not json").is_none());
    }

    #[test]
    fn view_state_writes_pascal_case_with_nulls() {
        let text = ListView::default().to_json();
        let value: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(value["Filter"], "all");
        assert!(value["IptvGroup"].is_null() && value["IptvSource"].is_null());
        assert_eq!(value["Category"], category_codes::ALL);
    }

    #[test]
    fn kind_and_search_filters() {
        let all = vec![satellite(1, 1, "Radio Bir"), satellite(2, 2, "TRT 1"), satellite(3, 4, "Show TV")];
        let mut view = ListView { filter: KindFilter::Tv, ..Default::default() };
        let names = |rows: Vec<Row>| rows.into_iter().map(|r| r.name).collect::<Vec<_>>();
        assert_eq!(names(filter(&all, &[], ListSource::Satellite, &view)), ["TRT 1", "Show TV"]);
        view.filter = KindFilter::Radio;
        assert_eq!(names(filter(&all, &[], ListSource::Satellite, &view)), ["Radio Bir"]);
        view.filter = KindFilter::Favourites;
        assert_eq!(names(filter(&all, &[], ListSource::Satellite, &view)), ["Show TV"]);
        view.filter = KindFilter::All;
        view.search = " trt ".into();
        assert_eq!(names(filter(&all, &[], ListSource::Satellite, &view)), ["TRT 1"]);
        view.search.clear();
        view.category = 5;
        assert_eq!(names(filter(&all, &[], ListSource::Satellite, &view)), ["TRT 1"]);
    }

    #[test]
    fn internet_axis_in_the_mixed_list_shows_internet_rows_only() {
        let iptv = iptv_rows(&[internet(1, "A News", "News"), internet(2, "B Sport", "Sports")]);
        let mut mixed = vec![satellite(1, 2, "TRT 1")];
        mixed.extend(iptv.iter().cloned());
        let view = ListView { iptv_source: Some(2), ..Default::default() };
        let rows = filter(&mixed, &iptv, ListSource::Mixed, &view);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].name, "B Sport");
        let view = ListView { iptv_group: Some("News".into()), ..Default::default() };
        assert_eq!(filter(&iptv, &iptv, ListSource::Iptv, &view)[0].name, "A News");
    }

    #[test]
    fn iptv_rows_skip_hidden_and_number_from_one() {
        let mut hidden = internet(1, "Hidden", "");
        hidden.hidden = true;
        let mut grouped = internet(1, "Grouped", "");
        grouped.group_hidden = true;
        let rows = iptv_rows(&[internet(1, "One", ""), hidden, grouped, internet(1, "Two", "")]);
        assert_eq!(rows.iter().map(|r| (r.number, r.name.as_str())).collect::<Vec<_>>(), [(1, "One"), (2, "Two")]);
        assert_eq!(rows[0].key, "iptv:1:One");
    }

    #[test]
    fn mixed_rows_follow_numbers_and_put_unnumbered_last() {
        let sat = vec![satellite(1, 2, "TRT 1"), satellite(2, 4, "Show TV")];
        let iptv = iptv_rows(&[internet(1, "Extra", ""), internet(1, "Loose", "")]);
        let mut numbers = HashMap::new();
        numbers.insert("sat:1:4".to_owned(), 5);
        numbers.insert("iptv:1:Extra".to_owned(), 1000);
        let backup = internet(1, "TRT 1 HD", "");
        let mut assignments = HashMap::new();
        assignments.insert("sat:1:2".to_owned(), Some(backup.clone()));
        let members = vec!["iptv:1:Extra".to_owned(), "iptv:1:Loose".to_owned()];
        let rows = mixed_rows(&sat, &iptv, &assignments, &members, &numbers);
        assert_eq!(
            rows.iter().map(|r| (r.number, r.name.as_str())).collect::<Vec<_>>(),
            [(1, "TRT 1"), (5, "Show TV"), (1000, "Extra"), (0, "Loose")]
        );
        assert_eq!(rows[0].backup.as_ref().unwrap().name, "TRT 1 HD");
        assert_eq!(rows[1].satellite.as_ref().unwrap().number, 5);
    }

    #[test]
    fn custom_rows_keep_the_list_order() {
        let sat = vec![satellite(7, 2, "TRT 1")];
        let every = vec![internet(3, "Web", "")];
        let keys = vec!["iptv:3:Web".to_owned(), "sat:9:9".to_owned(), "sat:1:2".to_owned()];
        let rows = custom_rows(&keys, &sat, &every, &HashMap::new());
        assert_eq!(rows.iter().map(|r| (r.number, r.name.as_str())).collect::<Vec<_>>(), [(1, "Web"), (2, "TRT 1")]);
    }

    #[test]
    fn initials_of_names() {
        assert_eq!(initials("TRT Haber"), "TH");
        assert_eq!(initials("atv"), "AT");
        assert_eq!(initials("  "), "");
        assert_eq!(initials("- Kanal D"), "KD");
    }

    #[test]
    fn broadcast_times_take_the_offset() {
        assert_eq!(broadcast_local("21:30", 180), "00:30");
        assert_eq!(broadcast_local("01:00", -120), "23:00");
        assert_eq!(broadcast_local("bad", 180), "bad");
    }

    #[test]
    fn banner_lines_from_a_schedule() {
        let at = |h: u32, m: u32| DateTime::parse_from_rfc3339(&format!("2026-01-01T{h:02}:{m:02}:00Z")).unwrap().to_utc();
        let schedule = vec![
            Programme { start: at(18, 0), end: at(19, 0), title: "News".into() },
            Programme { start: at(19, 0), end: at(20, 0), title: "Film".into() },
        ];
        let _turn = crate::i18n::TURN.lock().unwrap_or_else(|e| e.into_inner());
        crate::i18n::set_language(crate::i18n::ENGLISH);
        let (now, next, progress) = banner_lines(&schedule, at(18, 30), offset_of(180));
        assert_eq!(now, "21:00-22:00  News");
        assert_eq!(next, "Next  22:00  Film");
        assert!((progress.unwrap() - 0.5).abs() < 0.01);
        let (now, _, progress) = banner_lines(&schedule, at(21, 0), offset_of(0));
        assert!(now.is_empty() && progress.is_none());
    }

    #[test]
    fn group_names() {
        let _turn = crate::i18n::TURN.lock().unwrap_or_else(|e| e.into_inner());
        crate::i18n::set_language(crate::i18n::ENGLISH);
        assert_eq!(group_name(None), "All groups");
        assert_eq!(group_name(Some("")), "No group");
        assert_eq!(group_name(Some("Somewhere")), "Somewhere");
    }
}
