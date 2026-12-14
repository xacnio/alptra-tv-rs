//! The mixed list's internet sources: what each satellite channel goes over the internet from, and which internet
//! channels are thereby a satellite channel's rather than rows of their own. The window's mixed list and the
//! channel manager both ask here, so they never disagree.

use std::collections::{HashMap, HashSet};

use super::managed_channel::BackupState;
use crate::iptv::channel_match::ChannelMatch;
use crate::iptv::channel_names;
use crate::iptv::IptvChannel;

/// A satellite channel's internet source in the mixed list, and whether it was chosen by hand.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MixedAssignment {
    pub backup: Option<IptvChannel>,
    pub state: BackupState,
}

/// One stored internet channel: its source, its row there and its name.
type ChannelId = (i64, i32, String);

fn id_of(channel: &IptvChannel) -> ChannelId {
    (channel.source_id, channel.position, channel.name.clone())
}

pub struct MixedSources {
    channel_match: ChannelMatch,
    home_country: String,
    guessed_country: Option<String>,
    assignments: HashMap<String, MixedAssignment>,
    covered: HashSet<ChannelId>,
}

impl MixedSources {
    /// Assigns the sources. `satellite` is the satellite channels by key and name; `visible` the internet
    /// channels of the window's list, in its order, with no hidden ones; `choices` the sources chosen by hand by
    /// satellite channel key, a name of "" being none; `preferred_country` the country chosen in the settings, or
    /// empty for the guess; `guessed_before` the last guess, for when there is nothing to guess from now.
    pub fn assign<K: AsRef<str>, N: AsRef<str>>(
        satellite: &[(K, N)],
        visible: &[IptvChannel],
        choices: &HashMap<String, (i64, String)>,
        preferred_country: &str,
        guessed_before: &str,
    ) -> Self {
        let keys: Vec<String> = visible.iter().map(|channel| channel_names::key(&channel.name)).collect();
        let guessed = if !satellite.is_empty() && !visible.is_empty() {
            ChannelMatch::guess_country(satellite.iter().map(|(_, name)| name.as_ref()), visible, Some(&keys))
        } else {
            None
        };
        let home = if !preferred_country.is_empty() {
            preferred_country.to_owned()
        } else {
            guessed.clone().unwrap_or_else(|| guessed_before.to_owned())
        };
        Self::build(satellite, visible, choices, home, guessed, &keys)
    }

    /// Rebuilds the live lookup part of a snapshot read from disk: the costly country guess has already been
    /// cached, while the name index must belong to this reading of the rows.
    pub fn restore<K: AsRef<str>, N: AsRef<str>>(
        satellite: &[(K, N)],
        visible: &[IptvChannel],
        choices: &HashMap<String, (i64, String)>,
        home_country: &str,
        guessed_country: Option<&str>,
    ) -> Self {
        let keys: Vec<String> = visible.iter().map(|channel| channel_names::key(&channel.name)).collect();
        Self::build(satellite, visible, choices, home_country.to_owned(), guessed_country.map(str::to_owned), &keys)
    }

    fn build<K: AsRef<str>, N: AsRef<str>>(
        satellite: &[(K, N)],
        visible: &[IptvChannel],
        choices: &HashMap<String, (i64, String)>,
        home: String,
        guessed: Option<String>,
        keys: &[String],
    ) -> Self {
        let channel_match = ChannelMatch::build(visible, &home, Some(keys));
        let mut by_name: HashMap<(i64, &str), &IptvChannel> = HashMap::new();
        for channel in visible {
            by_name.entry((channel.source_id, channel.name.as_str())).or_insert(channel);
        }

        let mut assignments = HashMap::new();
        let mut covered = HashSet::new();
        for (key, name) in satellite {
            let key = key.as_ref();
            let variants = channel_match.candidates(name.as_ref());
            covered.extend(variants.iter().map(id_of));

            if let Some((source_id, chosen_name)) = choices.get(key) {
                if chosen_name.is_empty() {
                    assignments
                        .insert(key.to_owned(), MixedAssignment { backup: None, state: BackupState::ChosenNone });
                    continue;
                }

                // A chosen channel since gone from the list falls back to the automatic one.
                if let Some(chosen) = by_name.get(&(*source_id, chosen_name.as_str())) {
                    covered.insert(id_of(chosen));
                    assignments.insert(
                        key.to_owned(),
                        MixedAssignment { backup: Some((*chosen).clone()), state: BackupState::Chosen },
                    );
                    continue;
                }
            }

            let assignment = match variants.first() {
                Some(best) => MixedAssignment { backup: Some(best.clone()), state: BackupState::Automatic },
                None => MixedAssignment { backup: None, state: BackupState::None },
            };
            assignments.insert(key.to_owned(), assignment);
        }

        Self { channel_match, home_country: home, guessed_country: guessed, assignments, covered }
    }

