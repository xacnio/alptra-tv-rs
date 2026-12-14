//! Every channel the channel manager lists, read once from both stores: the satellite list as the window shows
//! it, and every internet channel, hidden ones included, with what the mixed list makes of them.

use std::collections::{HashMap, HashSet};

use anyhow::Result;
use chrono::{DateTime, Utc};

use super::managed_channel::{channel_keys, BackupState, ChannelSource, ManagedChannel, QualityTag};
use super::mixed_order;
use super::mixed_sources::MixedSources;
use crate::catalog::reader::ListKind;
use crate::catalog::{category_codes, Channel, ChannelCatalog};
use crate::iptv::channel_match::ChannelMatch;
use crate::iptv::channel_names;
use crate::iptv::store::{IptvKeys, IptvStore};
use crate::iptv::IptvChannel;

pub struct ChannelInventory {
    channels: Vec<ManagedChannel>,
    mixed: Option<MixedSources>,
}

impl ChannelInventory {
    pub fn channels(&self) -> &[ManagedChannel] {
        &self.channels
    }

    /// The mixed list's sources as they stand; None without an internet store.
    pub fn mixed(&self) -> Option<&MixedSources> {
        self.mixed.as_ref()
    }

    pub fn into_parts(self) -> (Vec<ManagedChannel>, Option<MixedSources>) {
        (self.channels, self.mixed)
    }

    pub fn load(catalog: Option<&ChannelCatalog>, store: Option<&IptvStore>, now: DateTime<Utc>) -> Result<Self> {
        let satellite: Vec<Channel> = match catalog {
            Some(catalog) => catalog.channels()?,
            None => Vec::new(),
        };
        let internet: Vec<IptvChannel> = match store {
            Some(store) => store.channels()?,
            None => Vec::new(),
        };
        // Indexes into `internet`: the channels of the window's list, in its order.
        let shown: Vec<usize> =
            (0..internet.len()).filter(|&i| !internet[i].hidden && !internet[i].group_hidden).collect();
        let visible: Vec<IptvChannel> = shown.iter().map(|&i| internet[i].clone()).collect();

        let mixed = match store {
            Some(store) => {
                let names: Vec<(String, &str)> = satellite
                    .iter()
                    .map(|channel| {
                        (channel_keys::satellite(channel.satellite_id, channel.service_id), channel.name.as_str())
                    })
                    .collect();
                Some(MixedSources::assign(
                    &names,
                    &visible,
                    &store.backup_choices()?,
                    &store.get_text(IptvKeys::PREFERRED_COUNTRY, "")?,
                    &store.get_text(IptvKeys::GUESSED_COUNTRY, "")?,
                ))
            }
            None => None,
        };

        let mut channels = Vec::with_capacity(satellite.len() + internet.len());
        if let Some(catalog) = catalog {
            add_satellite(&mut channels, catalog, &satellite, mixed.as_ref(), now)?;
        }
        if let Some(store) = store {
            add_internet(&mut channels, store, &internet, &shown, now)?;
        }

        let memberships = match store {
            Some(store) => store.custom_list_memberships()?,
            None => HashMap::new(),
        };
        let kinds = match catalog {
            Some(catalog) => catalog.list_kinds()?,
            None => HashMap::new(),
        };
        let mixed_numbers = match (&mixed, store) {
            (Some(mixed), Some(store)) => mixed_numbers(store, &satellite, &visible, mixed, &kinds)?,
            _ => HashMap::new(),
        };

        count_copies(&mut channels);
        for channel in &mut channels {
            let kind = channel.satellite_channel.as_ref().and_then(|own| kinds.get(&own.satellite_id).copied());
            if let Some(lists) = memberships.get(&channel.key) {
                channel.lists = lists.clone();
            }
            channel.mixed_number = mixed_numbers.get(&channel.key).copied();
            channel.pinned = kind.is_some_and(|kind| kind.automatic);
            channel.number_gaps = kind.is_some_and(|kind| kind.operator_list);
        }

        Ok(Self { channels, mixed })
    }
}

