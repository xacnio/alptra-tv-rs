//! Moving channels in a list with numbering gaps (an operator list, the mixed list). Moved channels take the
//! numbers where they land (an empty one if there is one); pushed channels move only until an empty number takes
//! them, so as few as possible are renumbered. Pinned channels are never moved or pushed, and keep their numbers.

use std::collections::{HashMap, HashSet};

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Entry {
    pub key: String,
    pub number: i32,
    pub pinned: bool,
}

impl Entry {
    pub fn new(key: impl Into<String>, number: i32, pinned: bool) -> Self {
        Self { key: key.into(), number, pinned }
    }
}

/// The numbers after `moving` are put just before `before` (at the end where it is None), or at `at_number`
/// where that is given. Every entry of the list is in the answer; a pinned one, or one without a number that
/// nothing pushed, with the number it had.
pub fn place<S: AsRef<str>>(
    list: &[Entry],
    moving: impl IntoIterator<Item = S>,
    before: Option<&str>,
    at_number: Option<i32>,
) -> HashMap<String, i32> {
    let mut order: Vec<&Entry> = list.iter().collect();
    order.sort_by_key(|entry| (if entry.number > 0 { 0 } else { 1 }, entry.number));
    let chosen: HashSet<String> = moving.into_iter().map(|key| key.as_ref().to_owned()).collect();
    let moved: Vec<&Entry> =
        order.iter().copied().filter(|entry| chosen.contains(&entry.key) && !entry.pinned).collect();
    let rest: Vec<&Entry> =
        order.iter().copied().filter(|entry| !chosen.contains(&entry.key) || entry.pinned).collect();

    let mut at = rest.len();
    if let Some(number) = at_number {
        at = rest.iter().position(|entry| entry.number <= 0 || entry.number >= number).unwrap_or(rest.len());
    } else if let Some(before) = before {
        // A place before one of those moved stands for the first one after it that stays.
        if let Some(index) = order.iter().position(|entry| entry.key == before) {
            if let Some(stays) = order[index..].iter().find(|entry| !chosen.contains(&entry.key) || entry.pinned) {
                at = rest.iter().position(|entry| entry == stays).unwrap_or(rest.len());
            }
        }
    }

    let mut sequence = rest;
    sequence.splice(at..at, moved.iter().copied());

    let reserved: HashSet<i32> =
        list.iter().filter(|entry| entry.pinned && entry.number > 0).map(|entry| entry.number).collect();
    let moved_keys: HashSet<&str> = moved.iter().map(|entry| entry.key.as_str()).collect();
    let mut numbers: HashMap<String, i32> = HashMap::with_capacity(list.len());
    let mut previous = 0;
    for (i, entry) in sequence.iter().enumerate() {
        if entry.pinned {
            numbers.insert(entry.key.clone(), entry.number);
            previous = previous.max(entry.number);
            continue;
        }

        let mut floor = previous + 1;
        if moved_keys.contains(entry.key.as_str()) {
            if let Some(wanted) = at_number.filter(|_| i == at) {
                floor = floor.max(wanted);
            }
        } else if entry.number <= 0 {
            // Unnumbered, and not reached by the move: it stays so.
            numbers.insert(entry.key.clone(), entry.number);
            continue;
        } else if entry.number >= floor && !reserved.contains(&entry.number) {
            numbers.insert(entry.key.clone(), entry.number);
            previous = entry.number;
            continue;
        }

        let mut given = floor;
        while reserved.contains(&given) {
            given += 1;
        }
        numbers.insert(entry.key.clone(), given);
        previous = given;
    }

    numbers
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 1..11, 13, 15, 17: empty 12, 14, 16.
    fn gaps() -> Vec<Entry> {
        (1..=11).chain([13, 15, 17]).map(|n| Entry::new(format!("c{n}"), n, false)).collect()
    }

    #[test]
    fn a_channel_takes_an_empty_number() {
        let into_gap = place(&gaps(), ["c17"], Some("c13"), None);
        assert_eq!((into_gap["c17"], into_gap["c13"], into_gap["c15"]), (12, 13, 15));
    }

    #[test]
    fn a_push_stops_at_the_first_empty_number() {
        let pushed = place(&gaps(), ["c15"], Some("c2"), None);
        assert_eq!((pushed["c15"], pushed["c2"], pushed["c11"], pushed["c13"], pushed["c17"]), (2, 3, 12, 13, 17));
    }

    #[test]
    fn a_typed_number_and_the_end() {
        let typed = place(&gaps(), ["c1"], None, Some(14));
        assert_eq!((typed["c1"], typed["c2"], typed["c15"]), (14, 2, 15));

        let end = place(&gaps(), ["c1"], None, None);
        assert_eq!((end["c1"], end["c2"]), (18, 2));
    }

    #[test]
    fn pinned_channels_never_move() {
        let mut pinned: Vec<Entry> = (1..=11).chain([13]).map(|n| Entry::new(format!("p{n}"), n, true)).collect();
        pinned.push(Entry::new("x", 2000, false));

        let beside = place(&pinned, ["x"], Some("p13"), None);
        assert_eq!(beside["x"], 12);
        assert!(beside.iter().filter(|(key, _)| *key != "x").all(|(key, n)| key[1..].parse::<i32>().unwrap() == *n));

        let blocked = place(&pinned, ["x", "p3"], Some("p2"), None);
        assert_eq!((blocked["x"], blocked["p3"]), (12, 3));
    }

    #[test]
    fn unnumbered_ones_stay_so_unless_moved() {
        let list = vec![Entry::new("a", 1, false), Entry::new("b", 0, false), Entry::new("c", 3, false)];
        let numbers = place(&list, ["c"], Some("a"), None);
        assert_eq!((numbers["c"], numbers["a"], numbers["b"]), (1, 2, 0));

        let moved = place(&list, ["b"], Some("c"), None);
        assert_eq!((moved["a"], moved["b"], moved["c"]), (1, 2, 3));
    }
}
