//! A channel number typed on the keys or the pad, as a television takes it.

use std::time::Duration;

/// How long the next figure is waited for.
pub const WAIT: Duration = Duration::from_secs(2);
/// How long a number that is no channel stays up.
pub const MISS_STAY: Duration = Duration::from_millis(1500);
/// How long the channel opened stays up.
pub const DONE_STAY: Duration = Duration::from_secs(1);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Typed {
    /// Not taken: a leading zero, or no room for another figure.
    Ignored,
    /// Taken; wait for the next.
    Shown,
    /// No further figure could make a channel: open it now.
    Commit,
}

#[derive(Default, Debug)]
pub struct NumberEntry {
    typed: String,
    /// The pad waits for its Go key instead of committing on its own.
    pub pad_open: bool,
}

/// How many figures the list's highest number has.
pub fn longest(highest: i32) -> usize {
    highest.max(1).to_string().len()
}

impl NumberEntry {
    pub fn active(&self) -> bool {
        !self.typed.is_empty()
    }

    pub fn typed(&self) -> &str {
        &self.typed
    }

    pub fn value(&self) -> Option<i32> {
        self.typed.parse().ok()
    }

    pub fn type_digit(&mut self, digit: u32, highest: i32) -> Typed {
        let longest = longest(highest);
        if (self.typed.is_empty() && digit == 0) || self.typed.len() >= longest || digit > 9 {
            return Typed::Ignored;
        }
        self.typed.push(char::from_digit(digit, 10).unwrap_or('0'));
        let value: i64 = self.typed.parse().unwrap_or(0);
        if !self.pad_open && (self.typed.len() >= longest || value * 10 > highest as i64) {
            Typed::Commit
        } else {
            Typed::Shown
        }
    }

    /// Takes the last figure off; true when nothing is left and the entry ends.
    pub fn backspace(&mut self) -> bool {
        self.typed.pop();
        self.typed.is_empty() && !self.pad_open
    }

    pub fn clear(&mut self) {
        self.typed.clear();
    }

    /// The number typed, the entry emptied.
    pub fn take(&mut self) -> Option<i32> {
        let value = self.value();
        self.typed.clear();
        value
    }
}

/// The figures typed and the en-dash slots still open, thin-space separated.
pub fn slots(typed: &str, slots: usize) -> (String, String) {
    let left = slots.saturating_sub(typed.chars().count());
    if left == 0 {
        return (typed.to_owned(), String::new());
    }
    let dashes = vec!["\u{2013}"; left].join("\u{2009}");
    let rest = if typed.is_empty() { dashes } else { format!("\u{2009}{dashes}") };
    (typed.to_owned(), rest)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_leading_zero() {
        let mut entry = NumberEntry::default();
        assert_eq!(entry.type_digit(0, 500), Typed::Ignored);
        assert!(!entry.active());
    }

    #[test]
    fn commits_when_no_further_figure_fits() {
        let mut entry = NumberEntry::default();
        assert_eq!(entry.type_digit(1, 500), Typed::Shown);
        assert_eq!(entry.type_digit(2, 500), Typed::Shown);
        assert_eq!(entry.type_digit(3, 500), Typed::Commit);
        assert_eq!(entry.take(), Some(123));
        // 6 * 10 > 50: nothing longer than 6 exists.
        assert_eq!(entry.type_digit(6, 50), Typed::Commit);
        entry.clear();
        assert_eq!(entry.type_digit(4, 50), Typed::Shown);
        assert_eq!(entry.type_digit(9, 50), Typed::Commit);
        assert_eq!(entry.take(), Some(49));
    }

    #[test]
    fn the_pad_waits_for_go() {
        let mut entry = NumberEntry { pad_open: true, ..Default::default() };
        assert_eq!(entry.type_digit(9, 50), Typed::Shown);
        assert_eq!(entry.type_digit(9, 50), Typed::Shown);
        assert_eq!(entry.type_digit(9, 50), Typed::Ignored);
        assert!(!entry.backspace());
        assert!(!entry.backspace());
        assert!(!entry.active());
    }

    #[test]
    fn backspace_ends_an_empty_entry() {
        let mut entry = NumberEntry::default();
        entry.type_digit(1, 999);
        assert!(entry.backspace());
    }

    #[test]
    fn slot_text() {
        assert_eq!(longest(0), 1);
        assert_eq!(longest(1450), 4);
        assert_eq!(slots("", 3), (String::new(), "\u{2013}\u{2009}\u{2013}\u{2009}\u{2013}".to_owned()));
        assert_eq!(slots("12", 3), ("12".to_owned(), "\u{2009}\u{2013}".to_owned()));
        assert_eq!(slots("123", 3), ("123".to_owned(), String::new()));
    }
}