/// The mixed list's numbers, the same way the window numbers it; numbers it gives a channel an arranged list did
/// not have yet are kept, so the two agree and a channel pushed out stays where it went.
pub fn mixed_numbers(
    store: &IptvStore,
    satellite: &[Channel],
    visible: &[IptvChannel],
    mixed: &MixedSources,
    kinds: &HashMap<i32, ListKind>,
) -> Result<HashMap<String, i32>> {
    let kept = store.mixed_places()?;
    let numbered: Vec<mixed_order::Satellite> = satellite
        .iter()
        .map(|channel| {
            mixed_order::Satellite::new(
                channel_keys::satellite(channel.satellite_id, channel.service_id),
                channel.number,
                kinds.get(&channel.satellite_id).is_some_and(|kind| kind.automatic),
            )
        })
        .collect();
    let result = mixed_order::number(&numbered, &mixed_internet(visible, mixed, &kept), &kept);
    if !result.placed.is_empty() {
        store.set_mixed_places(result.placed.iter().map(|(key, number)| (key.as_str(), *number)))?;
    }
    Ok(result.numbers)
}

/// The internet channels the mixed list holds as rows of their own: the ones no satellite channel takes as its
/// internet source, and any the user put in it by hand, which is answer enough that they want it there.
pub fn mixed_internet(visible: &[IptvChannel], mixed: &MixedSources, kept: &HashMap<String, i32>) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut keys = Vec::new();
    for channel in visible {
        let key = channel_keys::iptv(channel.source_id, &channel.name);
        if (!mixed.is_covered(channel) || kept.contains_key(&key)) && seen.insert(key.clone()) {
            keys.push(key);
        }
    }
    keys
}

fn add_satellite(
    channels: &mut Vec<ManagedChannel>,
    catalog: &ChannelCatalog,
    satellite: &[Channel],
    mixed: Option<&MixedSources>,
    now: DateTime<Utc>,
) -> Result<()> {
    let guide = catalog.now_next(now)?;
    let mut satellites: HashMap<i32, String> = HashMap::new();
    for channel in satellite {
        let satellite_name = match satellites.get(&channel.satellite_id) {
            Some(name) => name.clone(),
            None => {
                let name = catalog.satellite(channel.satellite_id)?.map(|found| found.name).unwrap_or_default();
                satellites.insert(channel.satellite_id, name.clone());
                name
            }
        };

        let key = channel_keys::satellite(channel.satellite_id, channel.service_id);
        let assignment = mixed.and_then(|mixed| mixed.assignments().get(&key));
        channels.push(ManagedChannel {
            source: ChannelSource::Satellite,
            key,
            number: channel.number,
            name: channel.name.clone(),
            original_name: channel.name.clone(),
            country: None,
            group: String::new(),
            categories: category_codes::parse(Some(&channel.categories)),
            is_radio: channel.is_radio(),
            favourite: channel.favourite,
            hidden: false,
            group_hidden: false,
            scrambled: channel.scrambled,
            ca_system: ca_name(channel.ca_system_id),
            satellite: satellite_name,
            frequency_mhz: channel.transponder.frequency_mhz,
            polarisation: channel.transponder.polarisation,
            symbol_rate_ksps: channel.transponder.symbol_rate_ksps,
            playlist: String::new(),
            quality: qualities::of(&channel.name, ""),
            has_guide: guide.get(&channel.service_id).is_some_and(|pair| pair.now.is_some() || pair.next.is_some()),
            backup: assignment.map_or(BackupState::None, |assignment| assignment.state),
            backup_name: assignment
                .and_then(|assignment| assignment.backup.as_ref())
                .map(|backup| backup.name.clone())
                .unwrap_or_default(),
            match_key: channel_names::key(&channel.name),
            copies: 1,
            satellite_channel: Some(channel.clone()),
            ..Default::default()
        });
    }
    Ok(())
}

