//! The manager table's data: rows with precomputed columns, sort orders, and the arithmetic of moving rows
//! (drag or remote) before saving.

use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};

use alptra_engine::catalog::Category;
use alptra_engine::lists::{BackupState, ChannelQuery, ChannelSource, ManagedChannel, QualityTag};

use crate::app::rows::group_name;
use crate::i18n::{self, f, t, t_owned};

/// A table row: a channel with its column values and sort keys.
#[derive(Clone, Debug)]
pub struct Entry {
    pub channel: ManagedChannel,
    pub quality_text: String,
    pub subtitle: String,
    pub info_bottom: String,
    pub backup_text: String,
    name_key: String,
    source_key: String,
    group_key: String,
    backup_key: String,
    /// A number shown in place of its own: its number in the list the table is narrowed to, or a preview.
    pub number_override: Option<i32>,
}

impl Entry {
    pub fn new(channel: ManagedChannel, categories: &HashMap<i32, String>) -> Self {
        let source_text = match channel.source {
            ChannelSource::Satellite if !channel.satellite.is_empty() => channel.satellite.clone(),
            ChannelSource::Satellite => t("Satellite").to_owned(),
            ChannelSource::Iptv => t_owned(&channel.playlist),
        };
        let group_text = match channel.source {
            ChannelSource::Iptv => group_name(Some(&channel.group)),
            ChannelSource::Satellite => channel
                .categories
                .iter()
                .map(|code| categories.get(code).cloned().unwrap_or_else(|| code.to_string()))
                .collect::<Vec<_>>()
                .join(", "),
        };
        let country = channel.country.clone().unwrap_or_default();
        let subtitle = [source_text.as_str(), country.as_str(), group_text.as_str()]
            .into_iter()
            .filter(|part| !part.is_empty())
            .collect::<Vec<_>>()
            .join("  ·  ");
        let transponder = channel.transponder();
        let info_bottom = [transponder.as_str(), channel.ca_system.as_str()]
            .into_iter()
            .filter(|part| !part.is_empty())
            .collect::<Vec<_>>()
            .join("  ·  ");
        let backup_text = match channel.backup {
            BackupState::Automatic => channel.backup_name.clone(),
            BackupState::Chosen => format!("✎ {}", channel.backup_name),
            BackupState::ChosenNone => t("None, chosen").to_owned(),
            BackupState::None => "–".to_owned(),
            BackupState::NotApplicable => String::new(),
        };
        Self {
            quality_text: quality_name(channel.quality),
            name_key: channel.name.to_lowercase(),
            source_key: source_text.to_lowercase(),
            group_key: group_text.to_lowercase(),
            backup_key: backup_text.to_lowercase(),
            subtitle,
            info_bottom,
            backup_text,
            channel,
            number_override: None,
        }
    }

    pub fn key(&self) -> &str {
        &self.channel.key
    }

    pub fn display_number(&self) -> i32 {
        self.number_override.unwrap_or(self.channel.number)
    }

    /// Sort key for the number column: the shown number, rows without one last.
    pub fn shown_number(&self) -> i32 {
        match self.display_number() {
            n if n > 0 => n,
            _ => i32::MAX,
        }
    }

    pub fn number_text(&self) -> String {
        match self.display_number() {
            n if n > 0 => n.to_string(),
            _ => "–".to_owned(),
        }
    }

    pub fn info_top(&self) -> &str {
        if self.quality_text.is_empty() { "–" } else { &self.quality_text }
    }

    pub fn backup_tip(&self) -> Option<String> {
        let name = &self.channel.backup_name;
        match self.channel.backup {
            BackupState::Automatic => Some(f("Internet source, automatic: {0}", &[name])),
            BackupState::Chosen => Some(f("Internet source, chosen: {0}", &[name])),
            BackupState::ChosenNone => Some(t("No internet source, chosen").to_owned()),
            BackupState::None => Some(t("No internet source found").to_owned()),
            BackupState::NotApplicable => None,
        }
    }

    /// Numbers the row by a custom list, the mixed list, or otherwise its own list.
    pub fn use_list_number(&mut self, query: &ChannelQuery) {
        self.number_override = list_number(&self.channel, query);
    }
}

pub fn list_number(channel: &ManagedChannel, query: &ChannelQuery) -> Option<i32> {
    match query.custom_list {
        Some(list) => channel.lists.get(&list).copied(),
        None if query.mixed => channel.mixed_number,
        None => None,
    }
}

