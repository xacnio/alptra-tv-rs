//! Moving several channels at once with an editor that moves one: the order wanted is worked out first, and
//! then the single moves that reach it.

use std::collections::HashSet;
use std::hash::Hash;

use anyhow::{bail, Result};

/// The order with `selected` taken out and put back, in the order they had, just before `before`; at the end
/// when it is None. A `before` that is itself selected stands for the first unselected item after it.
pub fn place<T: Eq + Hash + Clone>(order: &[T], selected: impl IntoIterator<Item = T>, before: Option<&T>) -> Vec<T> {
    let chosen: HashSet<T> = selected.into_iter().collect();
    let moving: Vec<T> = order.iter().filter(|item| chosen.contains(item)).cloned().collect();
    let mut rest: Vec<T> = order.iter().filter(|item| !chosen.contains(item)).cloned().collect();

    let mut at = rest.len();
    if let Some(index) = before.and_then(|before| order.iter().position(|item| item == before)) {
        if let Some(stays) = order[index..].iter().find(|item| !chosen.contains(item)) {
            at = rest.iter().position(|item| item == stays).unwrap_or(rest.len());
        }
    }

    rest.splice(at..at, moving);
    rest
}

/// The single moves turning `current` into `wanted`, for an editor that takes a channel out and puts it where
/// another one is, shifting the rest along: each step is (moved, target), and the order before each step is the
/// one the steps before it left. Every move goes up, so the part already in place stays put.
pub fn steps<T: Eq + Hash + Clone>(current: &[T], wanted: &[T]) -> Result<Vec<(T, T)>> {
    let current_set: HashSet<&T> = current.iter().collect();
    let wanted_set: HashSet<&T> = wanted.iter().collect();
    if current.len() != wanted.len() || current_set != wanted_set {
        bail!("The wanted order must hold the same items.");
    }

    let mut order = current.to_vec();
    let mut steps = Vec::new();
    for i in 0..order.len() {
        if order[i] == wanted[i] {
            continue;
        }
        let from = order.iter().position(|item| *item == wanted[i]).expect("the same items");
        steps.push((wanted[i].clone(), order[i].clone()));
        let item = order.remove(from);
        order.insert(i, item);
    }
    Ok(steps)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn letters(text: &str) -> Vec<char> {
        text.chars().collect()
    }

    fn placed(selected: &str, before: Option<char>) -> String {
        place(&letters("abcdefg"), letters(selected), before.as_ref()).into_iter().collect()
    }

    #[test]
    fn places_before_a_channel_in_their_own_order() {
        assert_eq!(placed("fb", Some('d')), "acbfdeg");
        assert_eq!(placed("ec", Some('a')), "ceabdfg");
        assert_eq!(placed("ac", None), "bdefgac");
        assert_eq!(placed("cd", Some('c')), "abcdefg");
        assert_eq!(placed("fg", Some('f')), "abcdefg");
        assert_eq!(placed("b", Some('z')), "acdefgb");
    }

    #[test]
    fn steps_reach_the_order_wanted() {
        // A small deterministic generator in place of a random one.
        let mut seed: u64 = 7;
        let mut next = |bound: u64| {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            (seed >> 33) % bound
        };
        for _ in 0..300 {
            let mut current: Vec<String> = (0..40).map(|i| format!("c{i}")).collect();
            for i in (1..current.len()).rev() {
                current.swap(i, next(i as u64 + 1) as usize);
            }
            let picked: Vec<String> = current.iter().filter(|_| next(4) == 0).cloned().collect();
            let before = if next(3) == 0 { None } else { Some(current[next(40) as usize].clone()) };
            let wanted = place(&current, picked, before.as_ref());

            let mut simulated = current.clone();
            let steps = steps(&current, &wanted).unwrap();
            for (moved, target) in &steps {
                let from = simulated.iter().position(|item| item == moved).unwrap();
                let to = simulated.iter().position(|item| item == target).unwrap();
                let item = simulated.remove(from);
                simulated.insert(to, item);
            }
            assert_eq!(simulated, wanted);
            assert!(steps.len() <= current.len());
        }
    }

    #[test]
    fn steps_refuse_other_items() {
        assert!(steps(&letters("abc"), &letters("abd")).is_err());
        assert!(steps(&letters("abc"), &letters("ab")).is_err());
        assert!(steps(&letters("abc"), &letters("abc")).unwrap().is_empty());
    }
}