fn add_internet(
    channels: &mut Vec<ManagedChannel>,
    store: &IptvStore,
    internet: &[IptvChannel],
    shown: &[usize],
    now: DateTime<Utc>,
) -> Result<()> {
    let playlists: HashMap<i64, String> = store.sources()?.into_iter().map(|source| (source.id, source.name)).collect();
    let guide: HashSet<(i64, String)> = store.now_next(now)?.into_keys().collect();

    // The numbers the IPTV list gives: its shown channels, counted in order.
    let numbers: HashMap<usize, i32> = shown.iter().enumerate().map(|(n, &i)| (i, n as i32 + 1)).collect();

    for (i, channel) in internet.iter().enumerate() {
        channels.push(ManagedChannel {
            source: ChannelSource::Iptv,
            key: channel_keys::iptv(channel.source_id, &channel.name),
            number: numbers.get(&i).copied().unwrap_or(0),
            name: channel.display_name(),
            original_name: channel.name.clone(),
            country: channel.country(),
            group: channel.group.clone(),
            categories: Vec::new(),
            is_radio: channel.is_radio,
            favourite: channel.favourite,
            hidden: channel.hidden,
            group_hidden: channel.group_hidden,
            scrambled: false,
            ca_system: String::new(),
            satellite: String::new(),
            frequency_mhz: 0,
            polarisation: ' ',
            symbol_rate_ksps: 0,
            playlist: playlists.get(&channel.source_id).cloned().unwrap_or_default(),
            quality: qualities::of(&channel.name, &channel.group),
            has_guide: !channel.epg_key.is_empty() && guide.contains(&(channel.source_id, channel.epg_key.clone())),
            backup: BackupState::NotApplicable,
            backup_name: String::new(),
            match_key: channel_names::key(if channel.alias.is_empty() { &channel.name } else { &channel.alias }),
            copies: 1,
            iptv: Some(channel.clone()),
            ..Default::default()
        });
    }
    Ok(())
}

/// How many channels of the same source share each name, for the duplicates filter.
fn count_copies(channels: &mut [ManagedChannel]) {
    let mut counts: HashMap<(ChannelSource, String), i32> = HashMap::new();
    for channel in channels.iter().filter(|channel| ChannelMatch::is_usable(&channel.match_key)) {
        *counts.entry((channel.source, channel.match_key.clone())).or_default() += 1;
    }
    for channel in channels.iter_mut() {
        if let Some(&count) = counts.get(&(channel.source, channel.match_key.clone())) {
            if count > 1 {
                channel.copies = count;
            }
        }
    }
}

fn ca_name(ca_system_id: u16) -> String {
    if ca_system_id == 0 {
        return String::new();
    }
    #[cfg(windows)]
    if let Some(name) = crate::daemon::scan::ca_system_name(ca_system_id) {
        return name.to_owned();
    }
    format!("0x{ca_system_id:04X}")
}

/// What a channel's name and group say about its picture.
pub mod qualities {
    use super::{channel_names, QualityTag};