pub fn quality_name(quality: QualityTag) -> String {
    let mut words = Vec::new();
    for (tag, word) in [
        (QualityTag::UHD, "4K"),
        (QualityTag::FULL_HD, "FHD"),
        (QualityTag::HD, "HD"),
        (QualityTag::SD, "SD"),
        (QualityTag::HEVC, "HEVC"),
        (QualityTag::RAW, "RAW"),
    ] {
        if quality.contains(tag) {
            words.push(word);
        }
    }
    words.join(" · ")
}

pub fn category_names(categories: &[Category]) -> HashMap<i32, String> {
    categories.iter().map(|c| (c.code, c.name.clone())).collect()
}

/// A count as the interface writes large numbers: 17,204 or 17.204.
pub fn grouped(value: usize) -> String {
    let digits = value.to_string();
    let mark = if i18n::language() == i18n::ENGLISH { ',' } else { '.' };
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (i, ch) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(mark);
        }
        out.push(ch);
    }
    out
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SortColumn {
    Number,
    Name,
    Source,
    Country,
    Group,
    Quality,
    Broadcast,
    Backup,
}

pub const SORT_CHOICES: [(SortColumn, &str); 8] = [
    (SortColumn::Number, "Number"),
    (SortColumn::Name, "Name"),
    (SortColumn::Source, "Source"),
    (SortColumn::Country, "Country"),
    (SortColumn::Group, "Group or category"),
    (SortColumn::Quality, "Quality"),
    (SortColumn::Broadcast, "Broadcast"),
    (SortColumn::Backup, "Internet source"),
];

pub fn sort_title(column: SortColumn) -> &'static str {
    SORT_CHOICES.iter().find(|(c, _)| *c == column).map_or("Number", |(_, title)| title)
}

fn source_rank(source: ChannelSource) -> u8 {
    match source {
        ChannelSource::Satellite => 0,
        ChannelSource::Iptv => 1,
    }
}

/// Rows in the requested order, ties broken by name.
pub fn sorted(rows: &[Entry], mut indexes: Vec<usize>, sort: SortColumn, descending: bool, query: &ChannelQuery) -> Vec<usize> {
    let flip = |order: Ordering| if descending { order.reverse() } else { order };
    indexes.sort_by(|&x, &y| {
        let (a, b) = (&rows[x], &rows[y]);
        let first = match sort {
            SortColumn::Name => flip(a.name_key.cmp(&b.name_key)),
            SortColumn::Source => flip(a.source_key.cmp(&b.source_key)),
            SortColumn::Country => flip(a.channel.country.as_deref().unwrap_or("").cmp(b.channel.country.as_deref().unwrap_or(""))),
            SortColumn::Group => flip(a.group_key.cmp(&b.group_key)),
            SortColumn::Quality => flip(a.quality_text.cmp(&b.quality_text)),
            SortColumn::Broadcast => {
                let key = |e: &Entry| e.channel.frequency_mhz as i64 * 10 + e.channel.polarisation as i64;
                flip(key(a).cmp(&key(b)))
            }
            SortColumn::Backup => flip(a.backup_key.cmp(&b.backup_key)),
            SortColumn::Number if query.custom_list.is_some() || query.mixed => flip(a.shown_number().cmp(&b.shown_number())),
            SortColumn::Number => source_rank(a.channel.source).cmp(&source_rank(b.channel.source)).then_with(|| {
                if descending {
                    (a.shown_number() == i32::MAX)
                        .cmp(&(b.shown_number() == i32::MAX))
                        .then(b.shown_number().cmp(&a.shown_number()))
                } else {
                    a.shown_number().cmp(&b.shown_number())
                }
            }),
        };
        first.then_with(|| a.name_key.cmp(&b.name_key))
    });
    indexes
}

/// The numbering a row shares with others: the list the table is narrowed to, a satellite's list, or the IPTV list.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum NumberContext {
    List,
    Satellite(i32),
    Internet,
    Other,
}

pub fn number_context(channel: &ManagedChannel, query: &ChannelQuery) -> NumberContext {
    if query.custom_list.is_some() || query.mixed {
        return NumberContext::List;
    }
    if let Some(satellite) = &channel.satellite_channel {
        return NumberContext::Satellite(satellite.satellite_id);
    }
    if channel.iptv.is_some() { NumberContext::Internet } else { NumberContext::Other }
}

