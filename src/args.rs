//! Command line switches, matched without regard to case.

use std::sync::OnceLock;

pub struct Args {
    raw: Vec<String>,
}

static ARGS: OnceLock<Args> = OnceLock::new();

/// This process's command line.
pub fn get() -> &'static Args {
    ARGS.get_or_init(|| Args::new(std::env::args().collect()))
}

impl Args {
    /// `raw[0]` is the program, as in `std::env::args`.
    pub fn new(raw: Vec<String>) -> Self {
        Self { raw }
    }

    /// The value after `name`; none when `name` is last or missing.
    pub fn value(&self, name: &str) -> Option<&str> {
        let len = self.raw.len();
        (1..len.saturating_sub(1)).find(|&i| self.raw[i].eq_ignore_ascii_case(name)).map(|i| self.raw[i + 1].as_str())
    }

    /// Whether `name` is there at all, with or without a value.
    pub fn has(&self, name: &str) -> bool {
        self.raw.iter().skip(1).any(|arg| arg.eq_ignore_ascii_case(name))
    }

    /// The value after `name` as a number.
    pub fn int(&self, name: &str) -> Option<i64> {
        self.value(name)?.trim().parse().ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(list: &[&str]) -> Args {
        Args::new(std::iter::once("app.exe").chain(list.iter().copied()).map(String::from).collect())
    }

    #[test]
    fn value_needs_a_following_argument() {
        let a = args(&["--language", "2", "--muted"]);
        assert_eq!(a.value("--LANGUAGE"), Some("2"));
        assert_eq!(a.value("--muted"), None);
        assert!(a.has("--Muted"));
        assert!(!a.has("--background"));
    }

    #[test]
    fn program_name_is_not_a_switch() {
        let a = Args::new(vec!["--background".into()]);
        assert!(!a.has("--background"));
    }

    #[test]
    fn numbers() {
        let a = args(&["--after-pid", "1234", "--language", "x"]);
        assert_eq!(a.int("--after-pid"), Some(1234));
        assert_eq!(a.int("--language"), None);
    }
}
