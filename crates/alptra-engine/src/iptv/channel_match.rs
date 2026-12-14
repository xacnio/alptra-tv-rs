//! Finds a satellite channel in internet lists by name ("TRT 1 HD" vs "TR • TRT 1 ꜰʜᴅ" or "TRT 1 HEVC").
//! Every variant is kept, best first, so the chosen one can be swapped.

use std::collections::HashMap;

use super::channel_names;
use super::models::IptvChannel;

/// How long a name's key must be for a channel filed under another country to be taken for it.
const DISTINCT_ABROAD: usize = 7;

/// Keys that are a word for a channel rather than a channel's name.
const GENERIC: [&str; 7] = ["tv", "fm", "hd", "radio", "radyo", "test", "info"];

pub struct ChannelMatch {
    by_key: HashMap<String, Vec<IptvChannel>>,
}

impl ChannelMatch {
    /// Indexes channels by their name's key, each key's variants ordered by preference and then as
    /// the list has them. `keys`, where given, are the channels' keys in the same order.
    pub fn build(channels: &[IptvChannel], home_country: &str, keys: Option<&[String]>) -> Self {
        let mut by_key: HashMap<String, Vec<(usize, i32)>> = HashMap::new();
        let mut add = |key: String, i: usize| {
            if !Self::is_usable(&key) {
                return;
            }
            let variants = by_key.entry(key.clone()).or_default();
            // A short name filed under another country is most likely another channel of that name:
            // "TV 2" is Hungarian there. A long one is the same channel sold abroad: "Euronews".
            let channel = &channels[i];
            if key.len() < DISTINCT_ABROAD {
                if let Some(country) = channel.country() {
                    if !country.eq_ignore_ascii_case(home_country) {
                        return;
                    }
                }
            }
            variants.push((i, channel_names::preference(&channel.name, &channel.group, home_country)));
        };

        for (i, channel) in channels.iter().enumerate() {
            let name_key = keys.map(|keys| keys[i].clone()).unwrap_or_else(|| channel_names::key(&channel.name));
            // A name of the user's own is matched as well as the provider's.
            if !channel.alias.is_empty() {
                let own = channel_names::key(&channel.alias);
                if own != name_key {
                    add(own, i);
                }
            }
            add(name_key, i);
        }

        let by_key = by_key
            .into_iter()
            .map(|(key, mut variants)| {
                variants.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
                (key, variants.into_iter().map(|(i, _)| channels[i].clone()).collect())
            })
            .collect();
        Self { by_key }
    }

    /// The country the satellite list is from, as the playlists see it: the one whose channels
    /// share names with the most satellite channels. None when no satellite channel is found.
    pub fn guess_country<'a>(
        satellite_names: impl IntoIterator<Item = &'a str>,
        channels: &[IptvChannel],
        keys: Option<&[String]>,
    ) -> Option<String> {
        let mut countries_by_key: HashMap<String, Vec<String>> = HashMap::new();
        for (i, channel) in channels.iter().enumerate() {
            let Some(country) = channel.country() else { continue };
            let key = keys.map(|keys| keys[i].clone()).unwrap_or_else(|| channel_names::key(&channel.name));
            if !Self::is_usable(&key) {
                continue;
            }
            let countries = countries_by_key.entry(key).or_default();
            if !countries.contains(&country) {
                countries.push(country);
            }
        }

        // Votes in the order first cast, so a tie goes to the first country found.
        let mut votes: Vec<(String, i32)> = Vec::new();
        let mut seen: Vec<String> = Vec::new();
        for name in satellite_names {
            let key = channel_names::key(name);
            if seen.contains(&key) {
                continue;
            }
            seen.push(key.clone());
            let Some(countries) = countries_by_key.get(&key) else { continue };
            for country in countries {
                match votes.iter_mut().find(|(c, _)| c == country) {
                    Some((_, count)) => *count += 1,
                    None => votes.push((country.clone(), 1)),
                }
            }
        }

        let mut best: Option<&(String, i32)> = None;
        for vote in &votes {
            if best.is_none_or(|b| vote.1 > b.1) {
                best = Some(vote);
            }
        }
        best.map(|(country, _)| country.clone())
    }

    /// A key too short or too plain to say which channel it is ("tv", a lone number) matches nothing.
    pub fn is_usable(key: &str) -> bool {
        key.chars().count() >= 2 && !key.chars().all(channel_names::is_digit) && !GENERIC.contains(&key)
    }

    /// The variants of a channel of this name, best first; empty when there are none.
    pub fn candidates(&self, name: &str) -> &[IptvChannel] {
        self.candidates_by_key(&channel_names::key(name))
    }

    pub fn candidates_by_key(&self, key: &str) -> &[IptvChannel] {
        if !Self::is_usable(key) {
            return &[];
        }
        self.by_key.get(key).map(Vec::as_slice).unwrap_or(&[])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn variant(name: &str, group: &str, position: i32) -> IptvChannel {
        IptvChannel { source_id: 1, position, name: name.into(), group: group.into(), ..Default::default() }
    }

    #[test]
    fn variants_best_first() {
        let channels = [
            variant("ATV 4K", "TR ✨ Ulusal 4K", 0),
            variant("DE • ATV HD", "Germany", 1),
            variant("TR • ATV HEVC", "TR ✨ Ulusal", 2),
            variant("TR • ATV", "TR ✨ Ulusal", 3),
            variant("TR • ATV ꜰʜᴅ", "TR ✨ Ulusal", 4),
            variant("TR • ATV HD", "TR ✨ Raw", 5),
            variant("TR • ATV HD", "TR ✨ Ulusal", 6),
            variant("TV", "TR ✨ Ulusal", 7),
            variant("BG: Kanal 3", "Bulgaria", 8),
            variant("TV3 HD", "Norway \u{2728}", 10),
            variant("FR • EURONEWS FHD", "France ✨ VIP", 9),
        ];
        let found = ChannelMatch::build(&channels, "TR", None);
        let order: Vec<i32> = found.candidates("ATV HD").iter().map(|c| c.position).collect();
        assert_eq!(order, vec![4, 6, 3, 2, 0, 5]);
        assert!(found.candidates("TV").is_empty() && found.candidates("1").is_empty());
        assert!(found.candidates("KANAL 3").is_empty() && found.candidates("TV3").is_empty());
        assert_eq!(found.candidates("EURONEWS HD").len(), 1);
    }

    #[test]
    fn own_name_matched() {
        let mut renamed = variant("TR • Kanal X", "", 0);
        renamed.alias = "Show TV".into();
        let found = ChannelMatch::build(&[renamed], "TR", None);
        assert_eq!(found.candidates("SHOW TV HD").len(), 1);
        assert_eq!(found.candidates("Kanal X").len(), 1);
    }

    #[test]
    fn country_guessed() {
        let channels = [
            variant("TR • ATV", "TR ✨ Ulusal", 0),
            variant("TR: Kanal D", "", 1),
            variant("DE • ATV", "", 2),
            variant("TRT 1", "TR ✨ Ulusal", 3),
            variant("DE • Das Erste", "", 4),
        ];
        let guessed = ChannelMatch::guess_country(["ATV HD", "Kanal D", "TRT 1"], &channels, None);
        assert_eq!(guessed.as_deref(), Some("TR"));
        assert_eq!(ChannelMatch::guess_country(["Nothing"], &channels, None), None);
    }
}