    pub fn channel_match(&self) -> &ChannelMatch {
        &self.channel_match
    }

    /// The country preferred among variants; empty when none is known.
    pub fn home_country(&self) -> &str {
        &self.home_country
    }

    /// The country the satellite list looks to be from; None when there was nothing to go on.
    pub fn guessed_country(&self) -> Option<&str> {
        self.guessed_country.as_deref()
    }

    /// By satellite channel key.
    pub fn assignments(&self) -> &HashMap<String, MixedAssignment> {
        &self.assignments
    }

    /// Whether an internet channel is a satellite channel's variant. A channel is known by its source, its row
    /// there and its name, so a channel from another reading of the same rows is the same channel.
    pub fn is_covered(&self, channel: &IptvChannel) -> bool {
        self.covered.contains(&id_of(channel))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn variant(position: i32, name: &str, group: &str) -> IptvChannel {
        IptvChannel { source_id: 1, position, name: name.into(), group: group.into(), ..Default::default() }
    }

    #[test]
    fn assigns_automatic_chosen_and_none() {
        let atv_tr = variant(0, "TR • ATV FHD", "TR ✨ Ulusal");
        let atv_hd = variant(1, "TR • ATV HD", "TR ✨ Ulusal");
        let show_tr = variant(2, "TR • Show", "TR ✨ Ulusal");
        let kanal_d = variant(3, "TR • Kanal D", "TR ✨ Ulusal");
        let alone = variant(4, "TR • Nowhere", "TR ✨ Ulusal");
        let visible = vec![atv_tr.clone(), atv_hd.clone(), show_tr.clone(), kanal_d.clone(), alone.clone()];
        let choices: HashMap<String, (i64, String)> = [
            ("sat:1:2".to_string(), (1, String::new())),
            ("sat:1:3".to_string(), (1, "TR • Gone".to_string())),
            ("sat:1:5".to_string(), (1, "TR • ATV HD".to_string())),
        ]
        .into_iter()
        .collect();
        let satellite = [
            ("sat:1:1", "ATV HD"),
            ("sat:1:2", "SHOW HD"),
            ("sat:1:3", "KANAL D HD"),
            ("sat:1:4", "TRT 1 HD"),
            ("sat:1:5", "ATV"),
        ];
        let mixed = MixedSources::assign(&satellite, &visible, &choices, "", "");

        let get = |key: &str| mixed.assignments()[key].clone();
        assert_eq!(get("sat:1:1"), MixedAssignment { backup: Some(atv_tr), state: BackupState::Automatic });
        assert_eq!(get("sat:1:2"), MixedAssignment { backup: None, state: BackupState::ChosenNone });
        assert_eq!(get("sat:1:3"), MixedAssignment { backup: Some(kanal_d), state: BackupState::Automatic });
        assert_eq!(get("sat:1:4"), MixedAssignment { backup: None, state: BackupState::None });
        assert_eq!(get("sat:1:5"), MixedAssignment { backup: Some(atv_hd.clone()), state: BackupState::Chosen });

        assert!(mixed.is_covered(&atv_hd) && mixed.is_covered(&show_tr) && !mixed.is_covered(&alone));
        assert_eq!(mixed.guessed_country(), Some("TR"));
        assert_eq!(mixed.home_country(), "TR");

        let restored = MixedSources::restore(&satellite, &visible, &choices, "DE", Some("TR"));
        assert_eq!(restored.home_country(), "DE");
        assert_eq!(restored.guessed_country(), Some("TR"));
    }

    #[test]
    fn the_last_guess_stands_when_there_is_nothing_to_guess_from() {
        let none: [(&str, &str); 0] = [];
        let mixed = MixedSources::assign(&none, &[], &HashMap::new(), "", "DE");
        assert_eq!(mixed.home_country(), "DE");
        assert_eq!(mixed.guessed_country(), None);
        let chosen = MixedSources::assign(&none, &[], &HashMap::new(), "TR", "DE");
        assert_eq!(chosen.home_country(), "TR");
    }
}
