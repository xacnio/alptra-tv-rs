//! Channel manager changes, run off the UI thread through the same editors and stores as the main window.

use std::collections::{HashMap, HashSet};

use alptra_engine::catalog::categories::CategoryEditor;
use alptra_engine::catalog::editor::ChannelEditor;
use alptra_engine::catalog::writer::CatalogWriter;
use alptra_engine::catalog::{Channel, ChannelCatalog, EditResult};
use alptra_engine::iptv::channel_names::without_country;
use alptra_engine::iptv::store::IptvStore;
use alptra_engine::iptv::{IptvChannel, IptvPlace};
use alptra_engine::lists::{channel_keys, number_plan, order_plan, ManagedChannel};
use anyhow::Result;

use super::table::MovePlace;
use crate::i18n::{f, t};

/// What the manager changed, for the window to read again.
pub mod changes {
    pub const SATELLITE: u8 = 1;
    pub const IPTV: u8 = 2;
    pub const CATEGORIES: u8 = 4;
    pub const LISTS: u8 = 8;
    pub const MIXED: u8 = 16;
}

/// Result of a change: the message to show and the places a move produced, so the table can skip a full reload.
#[derive(Default)]
pub struct Outcome {
    pub said: String,
    pub complete: bool,
    pub satellite_places: HashMap<String, Channel>,
    pub internet_places: HashMap<String, i32>,
    pub list_places: HashMap<String, i32>,
}

impl Outcome {
    pub fn said(text: String) -> Self {
        Self { said: text, ..Default::default() }
    }
}

const OPERATOR_LIST: &str = "This is the operator's list, kept as it is sent. To arrange it yourself, set the operator's list to Customisable in Settings, TKGS.";

fn internet_ids(channels: &[ManagedChannel]) -> Vec<(i64, String)> {
    channels.iter().filter_map(|c| c.iptv.as_ref()).map(|i| (i.source_id, i.name.clone())).collect()
}

pub fn set_favourite(channels: &[ManagedChannel], favourite: bool) -> Result<Outcome> {
    let satellite: Vec<&Channel> = channels.iter().filter_map(|c| c.satellite_channel.as_ref()).collect();
    let internet = internet_ids(channels);
    if !satellite.is_empty() {
        let writer = CatalogWriter::open(None)?;
        for channel in satellite {
            writer.set_favourite(channel.satellite_id, channel.service_id, favourite)?;
        }
    }
    if !internet.is_empty() {
        IptvStore::open(None)?.set_favourites(internet.iter().map(|(s, n)| (*s, n.as_str())), favourite)?;
    }
    let template = if favourite { "{0} channels marked as favourites." } else { "{0} channels no longer favourites." };
    Ok(Outcome::said(f(template, &[&channels.len()])))
}

pub fn set_hidden(internet: &[(i64, String)], hidden: bool) -> Result<Outcome> {
    IptvStore::open(None)?.set_channels_hidden(internet.iter().map(|(s, n)| (*s, n.as_str())), hidden)?;
    let template = if hidden { "{0} internet channels hidden." } else { "{0} internet channels shown." };
    Ok(Outcome::said(f(template, &[&internet.len()])))
}

pub fn set_groups_hidden(groups: &[(i64, String)], hidden: bool) -> Result<Outcome> {
    let store = IptvStore::open(None)?;
    let mut sources: Vec<i64> = groups.iter().map(|(s, _)| *s).collect();
    sources.dedup();
    let mut done: HashSet<i64> = HashSet::new();
    for source in sources {
        if !done.insert(source) {
            continue;
        }
        let titles: Vec<&str> = groups.iter().filter(|(s, _)| *s == source).map(|(_, g)| g.as_str()).collect();
        store.set_groups_hidden(source, &titles, hidden)?;
    }
    let template = if hidden { "{0} groups hidden." } else { "{0} groups shown." };
    Ok(Outcome::said(f(template, &[&groups.len()])))
}

