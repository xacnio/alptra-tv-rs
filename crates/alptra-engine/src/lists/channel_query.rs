//! Channel manager filters. Each part at its default lets everything through; all parts must hold.
//! Saved as JSON, so a part added later reads as its default in an older filter.

use std::collections::BTreeSet;

use icu_normalizer::DecomposingNormalizerBorrowed;
use icu_properties::props::GeneralCategory;
use icu_properties::CodePointMapData;
use serde_json::{Map, Value};

use super::managed_channel::{BackupState, ChannelSource, ManagedChannel, QualityTag};

/// A yes-or-no filter that can also be left alone.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Tri {
    #[default]
    Any,
    Yes,
    No,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum KindFilter {
    #[default]
    Any,
    Tv,
    Radio,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum BackupFilter {
    #[default]
    Any,
    /// A satellite channel with an internet source, found or chosen.
    With,
    /// A satellite channel with none.
    Without,
    /// A satellite channel whose source, or lack of one, was chosen by hand.
    Chosen,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ChannelQuery {
    /// Words, each of which must be in the name, the provider's name, the group, the country or the playlist; a
    /// number is also the channel's number.
    pub text: String,
    /// One source, or None for both.
    pub source: Option<ChannelSource>,
    /// A list of one's own the channels must be in, or None for any.
    pub custom_list: Option<i64>,
    /// The all-channels list: mixed-list channels by their numbers, then the rest (hidden, or a satellite channel's
    /// internet source) unnumbered. Narrows nothing by itself.
    pub mixed: bool,
    pub kind: KindFilter,
    pub favourite: Tri,
    /// Out of the window's list: hidden, or in a hidden group.
    pub hidden: Tri,
    pub scrambled: Tri,
    pub guide: Tri,
    /// Only channels that are in their list more than once, by name.
    pub duplicates: Tri,
    pub backup: BackupFilter,
    /// Country codes; an empty code is the channels filed under none. Empty for all.
    pub countries: BTreeSet<String>,
    /// Playlist groups. Empty for all.
    pub groups: BTreeSet<String>,
    /// Satellite category codes; a channel filed under any of them passes. Empty for all.
    pub categories: BTreeSet<i32>,
    pub satellites: BTreeSet<String>,
    /// As [`ManagedChannel::transponder`] writes them.
    pub transponders: BTreeSet<String>,
    /// 'H', 'V', 'L', 'R'. Empty for all.
    pub polarisations: BTreeSet<char>,
    /// Card systems by name; an empty name is the free channels. Empty for all.
    pub ca_systems: BTreeSet<String>,
    pub playlists: BTreeSet<String>,
    /// A channel with any of these passes; [`QualityTag::NONE`] for all.
    pub qualities: QualityTag,
}

impl ChannelQuery {
    pub fn is_empty(&self) -> bool {
        self.text.trim().is_empty()
            && self.source.is_none()
            && self.custom_list.is_none()
            && !self.mixed
            && self.kind == KindFilter::Any
            && self.favourite == Tri::Any
            && self.hidden == Tri::Any
            && self.scrambled == Tri::Any
            && self.guide == Tri::Any
            && self.duplicates == Tri::Any
            && self.backup == BackupFilter::Any
            && self.countries.is_empty()
            && self.groups.is_empty()
            && self.categories.is_empty()
            && self.satellites.is_empty()
            && self.transponders.is_empty()
            && self.polarisations.is_empty()
            && self.ca_systems.is_empty()
            && self.playlists.is_empty()
            && self.qualities.is_none()
    }

    pub fn matches(&self, channel: &ManagedChannel) -> bool {
        if self.source.is_some_and(|source| channel.source != source) {
            return false;
        }
        if self.custom_list.is_some_and(|list| !channel.lists.contains_key(&list)) {
            return false;
        }
        if self.kind == KindFilter::Tv && channel.is_radio || self.kind == KindFilter::Radio && !channel.is_radio {
            return false;
        }
        if !holds(self.favourite, channel.favourite)
            || !holds(self.hidden, channel.out_of_list())
            || !holds(self.scrambled, channel.scrambled)
            || !holds(self.guide, channel.has_guide)
            || !holds(self.duplicates, channel.copies > 1)
        {
            return false;
        }

        let backup_passes = match self.backup {
            BackupFilter::With => matches!(channel.backup, BackupState::Automatic | BackupState::Chosen),
            BackupFilter::Without => matches!(channel.backup, BackupState::None | BackupState::ChosenNone),
            BackupFilter::Chosen => matches!(channel.backup, BackupState::Chosen | BackupState::ChosenNone),
            BackupFilter::Any => true,
        };
        if !backup_passes {
            return false;
        }

        if !self.countries.is_empty() && !self.countries.contains(channel.country.as_deref().unwrap_or("")) {
            return false;
        }
        if !self.groups.is_empty() && (channel.source != ChannelSource::Iptv || !self.groups.contains(&channel.group)) {
            return false;
        }
        if !self.categories.is_empty() && !channel.categories.iter().any(|code| self.categories.contains(code)) {
            return false;
        }
        if !self.satellites.is_empty() && !self.satellites.contains(&channel.satellite) {
            return false;
        }
        if !self.transponders.is_empty() && !self.transponders.contains(&channel.transponder()) {
            return false;
        }
        if !self.polarisations.is_empty()
            && (channel.frequency_mhz == 0 || !self.polarisations.contains(&channel.polarisation))
        {
            return false;
        }
        if !self.ca_systems.is_empty() && !self.ca_systems.contains(&channel.ca_system) {
            return false;
        }
        if !self.playlists.is_empty()
            && (channel.source != ChannelSource::Iptv || !self.playlists.contains(&channel.playlist))
        {
            return false;
        }
        if !self.qualities.is_none() && !self.qualities.intersects(quality_of(channel)) {
            return false;
        }

        self.matches_text(channel)
    }

    fn matches_text(&self, channel: &ManagedChannel) -> bool {
        let words: Vec<&str> = self.text.split_whitespace().collect();
        if words.is_empty() {
            return true;
        }

        // "TURK" finds "TÜRK" and "Türk"; the dotted and dotless i are folded first.
        let name = loose(&dotless(&channel.name));
        let original = loose(&dotless(&channel.original_name));
        let group = loose(&channel.group);
        let playlist = loose(&channel.playlist);
        let within = |text: &str, word: &str| !text.is_empty() && text.contains(word);

        words.into_iter().all(|word| {
            let folded = loose(&dotless(word));
            within(&name, &folded)
                || within(&original, &folded)
                || within(&group, &folded)
                || within(&playlist, &folded)
                || channel.country.as_deref().is_some_and(|country| equal_ignoring_case(country, word))
                || plain_number(word).is_some_and(|number| {
                    channel.number == number
                        || channel.mixed_number == Some(number)
                        || i64::from(channel.frequency_mhz) == i64::from(number)
                })
        })
    }

    pub fn to_json(&self) -> String {
        let mut json = Map::new();
        // As the other application writes it: every part but those at their default, sets always.
        json.insert("Text".into(), Value::from(self.text.as_str()));
        if let Some(source) = self.source {
            json.insert("Source".into(), Value::from(source.name()));
        }
        if let Some(list) = self.custom_list {
            json.insert("CustomList".into(), Value::from(list));
        }
        if self.mixed {
            json.insert("Mixed".into(), Value::from(true));
        }
        let mut named = |key: &str, value: &'static str, default: bool| {
            if !default {
                json.insert(key.into(), Value::from(value));
            }
        };
        named("Kind", kind_name(self.kind), self.kind == KindFilter::Any);
        named("Favourite", tri_name(self.favourite), self.favourite == Tri::Any);
        named("Hidden", tri_name(self.hidden), self.hidden == Tri::Any);
        named("Scrambled", tri_name(self.scrambled), self.scrambled == Tri::Any);
        named("Guide", tri_name(self.guide), self.guide == Tri::Any);
        named("Duplicates", tri_name(self.duplicates), self.duplicates == Tri::Any);
        named("Backup", backup_name(self.backup), self.backup == BackupFilter::Any);
        json.insert("Countries".into(), Value::from_iter(self.countries.iter().map(String::as_str)));
        json.insert("Groups".into(), Value::from_iter(self.groups.iter().map(String::as_str)));
        json.insert("Categories".into(), Value::from_iter(self.categories.iter().copied()));
        json.insert("Satellites".into(), Value::from_iter(self.satellites.iter().map(String::as_str)));
        json.insert("Transponders".into(), Value::from_iter(self.transponders.iter().map(String::as_str)));
        json.insert("Polarisations".into(), Value::from_iter(self.polarisations.iter().map(char::to_string)));
        json.insert("CaSystems".into(), Value::from_iter(self.ca_systems.iter().map(String::as_str)));
        json.insert("Playlists".into(), Value::from_iter(self.playlists.iter().map(String::as_str)));
        if !self.qualities.is_none() {
            json.insert("Qualities".into(), quality_json(self.qualities));
        }
        // A property the other application writes and never reads.
        if self.is_empty() {
            json.insert("IsEmpty".into(), Value::from(true));
        }
        Value::Object(json).to_string()
    }

    /// A saved filter read back; one that does not read is no filter at all.
    pub fn from_json(json: &str) -> Self {
        serde_json::from_str::<Value>(json).ok().and_then(|value| read_query(&value)).unwrap_or_default()
    }
}

/// The channel's quality words, or [`QualityTag::UNMARKED`] when it has none.
pub fn quality_of(channel: &ManagedChannel) -> QualityTag {
    if channel.quality.is_none() {
        QualityTag::UNMARKED
    } else {
        channel.quality
    }
}

fn holds(wanted: Tri, value: bool) -> bool {
    match wanted {
        Tri::Yes => value,
        Tri::No => !value,
        Tri::Any => true,
    }
}

fn dotless(text: &str) -> String {
    text.replace('ı', "i").replace('İ', "I")
}

/// A text compared without case and without accents: decomposed, its non-spacing marks dropped, lower case.
fn loose(text: &str) -> String {
    let decomposed = DecomposingNormalizerBorrowed::new_nfkd().normalize(text);
    let categories = CodePointMapData::<GeneralCategory>::new();
    decomposed
        .chars()
        .filter(|c| categories.get(*c) != GeneralCategory::NonspacingMark)
        .map(|c| {
            let mut lower = c.to_lowercase();
            match (lower.next(), lower.next()) {
                (Some(single), None) => single,
                _ => c,
            }
        })
        .collect()
}

/// Ordinal comparison ignoring case, one character at a time.
fn equal_ignoring_case(a: &str, b: &str) -> bool {
    let upper = |c: char| {
        let mut upper = c.to_uppercase();
        match (upper.next(), upper.next()) {
            (Some(single), None) => single,
            _ => c,
        }
    };
    a.chars().count() == b.chars().count() && a.chars().zip(b.chars()).all(|(x, y)| upper(x) == upper(y))
}

/// Digits only: no sign, no blanks.
fn plain_number(word: &str) -> Option<i32> {
    if word.is_empty() || !word.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    word.parse().ok()
}

fn tri_name(value: Tri) -> &'static str {
    match value {
        Tri::Any => "Any",
        Tri::Yes => "Yes",
        Tri::No => "No",
    }
}