    pub fn of(name: &str, group: &str) -> QualityTag {
        let mut tags = QualityTag::NONE;
        for word in channel_names::quality_words(name).into_iter().chain(channel_names::tokens(group)) {
            tags |= match word.as_str() {
                "sd" | "576p" => QualityTag::SD,
                "hd" | "720p" => QualityTag::HD,
                "fhd" | "1080p" => QualityTag::FULL_HD,
                "uhd" | "4k" | "8k" => QualityTag::UHD,
                "hevc" | "h265" => QualityTag::HEVC,
                "raw" => QualityTag::RAW,
                _ => QualityTag::NONE,
            };
        }
        tags
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::iptv::{IptvSource, IptvSourceKind, PlaylistEntry};

    #[test]
    fn qualities_from_the_name_and_the_group() {
        assert_eq!(qualities::of("ATV", "TR ✨ Ulusal 4K"), QualityTag::UHD);
        assert_eq!(qualities::of("ATV ꜰʜᴅ", ""), QualityTag::FULL_HD);
        assert_eq!(qualities::of("Spor Smart HEVC", ""), QualityTag::HEVC);
        assert_eq!(qualities::of("Nowhere TV", "Misc"), QualityTag::NONE);
    }

    fn entry(name: &str, group: &str) -> PlaylistEntry {
        PlaylistEntry {
            name: name.into(),
            group: group.into(),
            stream_url: format!("http://example.invalid/{name}"),
            ..Default::default()
        }
    }

    #[test]
    fn lists_internet_channels_with_numbers_copies_and_lists() {
        let dir = tempfile::tempdir().unwrap();
        let store = IptvStore::open(Some(&dir.path().join("iptv.db"))).unwrap();
        let source = store
            .add_source(&IptvSource::new(
                0,
                IptvSourceKind::M3u,
                "Provider",
                "http://example.invalid/a.m3u",
                "",
                "",
                "",
            ))
            .unwrap();
        store
            .replace_channels(
                source,
                &[
                    entry("TR • ATV FHD", "TR Ulusal"),
                    entry("TR • ATV HD", "TR Ulusal"),
                    entry("Hidden One", "Misc"),
                    entry("Nowhere TV", "Misc"),
                ],
            )
            .unwrap();
        store.set_channel_hidden(source, "Hidden One", true).unwrap();
        let list = store.add_custom_list("Mine").unwrap();
        store.add_to_custom_list(list, &[channel_keys::iptv(source, "Nowhere TV")]).unwrap();

        let inventory = ChannelInventory::load(None, Some(&store), Utc::now()).unwrap();
        let by_name = |name: &str| inventory.channels().iter().find(|c| c.original_name == name).unwrap().clone();

        let atv = by_name("TR • ATV FHD");
        assert_eq!((atv.number, atv.name.as_str(), atv.playlist.as_str()), (1, "ATV FHD", "Provider"));
        assert_eq!(atv.country.as_deref(), Some("TR"));
        assert_eq!(atv.quality, QualityTag::FULL_HD);
        assert_eq!(atv.copies, 2);
        assert_eq!(atv.backup, BackupState::NotApplicable);
        // Not arranged: the internet channels from 1000, in the list's order; none kept.
        assert_eq!(atv.mixed_number, Some(1000));
        assert_eq!(by_name("TR • ATV HD").mixed_number, Some(1001));

        let hidden = by_name("Hidden One");
        assert!(hidden.out_of_list());
        assert_eq!((hidden.number, hidden.mixed_number), (0, None));

        let nowhere = by_name("Nowhere TV");
        assert_eq!((nowhere.number, nowhere.copies), (3, 1));
        assert_eq!(nowhere.lists.get(&list), Some(&1));
        assert!(store.mixed_places().unwrap().is_empty());
        assert!(inventory.mixed().is_some());
    }

    #[test]
    fn an_arranged_list_keeps_the_numbers_it_gives() {
        let dir = tempfile::tempdir().unwrap();
        let store = IptvStore::open(Some(&dir.path().join("iptv.db"))).unwrap();
        let source = store
            .add_source(&IptvSource::new(
                0,
                IptvSourceKind::M3u,
                "Provider",
                "http://example.invalid/a.m3u",
                "",
                "",
                "",
            ))
            .unwrap();
        store.replace_channels(source, &[entry("One", "A"), entry("Two", "A")]).unwrap();
        store.set_mixed_places([(channel_keys::iptv(source, "Two"), 5)]).unwrap();

        let inventory = ChannelInventory::load(None, Some(&store), Utc::now()).unwrap();
        let number = |name: &str| inventory.channels().iter().find(|c| c.original_name == name).unwrap().mixed_number;
        assert_eq!((number("Two"), number("One")), (Some(5), Some(6)));
        assert_eq!(store.mixed_places().unwrap().get(&channel_keys::iptv(source, "One")), Some(&6));
    }

    #[test]
    fn nothing_to_read() {
        let inventory = ChannelInventory::load(None, None, Utc::now()).unwrap();
        assert!(inventory.channels().is_empty() && inventory.mixed().is_none());
        assert_eq!(ca_name(0), "");
    }
}