/// Removes one at a time from the bottom up, re-reading each time: a removal renumbers the rows after it.
pub fn remove_satellite(keys: HashSet<String>) -> Result<Outcome> {
    let catalog = ChannelCatalog::open(None)?;
    let mut editor = ChannelEditor::open(None)?;
    let mut keys = keys;
    let mut removed = 0;
    let mut last = EditResult::Ok;
    for _ in 0..keys.len() {
        let channel = catalog
            .channels()?
            .into_iter()
            .filter(|c| keys.contains(&channel_keys::satellite(c.satellite_id, c.service_id)))
            .max_by_key(|c| c.position);
        let Some(channel) = channel else { break };
        last = editor.remove(&channel)?;
        if last != EditResult::Ok {
            break;
        }
        keys.remove(&channel_keys::satellite(channel.satellite_id, channel.service_id));
        removed += 1;
    }
    Ok(Outcome::said(if last == EditResult::NotAllowed {
        t(OPERATOR_LIST).to_owned()
    } else {
        f("{0} channels removed from the list.", &[&removed])
    }))
}

pub fn set_category(channels: &[Channel], code: i32, file: bool) -> Result<Outcome> {
    let editor = CategoryEditor::open(None)?;
    let mut changed = 0;
    for channel in channels {
        if editor.toggle(channel, code)? == EditResult::Ok {
            changed += 1;
        }
    }
    let full = channels.len() - changed;
    let template =
        if file { "{0} channels filed under the category." } else { "{0} channels taken out of the category." };
    let said = f(template, &[&changed]);
    Ok(Outcome::said(if full > 0 {
        format!("{said} {}", f("{0} could not be, with eight categories already.", &[&full]))
    } else {
        said
    }))
}