fn kind_name(value: KindFilter) -> &'static str {
    match value {
        KindFilter::Any => "Any",
        KindFilter::Tv => "Tv",
        KindFilter::Radio => "Radio",
    }
}

fn backup_name(value: BackupFilter) -> &'static str {
    match value {
        BackupFilter::Any => "Any",
        BackupFilter::With => "With",
        BackupFilter::Without => "Without",
        BackupFilter::Chosen => "Chosen",
    }
}

/// Flag names joined by ", ", or the number where a flag has no name.
fn quality_json(value: QualityTag) -> Value {
    let known = QualityTag::NAMED.iter().fold(0, |all, (flag, _)| all | flag.0);
    if value.0 & !known != 0 {
        return Value::from(value.0);
    }
    let names: Vec<&str> =
        QualityTag::NAMED.iter().filter(|(flag, _)| value.contains(*flag)).map(|(_, name)| *name).collect();
    Value::from(names.join(", "))
}

fn read_query(value: &Value) -> Option<ChannelQuery> {
    if value.is_null() {
        return Some(ChannelQuery::default());
    }
    let object = value.as_object()?;
    let mut query = ChannelQuery::default();
    for (key, value) in object {
        match key.as_str() {
            "Text" => query.text = read_nullable(value, |v| v.as_str().map(str::to_owned))?.unwrap_or_default(),
            "Source" => {
                query.source = read_nullable(value, |v| read_enum(v, &ChannelSource::ALL.map(|s| (s, s.name()))))?
            }
            "CustomList" => query.custom_list = read_nullable(value, Value::as_i64)?,
            "Mixed" => query.mixed = value.as_bool()?,
            "Kind" => {
                query.kind =
                    read_enum(value, &[(KindFilter::Any, "Any"), (KindFilter::Tv, "Tv"), (KindFilter::Radio, "Radio")])?
            }
            "Favourite" => query.favourite = read_tri(value)?,
            "Hidden" => query.hidden = read_tri(value)?,
            "Scrambled" => query.scrambled = read_tri(value)?,
            "Guide" => query.guide = read_tri(value)?,
            "Duplicates" => query.duplicates = read_tri(value)?,
            "Backup" => {
                query.backup = read_enum(
                    value,
                    &[
                        (BackupFilter::Any, "Any"),
                        (BackupFilter::With, "With"),
                        (BackupFilter::Without, "Without"),
                        (BackupFilter::Chosen, "Chosen"),
                    ],
                )?
            }
            "Countries" => query.countries = read_set(value, |v| v.as_str().map(str::to_owned))?,
            "Groups" => query.groups = read_set(value, |v| v.as_str().map(str::to_owned))?,
            "Categories" => query.categories = read_set(value, |v| v.as_i64().and_then(|n| i32::try_from(n).ok()))?,
            "Satellites" => query.satellites = read_set(value, |v| v.as_str().map(str::to_owned))?,
            "Transponders" => query.transponders = read_set(value, |v| v.as_str().map(str::to_owned))?,
            "Polarisations" => query.polarisations = read_set(value, read_char)?,
            "CaSystems" => query.ca_systems = read_set(value, |v| v.as_str().map(str::to_owned))?,
            "Playlists" => query.playlists = read_set(value, |v| v.as_str().map(str::to_owned))?,
            "Qualities" => query.qualities = read_qualities(value)?,
            _ => {}
        }
    }
    Some(query)
}