/// The saved number the table shows for a row in the shown list.
pub fn saved_number(channel: &ManagedChannel, query: &ChannelQuery) -> i32 {
    match query.custom_list {
        Some(list) => channel.lists.get(&list).copied().unwrap_or(0),
        None if query.mixed => channel.mixed_number.unwrap_or(0),
        None => channel.number,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MovePlace {
    Top,
    Bottom,
    BeforeRow,
    BeforeNumber,
}

/// Table rows with `moving` taken out and reinserted, in their order, before the anchor.
pub fn arranged(shown: &[usize], moving: &HashSet<usize>, anchor: Option<usize>) -> Vec<usize> {
    let block: Vec<usize> = shown.iter().copied().filter(|i| moving.contains(i)).collect();
    let mut rest: Vec<usize> = shown.iter().copied().filter(|i| !moving.contains(i)).collect();
    let at = anchor.and_then(|a| rest.iter().position(|&i| i == a)).unwrap_or(rest.len());
    rest.splice(at..at, block);
    rest
}

/// The first row from `from` onward that is not being moved.
pub fn next_not_moving(shown: &[usize], from: usize, moving: &HashSet<usize>) -> Option<usize> {
    shown.iter().skip(from).copied().find(|i| !moving.contains(i))
}

/// Whether placing the rows before the anchor leaves the table unchanged.
pub fn would_stay(shown: &[usize], moving: &HashSet<usize>, anchor: Option<usize>) -> bool {
    arranged(shown, moving, anchor) == shown
}

/// How a drop before the anchor is saved, or None if not allowed. The mixed list and custom lists take any
/// order; otherwise a channel stays in its own list: before one of its rows, or after its last row.
pub fn drop_plan(
    rows: &[Entry],
    shown: &[usize],
    query: &ChannelQuery,
    moving: &HashSet<usize>,
    anchor: Option<usize>,
) -> Option<(MovePlace, Option<usize>)> {
    if query.custom_list.is_some() || query.mixed {
        return Some((if anchor.is_none() { MovePlace::Bottom } else { MovePlace::BeforeRow }, anchor));
    }
    let contexts: HashSet<NumberContext> = moving.iter().map(|&i| number_context(&rows[i].channel, query)).collect();
    if let Some(a) = anchor {
        let context = number_context(&rows[a].channel, query);
        if contexts.iter().all(|c| *c == context) {
            return Some((MovePlace::BeforeRow, anchor));
        }
    }
    let end = anchor.and_then(|a| shown.iter().position(|&i| i == a)).unwrap_or(shown.len());
    let previous = shown[..end].iter().rev().copied().find(|i| !moving.contains(i))?;
    let context = number_context(&rows[previous].channel, query);
    contexts.iter().all(|c| *c == context).then_some((MovePlace::Bottom, None))
}

/// Each numbering the block touches, with its numbers before the move.
pub fn context_numbers(rows: &[Entry], shown: &[usize], query: &ChannelQuery, block: &[usize]) -> HashMap<NumberContext, Vec<i32>> {
    let wanted: HashSet<NumberContext> = block.iter().map(|&i| number_context(&rows[i].channel, query)).collect();
    let mut numbers: HashMap<NumberContext, Vec<i32>> = HashMap::new();
    for &i in shown {
        let context = number_context(&rows[i].channel, query);
        if wanted.contains(&context) {
            numbers.entry(context).or_default().push(saved_number(&rows[i].channel, query));
        }
    }
    for list in numbers.values_mut() {
        list.sort_unstable();
    }
    numbers
}

/// Redistributes each touched numbering's numbers in the current table order; nothing is saved.
pub fn preview_numbers(rows: &mut [Entry], shown: &[usize], query: &ChannelQuery, numbers: &HashMap<NumberContext, Vec<i32>>) {
    let mut taken: HashMap<&NumberContext, usize> = HashMap::new();
    for &i in shown {
        let context = number_context(&rows[i].channel, query);
        let Some((key, list)) = numbers.get_key_value(&context) else { continue };
        let at = taken.entry(key).or_insert(0);
        if let Some(&number) = list.get(*at) {
            rows[i].number_override = Some(number);
        }
        *at += 1;
    }
}

/// Moves a block of rows one step up or down past the adjacent row. Returns false at an end.
pub fn step_block(shown: &mut Vec<usize>, block: &[usize], delta: i32) -> bool {
    let Some(start) = block.first().and_then(|first| shown.iter().position(|i| i == first)) else { return false };
    let length = block.len();
    if delta < 0 {
        if start == 0 {
            return false;
        }
        let row = shown.remove(start - 1);
        shown.insert(start + length - 1, row);
    } else {
        let after = start + length;
        if after >= shown.len() {
            return false;
        }
        let row = shown.remove(after);
        shown.insert(start, row);
    }
    true
}

/// The block's table position as a move to save: top, bottom, or before the following row.
pub fn block_place(shown: &[usize], block: &[usize]) -> (MovePlace, Option<usize>) {
    let start = block.first().and_then(|first| shown.iter().position(|i| i == first)).unwrap_or(0);
    let after = start + block.len();
    if start == 0 {
        (MovePlace::Top, None)
    } else if after >= shown.len() {
        (MovePlace::Bottom, None)
    } else {
        (MovePlace::BeforeRow, Some(shown[after]))
    }
}

/// Rows between two table positions, inclusive: a shift-click range.
pub fn range(shown: &[usize], from: usize, to: usize) -> &[usize] {
    let (low, high) = if from <= to { (from, to) } else { (to, from) };
    let high = high.min(shown.len().saturating_sub(1));
    if shown.is_empty() || low > high { &[] } else { &shown[low..=high] }
}

/// Folds Turkish dotted/dotless i and accents for a loose search.
pub fn fold(text: &str) -> String {
    text.chars()
        .map(|ch| match ch {
            'ı' | 'İ' | 'í' | 'ì' | 'î' | 'ï' => 'i',
            'ç' | 'Ç' => 'c',
            'ğ' | 'Ğ' => 'g',
            'ö' | 'Ö' | 'ó' | 'ò' | 'ô' => 'o',
            'ş' | 'Ş' => 's',
            'ü' | 'Ü' | 'ú' | 'ù' | 'û' => 'u',
            'á' | 'à' | 'â' | 'ä' | 'ã' => 'a',
            'é' | 'è' | 'ê' | 'ë' => 'e',
            other => other,
        })
        .flat_map(char::to_lowercase)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use alptra_engine::catalog::{Channel, Transponder};
    use alptra_engine::iptv::IptvChannel;

    fn satellite(satellite_id: i32, service_id: u16, number: i32, name: &str) -> Entry {
        let channel = ManagedChannel {
            source: ChannelSource::Satellite,
            key: format!("sat:{satellite_id}:{service_id}"),
            number,
            name: name.into(),
            satellite_channel: Some(Channel {
                number,
                position: number,
                satellite_id,
                service_id,
                pmt_pid: 0,
                video_pid: 0,
                audio_pid: 0,
                teletext_pid: 0,
                ca_system_id: 0,
                ca_pid: 0,
                has_video: true,
                has_audio: true,
                scrambled: false,
                favourite: false,
                categories: String::new(),
                name: name.into(),
                transponder: Transponder { satellite_id, position: 0, frequency_mhz: 0, symbol_rate_ksps: 0, polarisation: 'H' },
            }),
            ..Default::default()
        };
        Entry::new(channel, &HashMap::new())
    }

    fn internet(name: &str, number: i32) -> Entry {
        let channel = ManagedChannel {
            source: ChannelSource::Iptv,
            key: format!("iptv:1:{name}"),
            number,
            name: name.into(),
            iptv: Some(IptvChannel { source_id: 1, name: name.into(), ..Default::default() }),
            ..Default::default()
        };
        Entry::new(channel, &HashMap::new())
    }

    fn table() -> Vec<Entry> {
        vec![
            satellite(1, 10, 2, "b"),
            internet("x", 1),
            satellite(1, 11, 1, "a"),
            satellite(2, 20, 1, "c"),
            internet("y", 0),
            internet("w", 2),
        ]
    }

    #[test]
    fn by_number_satellite_first_and_numberless_last() {
        let rows = table();
        let query = ChannelQuery::default();
        let order = sorted(&rows, (0..rows.len()).collect(), SortColumn::Number, false, &query);
        assert_eq!(order, vec![2, 3, 0, 1, 5, 4]);
        let down = sorted(&rows, (0..rows.len()).collect(), SortColumn::Number, true, &query);
        assert_eq!(down, vec![0, 2, 3, 5, 1, 4]);
        let names = sorted(&rows, (0..rows.len()).collect(), SortColumn::Name, false, &query);
        assert_eq!(names, vec![2, 0, 3, 5, 1, 4]);
    }

    #[test]
    fn a_block_moves_together_and_back() {
        let mut shown = vec![0, 1, 2, 3, 4];
        let block = [1, 2];
        assert!(step_block(&mut shown, &block, 1));
        assert_eq!(shown, vec![0, 3, 1, 2, 4]);
        assert!(step_block(&mut shown, &block, 1));
        assert!(!step_block(&mut shown, &block, 1));
        assert_eq!(block_place(&shown, &block), (MovePlace::Bottom, None));
        assert!(step_block(&mut shown, &block, -1));
        assert_eq!(block_place(&shown, &block), (MovePlace::BeforeRow, Some(4)));
        for _ in 0..3 {
            step_block(&mut shown, &block, -1);
        }
        assert_eq!(shown, vec![1, 2, 0, 3, 4]);
        assert_eq!(block_place(&shown, &block), (MovePlace::Top, None));
    }

    #[test]
    fn arranging_and_staying() {
        let shown = vec![0, 1, 2, 3];
        let moving: HashSet<usize> = [3, 1].into();
        assert_eq!(arranged(&shown, &moving, Some(0)), vec![1, 3, 0, 2]);
        assert_eq!(arranged(&shown, &moving, None), vec![0, 2, 1, 3]);
        let one: HashSet<usize> = [1].into();
        assert!(would_stay(&shown, &one, Some(2)));
        assert!(!would_stay(&shown, &one, Some(0)));
        assert_eq!(next_not_moving(&shown, 1, &one), Some(2));
    }

    #[test]
    fn drops_stay_in_their_own_list() {
        let rows = table();
        let query = ChannelQuery::default();
        let shown = sorted(&rows, (0..rows.len()).collect(), SortColumn::Number, false, &query);
        // 2 (sat1 #1), 3 (sat2 #1), 0 (sat1 #2), 1 (net #1), 5 (net #2), 4 (net)
        let sat: HashSet<usize> = [0].into();
        assert_eq!(drop_plan(&rows, &shown, &query, &sat, Some(2)), Some((MovePlace::BeforeRow, Some(2))));
        // Before an internet row, after its own satellite's last row: the end of its list.
        assert_eq!(drop_plan(&rows, &shown, &query, &sat, Some(1)), None);
        let net: HashSet<usize> = [4].into();
        assert_eq!(drop_plan(&rows, &shown, &query, &net, None), Some((MovePlace::Bottom, None)));
        assert_eq!(drop_plan(&rows, &shown, &query, &net, Some(0)), None);
        let mixed = ChannelQuery { mixed: true, ..Default::default() };
        assert_eq!(drop_plan(&rows, &shown, &mixed, &net, Some(0)), Some((MovePlace::BeforeRow, Some(0))));
    }

    #[test]
    fn previews_hand_out_the_same_numbers() {
        let mut rows = table();
        let query = ChannelQuery::default();
        let mut shown = sorted(&rows, (0..rows.len()).collect(), SortColumn::Number, false, &query);
        let block = vec![0];
        let numbers = context_numbers(&rows, &shown, &query, &block);
        assert_eq!(numbers[&NumberContext::Satellite(1)], vec![1, 2]);
        // sat1 #2 moved above sat2 #1 and then above sat1 #1.
        step_block(&mut shown, &block, -1);
        step_block(&mut shown, &block, -1);
        preview_numbers(&mut rows, &shown, &query, &numbers);
        assert_eq!(rows[0].display_number(), 1);
        assert_eq!(rows[2].display_number(), 2);
        assert_eq!(rows[3].number_override, None);
    }

    #[test]
    fn ranges_and_texts() {
        let shown = vec![5, 6, 7, 8];
        assert_eq!(range(&shown, 3, 1), &[6, 7, 8]);
        assert_eq!(quality_name(QualityTag::HD | QualityTag::HEVC), "HD · HEVC");
        assert_eq!(fold("TİCARİ Işık"), "ticari isik");
        let _turn = i18n::TURN.lock().unwrap_or_else(|e| e.into_inner());
        i18n::set_language(i18n::ENGLISH);
        assert_eq!(grouped(17204), "17,204");
        assert_eq!(grouped(999), "999");
    }
}
