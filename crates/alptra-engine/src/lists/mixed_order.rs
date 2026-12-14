//! Mixed list numbers. Unarranged: satellite channels keep their numbers and internet channels follow from the
//! next thousand. Arranged: every channel has its stored number, except satellite channels of an operator list on
//! Automatic, which keep the operator's numbers; a user channel on a number the operator later gives out moves to
//! the end.

use std::collections::{HashMap, HashSet};

/// Where the internet channels start while the list is not arranged, clear of the satellite's numbers.
pub const INTERNET_FIRST: i32 = 1000;

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Satellite {
    pub key: String,
    pub number: i32,
    pub pinned: bool,
}

impl Satellite {
    pub fn new(key: impl Into<String>, number: i32, pinned: bool) -> Self {
        Self { key: key.into(), number, pinned }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct NumberResult {
    /// Every channel's number in the list.
    pub numbers: HashMap<String, i32>,
    /// Numbers given here that were not kept yet, to be kept: channels new to an arranged list, and those a
    /// pinned one took the place of.
    pub placed: HashMap<String, i32>,
}

pub fn number<S: AsRef<str>>(satellite: &[Satellite], internet: &[S], kept: &HashMap<String, i32>) -> NumberResult {
    let mut numbers: HashMap<String, i32> = HashMap::with_capacity(satellite.len() + internet.len());
    let mut placed: HashMap<String, i32> = HashMap::new();
    let mut taken: HashSet<i32> = HashSet::new();
    for channel in satellite.iter().filter(|channel| channel.pinned) {
        numbers.insert(channel.key.clone(), channel.number);
        if channel.number > 0 {
            taken.insert(channel.number);
        }
    }

    if kept.is_empty() {
        for channel in satellite.iter().filter(|channel| !channel.pinned) {
            numbers.insert(channel.key.clone(), channel.number);
            taken.insert(channel.number);
        }

        let last = satellite.iter().map(|channel| channel.number).max().unwrap_or(0);
        let mut next = INTERNET_FIRST.max((last / 1000 + 1) * 1000);
        for key in internet {
            while !taken.insert(next) {
                next += 1;
            }
            numbers.insert(key.as_ref().to_owned(), next);
            next += 1;
        }
        return NumberResult { numbers, placed };
    }

    // Arranged: what was kept first, where nothing pinned stands on it.
    let mut bumped: Vec<String> = Vec::new();
    let mut pushed_out: HashSet<String> = HashSet::new();
    let mut unplaced: Vec<String> = Vec::new();
    let members: HashSet<&str> = satellite
        .iter()
        .filter(|channel| !channel.pinned)
        .map(|channel| channel.key.as_str())
        .chain(internet.iter().map(AsRef::as_ref))
        .collect();
    let mut kept_members: Vec<(&String, i32)> =
        kept.iter().filter(|(key, _)| members.contains(key.as_str())).map(|(key, number)| (key, *number)).collect();
    // By number, ties in key order, so the result does not depend on map iteration order.
    kept_members.sort_by(|a, b| a.1.cmp(&b.1).then_with(|| a.0.cmp(b.0)));
    for (key, number) in kept_members {
        if number > 0 && taken.insert(number) {
            numbers.insert(key.clone(), number);
        } else if pushed_out.insert(key.clone()) {
            bumped.push(key.clone());
        }
    }

    for channel in satellite.iter().filter(|channel| !channel.pinned) {
        if numbers.contains_key(&channel.key) || pushed_out.contains(&channel.key) {
            continue;
        }
        if channel.number > 0 && taken.insert(channel.number) {
            numbers.insert(channel.key.clone(), channel.number);
            placed.insert(channel.key.clone(), channel.number);
        } else {
            unplaced.push(channel.key.clone());
        }
    }

    unplaced.extend(
        internet
            .iter()
            .map(AsRef::as_ref)
            .filter(|key| !numbers.contains_key(*key) && !pushed_out.contains(*key))
            .map(str::to_owned),
    );

    // New ones, and after them those a pinned channel pushed out: at the very end.
    let mut end = taken.iter().copied().max().unwrap_or(0);
    for key in unplaced.into_iter().chain(bumped) {
        end += 1;
        numbers.insert(key.clone(), end);
        placed.insert(key, end);
    }

    NumberResult { numbers, placed }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kept(entries: &[(&str, i32)]) -> HashMap<String, i32> {
        entries.iter().map(|(key, number)| (key.to_string(), *number)).collect()
    }

    #[test]
    fn not_arranged_the_internet_follows_from_1000() {
        let satellite = [Satellite::new("s1", 1, true), Satellite::new("s2", 2, true), Satellite::new("s4", 4, true)];
        let fresh = number(&satellite, &["i1", "i2"], &HashMap::new());
        assert_eq!(fresh.numbers["i1"], 1000);
        assert_eq!(fresh.numbers["i2"], 1001);
        assert!(fresh.placed.is_empty());

        let many = [Satellite::new("s1", 1, false), Satellite::new("s2", 2350, false)];
        let after = number(&many, &["i1"], &HashMap::new());
        assert_eq!(after.numbers["i1"], 3000);
        assert_eq!(after.numbers["s2"], 2350);
    }

    #[test]
    fn arranged_keeps_numbers_and_puts_new_ones_at_the_end() {
        let mut satellite =
            vec![Satellite::new("s1", 1, true), Satellite::new("s2", 2, true), Satellite::new("s4", 4, true)];
        let arranged = number(&satellite, &["i1", "i2", "i3"], &kept(&[("i1", 3), ("i2", 1500)]));
        assert_eq!(arranged.numbers["i1"], 3);
        assert_eq!(arranged.numbers["i2"], 1500);
        assert_eq!(arranged.numbers["i3"], 1501);
        assert_eq!(arranged.placed["i3"], 1501);
        assert_eq!(arranged.placed.len(), 1);

        // The operator gives out 3 later.
        satellite.push(Satellite::new("s3", 3, true));
        let taken = number(&satellite, &["i1", "i2", "i3"], &kept(&[("i1", 3), ("i2", 1500), ("i3", 1501)]));
        assert_eq!(taken.numbers["s3"], 3);
        assert_eq!(taken.numbers["i1"], 1502);
        assert_eq!(taken.placed["i1"], 1502);
    }

    #[test]
    fn arranged_satellite_channels_keep_their_own_numbers_where_free() {
        let satellite =
            [Satellite::new("s1", 1, false), Satellite::new("s2", 2, false), Satellite::new("s5", 0, false)];
        let result = number(&satellite, &["i1"], &kept(&[("i1", 2), ("gone", 7)]));
        assert_eq!(result.numbers["i1"], 2);
        assert_eq!(result.numbers["s1"], 1);
        assert_eq!(result.placed["s1"], 1);
        // s2's number is the internet channel's now, and s5 has none: both at the end, in order.
        assert_eq!(result.numbers["s2"], 3);
        assert_eq!(result.numbers["s5"], 4);
        assert!(!result.numbers.contains_key("gone"));
    }
}