/// Some(None) for a JSON null, None for a value of the wrong kind.
fn read_nullable<T>(value: &Value, read: impl Fn(&Value) -> Option<T>) -> Option<Option<T>> {
    if value.is_null() {
        return Some(None);
    }
    read(value).map(Some)
}

/// A null set reads as an empty one.
fn read_set<T: Ord>(value: &Value, read: impl Fn(&Value) -> Option<T>) -> Option<BTreeSet<T>> {
    if value.is_null() {
        return Some(BTreeSet::new());
    }
    value.as_array()?.iter().map(read).collect()
}

fn read_char(value: &Value) -> Option<char> {
    let text = value.as_str()?;
    let mut chars = text.chars();
    match (chars.next(), chars.next()) {
        (Some(c), None) if c.len_utf16() == 1 => Some(c),
        _ => None,
    }
}

/// An enum by its name in any case, or by its number.
fn read_enum<T: Copy>(value: &Value, names: &[(T, &str)]) -> Option<T> {
    if let Some(number) = value.as_u64() {
        return names.get(usize::try_from(number).ok()?).map(|(value, _)| *value);
    }
    let text = value.as_str()?.trim();
    names.iter().find(|(_, name)| name.eq_ignore_ascii_case(text)).map(|(value, _)| *value)
}