/// Moves satellite channels within their satellite's list; the new order is computed and committed once.
/// An operator's list keeps its numbers where possible; moved channels take a free number at their new place.
pub fn move_satellite(
    chosen: &[ManagedChannel],
    place: MovePlace,
    anchor: Option<&ManagedChannel>,
    number: Option<i32>,
    outcome: &mut Outcome,
) -> Result<(String, bool)> {
    let catalog = ChannelCatalog::open(None)?;
    let mut editor = ChannelEditor::open(None)?;
    let key_of = |c: &Channel| channel_keys::satellite(c.satellite_id, c.service_id);
    let all_channels = catalog.channels()?;
    let (mut moves, mut left) = (0usize, 0usize);
    let mut satellites: Vec<i32> = Vec::new();
    for channel in chosen {
        let id = channel.satellite_channel.as_ref().map_or(0, |c| c.satellite_id);
        if !satellites.contains(&id) {
            satellites.push(id);
        }
    }
    for satellite in satellites {
        let group: Vec<&ManagedChannel> =
            chosen.iter().filter(|c| c.satellite_channel.as_ref().is_some_and(|s| s.satellite_id == satellite)).collect();
        if !editor.can_edit(satellite)? {
            return Ok((t(OPERATOR_LIST).to_owned(), false));
        }
        let block: Vec<&Channel> = all_channels.iter().filter(|c| c.satellite_id == satellite).collect();
        let mut by_key: HashMap<String, &Channel> = HashMap::new();
        for channel in &block {
            by_key.entry(key_of(channel)).or_insert(channel);
        }
        let keys: Vec<String> = group.iter().map(|c| c.key.clone()).filter(|k| by_key.contains_key(k)).collect();
        left += group.len() - keys.len();
        if keys.is_empty() {
            continue;
        }
        let before: Option<String> = match place {
            MovePlace::Top => block.first().map(|c| key_of(c)),
            MovePlace::BeforeRow => match anchor.and_then(|a| a.satellite_channel.as_ref()) {
                Some(target) if target.satellite_id == satellite => Some(key_of(target)),
                _ => {
                    left += keys.len();
                    continue;
                }
            },
            MovePlace::BeforeNumber => block.iter().find(|c| number.is_some_and(|n| c.number >= n)).map(|c| key_of(c)),
            MovePlace::Bottom => None,
        };

        if editor.uses_tkgs_order(satellite)? {
            let entries: Vec<number_plan::Entry> =
                by_key.values().map(|c| number_plan::Entry::new(key_of(c), c.number, false)).collect();
            let at_number = if place == MovePlace::BeforeNumber { number } else { None };
            let numbers = number_plan::place(&entries, &keys, before.as_deref(), at_number);
            // Table numbers include the display offset of a second satellite list; the operator list stores its own.
            let own: HashMap<u16, i32> = match catalog.satellite(satellite)? {
                Some(dish) => {
                    let mut own = HashMap::new();
                    for c in catalog.channels_of(&dish)? {
                        own.entry(c.service_id).or_insert(c.number);
                    }
                    own
                }
                None => HashMap::new(),
            };
            let offset = by_key
                .values()
                .find(|c| own.get(&c.service_id).copied().unwrap_or(0) > 0)
                .map_or(0, |sample| sample.number - own[&sample.service_id]);
            let changed: HashMap<u16, i32> = numbers
                .iter()
                .filter(|(key, given)| by_key[*key].number != **given)
                .map(|(key, given)| (by_key[key].service_id, (given - offset).max(0)))
                .collect();
            let result = if changed.is_empty() { EditResult::Ok } else { editor.apply_numbers(satellite, &changed)? };
            if result != EditResult::Ok {
                log::info!("channel manager: move stopped: {result:?}");
                left += keys.len();
                continue;
            }
            for (key, given) in &numbers {
                if by_key[key].number != *given {
                    let mut moved = by_key[key].clone();
                    moved.number = *given;
                    outcome.satellite_places.insert(key.clone(), moved);
                }
            }
            moves += changed.len();
            continue;
        }

        let order: Vec<String> = block.iter().map(|c| key_of(c)).collect();
        let wanted = order_plan::place(&order, keys.iter().cloned(), before.as_ref());
        let service_ids: Vec<u16> = wanted.iter().map(|k| by_key[k].service_id).collect();
        let applied = editor.apply_order(satellite, &service_ids)?;
        if applied != EditResult::Ok {
            log::info!("channel manager: move stopped: {applied:?}");
            left += keys.len();
            continue;
        }
        for (i, key) in wanted.iter().enumerate() {
            if *key == order[i] {
                continue;
            }
            let mut owner = by_key[key].clone();
            owner.number = block[i].number;
            owner.position = block[i].position;
            outcome.satellite_places.insert(key.clone(), owner);
            moves += 1;
        }
    }
    let said = f("{0} satellite channels renumbered.", &[&moves]);
    let said = if left > 0 {
        format!("{said} {}", f("{0} could not go there: a channel moves within its own satellite's list.", &[&left]))
    } else {
        said
    };
    Ok((said, left == 0))
}

/// Moves internet channels anywhere in the IPTV list, regardless of group or playlist.
pub fn move_internet(
    chosen: &[ManagedChannel],
    visible: &[(i32, Option<IptvChannel>)],
    numbers_before: &HashMap<String, i32>,
    place: MovePlace,
    anchor: Option<&ManagedChannel>,
    number: Option<i32>,
    outcome: &mut Outcome,
) -> Result<(String, bool)> {
    let target_iptv: Option<IptvChannel>;
    let target_is_satellite;
    match place {
        MovePlace::BeforeRow => {
            target_iptv = anchor.and_then(|a| a.iptv.clone());
            target_is_satellite = anchor.is_some_and(|a| a.satellite_channel.is_some());
        }
        MovePlace::BeforeNumber => {
            target_iptv = visible.iter().find(|(n, _)| number.is_some_and(|w| *n >= w)).and_then(|(_, c)| c.clone());
            target_is_satellite = false;
        }
        _ => {
            target_iptv = None;
            target_is_satellite = false;
        }
    }
    // In a mixed table, a place among the satellite channels means the top of the IPTV list.
    let at = match place {
        MovePlace::Top => IptvPlace::Top,
        MovePlace::BeforeRow | MovePlace::BeforeNumber if target_iptv.is_some() => IptvPlace::Before,
        MovePlace::BeforeRow if target_is_satellite => IptvPlace::Top,
        _ => IptvPlace::Bottom,
    };
    let store = IptvStore::open(None)?;
    let names = internet_ids(chosen);
    let anchor_id = target_iptv.as_ref().map(|c| (c.source_id, c.name.clone()));
    if !store.place_in_list(&names, at, anchor_id.as_ref())? {
        return Ok((t("Nothing to change.").to_owned(), false));
    }
    let mut at = 0;
    for channel in store.channels()? {
        if channel.hidden || channel.group_hidden {
            continue;
        }
        let key = channel_keys::iptv(channel.source_id, &channel.name);
        at += 1;
        if numbers_before.get(&key).copied().unwrap_or(0) != at {
            outcome.internet_places.insert(key, at);
        }
    }
    Ok((f("{0} internet channels moved.", &[&names.len()]), true))
}

/// Saves the mixed list's numbers: the first arrangement stores every channel's number, later ones only changes.
pub fn save_mixed(every_own: Vec<(String, i32)>, changed: Vec<(String, i32)>, moved: usize, stayed: usize) -> Result<Outcome> {
    let store = IptvStore::open(None)?;
    if store.mixed_places()?.is_empty() {
        store.set_mixed_places(every_own)?;
    } else {
        store.set_mixed_places(changed)?;
    }
    let said = f("{0} channels moved.", &[&moved]);
    let said = if stayed > 0 {
        format!(
            "{said} {}",
            f("{0} stayed: the operator's list is on Automatic, and its channels keep the operator's numbers.", &[&stayed])
        )
    } else {
        said
    };
    Ok(Outcome { said, complete: true, ..Default::default() })
}

pub fn set_in_mixed(keys: &[String], inside: bool, numbers: Vec<(String, i32)>, added: Vec<(String, i32)>) -> Result<Outcome> {
    let store = IptvStore::open(None)?;
    if inside {
        // Store the current list too; otherwise its own numbers would be recomputed.
        if store.mixed_places()?.is_empty() {
            store.set_mixed_places(numbers)?;
        }
        store.set_mixed_places(added)?;
        return Ok(Outcome::said(f("{0} channels put in the list.", &[&keys.len()])));
    }
    store.remove_mixed_places(keys)?;
    Ok(Outcome::said(f("{0} channels taken out of the list.", &[&keys.len()])))
}

pub fn reset_order(mixed: bool) -> Result<Outcome> {
    let store = IptvStore::open(None)?;
    if mixed {
        store.clear_mixed_places()?;
        Ok(Outcome::said(t("The list is put together by itself again.").to_owned()))
    } else {
        store.clear_list_order()?;
        Ok(Outcome::said(t("The IPTV list is in its playlists' order again.").to_owned()))
    }
}

pub fn move_in_list(
    list: i64,
    keys: &[String],
    at: IptvPlace,
    anchor: Option<&str>,
    previous: &HashMap<String, i32>,
) -> Result<Outcome> {
    let store = IptvStore::open(None)?;
    if !store.place_in_custom_list(list, keys, at, anchor)? {
        return Ok(Outcome::said(t("Nothing to change.").to_owned()));
    }
    let mut outcome = Outcome { said: f("{0} channels moved in the list.", &[&keys.len()]), complete: true, ..Default::default() };
    for (i, key) in store.custom_list_items(list)?.into_iter().enumerate() {
        let at = i as i32 + 1;
        if previous.get(&key).copied().unwrap_or(0) != at {
            outcome.list_places.insert(key, at);
        }
    }
    Ok(outcome)
}

pub fn set_in_list(list: i64, name: &str, keys: &[String], add: bool) -> Result<Outcome> {
    let store = IptvStore::open(None)?;
    Ok(Outcome::said(if add {
        f("{0} channels added to {1}.", &[&store.add_to_custom_list(list, keys)?, &name])
    } else {
        f("{0} channels taken out of {1}.", &[&store.remove_from_custom_list(list, keys)?, &name])
    }))
}