fn read_tri(value: &Value) -> Option<Tri> {
    read_enum(value, &[(Tri::Any, "Any"), (Tri::Yes, "Yes"), (Tri::No, "No")])
}

fn read_qualities(value: &Value) -> Option<QualityTag> {
    if let Some(number) = value.as_u64() {
        return u32::try_from(number).ok().map(QualityTag);
    }
    let mut tags = QualityTag::NONE;
    for part in value.as_str()?.split(',') {
        let part = part.trim();
        if part.eq_ignore_ascii_case("None") {
            continue;
        }
        let (flag, _) = QualityTag::NAMED.iter().find(|(_, name)| name.eq_ignore_ascii_case(part))?;
        tags |= *flag;
    }
    Some(tags)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::iptv::channel_names;
    use crate::lists::channel_inventory::qualities;

    fn satellite(number: i32, name: &str) -> ManagedChannel {
        ManagedChannel {
            source: ChannelSource::Satellite,
            key: format!("sat:1:{number}"),
            number,
            name: name.into(),
            original_name: name.into(),
            satellite: "Turksat 42E".into(),
            frequency_mhz: 11096,
            polarisation: 'H',
            symbol_rate_ksps: 30000,
            quality: qualities::of(name, ""),
            has_guide: number % 2 == 0,
            backup: BackupState::None,
            match_key: channel_names::key(name),
            copies: 1,
            ..Default::default()
        }
    }

    fn internet(number: i32, name: &str, group: &str) -> ManagedChannel {
        ManagedChannel {
            source: ChannelSource::Iptv,
            key: format!("iptv:1:{name}"),
            number,
            name: channel_names::without_country(name),
            original_name: name.into(),
            country: channel_names::country_of(name, group),
            group: group.into(),
            polarisation: ' ',
            playlist: "Provider".into(),
            quality: qualities::of(name, group),
            backup: BackupState::NotApplicable,
            match_key: channel_names::key(name),
            copies: 1,
            ..Default::default()
        }
    }

    fn all() -> Vec<ManagedChannel> {
        vec![
            ManagedChannel { backup: BackupState::Automatic, categories: vec![0], ..satellite(1, "TRT 1 HD") },
            ManagedChannel { backup: BackupState::Chosen, categories: vec![0, 32], ..satellite(2, "ATV HD") },
            ManagedChannel {
                scrambled: true,
                ca_system: "Irdeto".into(),
                categories: vec![48],
                ..satellite(3, "beIN SPORTS 1")
            },
            ManagedChannel {
                is_radio: true,
                backup: BackupState::ChosenNone,
                frequency_mhz: 11054,
                ..satellite(4, "TRT FM")
            },
            ManagedChannel { favourite: true, ..internet(1, "TR • ATV FHD", "TR ✨ Ulusal") },
            internet(2, "TR • Spor Smart HEVC", "TR ✨ HEVC"),
            ManagedChannel { hidden: true, ..internet(0, "DE • Das Erste", "Germany ⭐ Kino") },
            internet(3, "Nowhere TV", "Misc"),
        ]
    }

    fn seen(channels: &[ManagedChannel], query: &ChannelQuery) -> String {
        channels.iter().filter(|c| query.matches(c)).map(|c| c.original_name.as_str()).collect::<Vec<_>>().join(" | ")
    }

    fn set<T: Ord + Clone>(items: &[T]) -> BTreeSet<T> {
        items.iter().cloned().collect()
    }

    fn strings(items: &[&str]) -> BTreeSet<String> {
        items.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn filters_combine() {
        let all = all();
        let q = |query: ChannelQuery| seen(&all, &query);

        assert_eq!(all.iter().filter(|c| ChannelQuery::default().matches(c)).count(), all.len());
        assert!(ChannelQuery::default().is_empty());
        assert!(ChannelQuery { text: "  ".into(), ..Default::default() }.is_empty());

        assert_eq!(q(ChannelQuery { text: "atv hd".into(), ..Default::default() }), "ATV HD | TR • ATV FHD");
        assert_eq!(q(ChannelQuery { text: "erste".into(), ..Default::default() }), "DE • Das Erste");
        assert_eq!(q(ChannelQuery { text: "3".into(), ..Default::default() }), "beIN SPORTS 1 | Nowhere TV");
        assert_eq!(q(ChannelQuery { text: "11054".into(), ..Default::default() }), "TRT FM");
        assert_eq!(q(ChannelQuery { text: "kino".into(), ..Default::default() }), "DE • Das Erste");
        assert_eq!(
            q(ChannelQuery { text: "de".into(), source: Some(ChannelSource::Satellite), ..Default::default() }),
            ""
        );

        assert_eq!(
            q(ChannelQuery { countries: strings(&["TR"]), ..Default::default() }),
            "TR • ATV FHD | TR • Spor Smart HEVC"
        );
        assert_eq!(
            q(ChannelQuery { source: Some(ChannelSource::Iptv), countries: strings(&[""]), ..Default::default() }),
            "Nowhere TV"
        );
        assert_eq!(q(ChannelQuery { kind: KindFilter::Radio, ..Default::default() }), "TRT FM");
        assert_eq!(q(ChannelQuery { scrambled: Tri::Yes, ..Default::default() }), "beIN SPORTS 1");
        assert_eq!(
            q(ChannelQuery {
                ca_systems: strings(&[""]),
                source: Some(ChannelSource::Satellite),
                ..Default::default()
            }),
            "TRT 1 HD | ATV HD | TRT FM"
        );
        assert_eq!(q(ChannelQuery { hidden: Tri::Yes, ..Default::default() }), "DE • Das Erste");
        assert_eq!(q(ChannelQuery { favourite: Tri::Yes, ..Default::default() }), "TR • ATV FHD");
        assert_eq!(q(ChannelQuery { categories: set(&[32, 48]), ..Default::default() }), "ATV HD | beIN SPORTS 1");
        assert_eq!(q(ChannelQuery { transponders: strings(&["11054 H 30000"]), ..Default::default() }), "TRT FM");
        assert_eq!(
            all.iter().filter(|c| ChannelQuery { polarisations: set(&['H']), ..Default::default() }.matches(c)).count(),
            4
        );
        assert_eq!(
            q(ChannelQuery { qualities: QualityTag::HEVC | QualityTag::FULL_HD, ..Default::default() }),
            "TR • ATV FHD | TR • Spor Smart HEVC"
        );
        assert_eq!(
            q(ChannelQuery {
                qualities: QualityTag::UNMARKED,
                source: Some(ChannelSource::Satellite),
                ..Default::default()
            }),
            "beIN SPORTS 1 | TRT FM"
        );
        assert_eq!(q(ChannelQuery { backup: BackupFilter::With, ..Default::default() }), "TRT 1 HD | ATV HD");
        assert_eq!(q(ChannelQuery { backup: BackupFilter::Without, ..Default::default() }), "beIN SPORTS 1 | TRT FM");
        assert_eq!(q(ChannelQuery { backup: BackupFilter::Chosen, ..Default::default() }), "ATV HD | TRT FM");
        assert_eq!(q(ChannelQuery { guide: Tri::Yes, ..Default::default() }), "ATV HD | TRT FM");
        assert_eq!(q(ChannelQuery { groups: strings(&["Misc"]), ..Default::default() }), "Nowhere TV");
    }

    #[test]
    fn text_ignores_case_accents_and_the_turkish_i() {
        let channel =
            ManagedChannel {
                name: "TÜRK Kanalı".into(), original_name: "TÜRK Kanalı".into(), ..Default::default()
            };
        for word in ["turk", "Türk", "KANALI", "kanali", "İ"] {
            assert!(ChannelQuery { text: word.into(), ..Default::default() }.matches(&channel), "{word}");
        }
        assert!(!ChannelQuery { text: "turk spor".into(), ..Default::default() }.matches(&channel));
        assert!(!ChannelQuery { text: "+1".into(), ..Default::default() }
            .matches(&ManagedChannel { number: 1, ..Default::default() }));
    }

    #[test]
    fn a_list_of_ones_own() {
        let mut all = all();
        all[1].lists = [(5, 2)].into_iter().collect();
        all[5].lists = [(5, 1), (6, 1)].into_iter().collect();
        assert_eq!(
            seen(&all, &ChannelQuery { custom_list: Some(5), ..Default::default() }),
            "ATV HD | TR • Spor Smart HEVC"
        );
        assert_eq!(seen(&all, &ChannelQuery { custom_list: Some(7), ..Default::default() }), "");
        let json = ChannelQuery { custom_list: Some(6), ..Default::default() }.to_json();
        assert_eq!(ChannelQuery::from_json(&json).custom_list, Some(6));
    }

    #[test]
    fn saved_and_read_back() {
        let saved = ChannelQuery {
            text: "spor".into(),
            source: Some(ChannelSource::Iptv),
            countries: strings(&["TR", ""]),
            categories: set(&[48]),
            polarisations: set(&['V']),
            qualities: QualityTag::HD | QualityTag::UNMARKED,
            backup: BackupFilter::Chosen,
            hidden: Tri::No,
            ..Default::default()
        };
        let json = saved.to_json();
        assert_eq!(
            json,
            r#"{"Text":"spor","Source":"Iptv","Hidden":"No","Backup":"Chosen","Countries":["","TR"],"Groups":[],"Categories":[48],"Satellites":[],"Transponders":[],"Polarisations":["V"],"CaSystems":[],"Playlists":[],"Qualities":"Hd, Unmarked"}"#
        );
        assert_eq!(ChannelQuery::from_json(&json), saved);
        assert!(ChannelQuery::default().to_json().ends_with(r#""IsEmpty":true}"#));
    }

    #[test]
    fn written_by_the_other_application() {
        let json = r#"{"Text":"","Source":"satellite","Kind":2,"Favourite":"Yes","Countries":null,
            "Polarisations":["H"],"Qualities":"FullHd, Hevc","IsEmpty":false,"Later":{"a":1}}"#;
        let query = ChannelQuery::from_json(json);
        assert_eq!(query.source, Some(ChannelSource::Satellite));
        assert_eq!(query.kind, KindFilter::Radio);
        assert_eq!(query.favourite, Tri::Yes);
        assert_eq!(query.qualities, QualityTag::FULL_HD | QualityTag::HEVC);
        assert_eq!(query.polarisations, set(&['H']));
    }

    #[test]
    fn one_that_does_not_read_is_no_filter() {
        assert!(ChannelQuery::from_json("{nonsense").is_empty());
        assert!(ChannelQuery::from_json("{}").is_empty());
        assert!(ChannelQuery::from_json("null").is_empty());
        assert!(ChannelQuery::from_json(r#"{"Text":"x","Kind":"Nope"}"#).is_empty());
        assert!(ChannelQuery::from_json(r#"{"Text":"x","Polarisations":["HV"]}"#).is_empty());
    }
}