pub fn new_list(name: &str, keys: &[String]) -> Result<Outcome> {
    let store = IptvStore::open(None)?;
    let id = store.add_custom_list(name)?;
    store.add_to_custom_list(id, keys)?;
    Ok(Outcome::said(f("List {0} made with {1} channels.", &[&name, &keys.len()])))
}

/// No alias when the name equals the provider's name as the list shows it.
fn alias_for(channel: &IptvChannel, name: &str) -> String {
    if name == without_country(&channel.name) { String::new() } else { name.to_owned() }
}

pub fn rename(channel: &ManagedChannel, name: &str) -> Result<Outcome> {
    if let Some(satellite) = &channel.satellite_channel {
        let mut editor = ChannelEditor::open(None)?;
        return Ok(Outcome::said(match editor.rename(satellite, name)? {
            EditResult::Ok => f("Renamed {0}.", &[&name]),
            EditResult::NotAllowed => t(OPERATOR_LIST).to_owned(),
            EditResult::Failed => t("The change could not be saved.").to_owned(),
        }));
    }
    let Some(iptv) = &channel.iptv else { return Ok(Outcome::default()) };
    let alias = alias_for(iptv, name);
    IptvStore::open(None)?.set_aliases([(iptv.source_id, iptv.name.as_str(), alias.as_str())])?;
    Ok(Outcome::said(if alias.is_empty() {
        t("The provider's name is back.").to_owned()
    } else {
        f("Renamed {0}.", &[&alias])
    }))
}

pub fn replace_in_names(renames: &[(ManagedChannel, String)]) -> Result<Outcome> {
    let mut renamed = 0;
    let mut refused = false;
    let satellite: Vec<&(ManagedChannel, String)> =
        renames.iter().filter(|(c, _)| c.satellite_channel.is_some()).collect();
    if !satellite.is_empty() {
        let mut editor = ChannelEditor::open(None)?;
        for (channel, name) in satellite {
            let result = editor.rename(channel.satellite_channel.as_ref().expect("satellite"), name)?;
            refused |= result == EditResult::NotAllowed;
            if result == EditResult::Ok {
                renamed += 1;
            }
        }
    }
    let aliases: Vec<(i64, String, String)> = renames
        .iter()
        .filter_map(|(c, name)| c.iptv.as_ref().map(|i| (i.source_id, i.name.clone(), alias_for(i, name))))
        .collect();
    if !aliases.is_empty() {
        IptvStore::open(None)?.set_aliases(aliases.iter().map(|(s, n, a)| (*s, n.as_str(), a.as_str())))?;
        renamed += aliases.len();
    }
    let said = f("{0} channels renamed.", &[&renamed]);
    Ok(Outcome::said(if refused { format!("{said} {}", t("The operator's list keeps its names.")) } else { said }))
}

pub fn reset_names(internet: &[(i64, String)]) -> Result<Outcome> {
    IptvStore::open(None)?.set_aliases(internet.iter().map(|(s, n)| (*s, n.as_str(), "")))?;
    Ok(Outcome::said(f("{0} channels have their provider's name back.", &[&internet.len()])))
}

pub fn set_backup(keys: &[String], variant: Option<&IptvChannel>, none: bool) -> Result<Outcome> {
    let store = IptvStore::open(None)?;
    for key in keys {
        store.set_backup_choice(key, variant, none)?;
    }
    Ok(Outcome::said(match variant {
        Some(variant) => f("Internet source: {0}.", &[&variant.name]),
        None if none => f("{0} channels have no internet source.", &[&keys.len()]),
        None => f("{0} channels take their internet source automatically.", &[&keys.len()]),
    }))
}

pub fn save_filter(name: &str, json: &str) -> Result<()> {
    IptvStore::open(None)?.save_filter(name, json)
}

pub fn delete_filter(name: &str) -> Result<()> {
    IptvStore::open(None)?.delete_filter(name)
}
