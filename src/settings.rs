//! The application's own settings, kept where the engine keeps them: the
//! catalog's `setting` table for the language and the theme, the sealed share
//! store for whether the receiver is shared.

use std::path::Path;

use alptra_engine::catalog::reader::ChannelCatalog;
use alptra_engine::catalog::writer::CatalogWriter;

use crate::args::Args;
use crate::i18n;

pub const LANGUAGE_KEY: &str = "language";
pub const THEME_KEY: &str = "app_theme";

/// Windows' own theme, light or dark, as stored.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ThemeMode {
    System,
    Light,
    Dark,
}

impl ThemeMode {
    pub fn from_setting(value: i32) -> Self {
        match value {
            1 => Self::Light,
            2 => Self::Dark,
            _ => Self::System,
        }
    }

    pub fn setting(self) -> i32 {
        match self {
            Self::System => 0,
            Self::Light => 1,
            Self::Dark => 2,
        }
    }
}

/// `--language 0|1|2` for captures, without changing the saved choice.
pub fn requested_language(args: &Args) -> Option<i32> {
    args.int("--language").and_then(|n| i32::try_from(n).ok()).filter(|n| (i18n::TURKISH..=i18n::GERMAN).contains(n))
}

/// The interface language: asked for on the command line, else stored, else Turkish.
pub fn language(args: &Args, catalog: Option<&Path>) -> i32 {
    if let Some(requested) = requested_language(args) {
        return requested;
    }
    match ChannelCatalog::open(catalog) {
        Ok(catalog) => i18n::normalize(catalog.setting_int(LANGUAGE_KEY, i18n::TURKISH)),
        Err(_) => i18n::TURKISH,
    }
}

pub fn theme_mode(catalog: Option<&Path>) -> ThemeMode {
    match ChannelCatalog::open(catalog) {
        Ok(catalog) => ThemeMode::from_setting(catalog.setting_int(THEME_KEY, 0)),
        Err(_) => ThemeMode::System,
    }
}

pub fn set_language(catalog: Option<&Path>, language: i32) -> anyhow::Result<()> {
    let language = i18n::normalize(language);
    CatalogWriter::open(catalog)?.set_int(LANGUAGE_KEY, language)?;
    i18n::set_language(language);
    Ok(())
}

pub fn set_theme_mode(catalog: Option<&Path>, mode: ThemeMode) -> anyhow::Result<()> {
    CatalogWriter::open(catalog)?.set_int(THEME_KEY, mode.setting())
}

/// Whether tuner sharing is turned on. Opening the store creates it as the C# application does.
pub fn sharing_on() -> bool {
    use alptra_engine::share::share_stores::{server_store_file, ShareSealing, ShareServerStore};
    let log: alptra_engine::share::Log = std::sync::Arc::new(|line: &str| log::info!("{line}"));
    ShareServerStore::new(server_store_file(), ShareSealing::user(), Some(log)).sharing_on()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn catalog(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("alptra-settings-{}-{name}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("dtv.db");
        let _ = std::fs::remove_file(&path);
        let connection = rusqlite::Connection::open(&path).unwrap();
        connection.execute_batch("CREATE TABLE setting (key TEXT PRIMARY KEY, value TEXT);").unwrap();
        path
    }

    fn args(list: &[&str]) -> Args {
        Args::new(std::iter::once("app.exe").chain(list.iter().copied()).map(String::from).collect())
    }

    #[test]
    fn missing_catalog_gives_defaults() {
        let path = std::env::temp_dir().join("alptra-settings-none").join("dtv.db");
        assert_eq!(language(&args(&[]), Some(&path)), i18n::TURKISH);
        assert_eq!(theme_mode(Some(&path)), ThemeMode::System);
    }

    #[test]
    fn stored_values_round_trip() {
        let path = catalog("round");
        set_theme_mode(Some(&path), ThemeMode::Dark).unwrap();
        assert_eq!(theme_mode(Some(&path)), ThemeMode::Dark);
        CatalogWriter::open(Some(&path)).unwrap().set_int(LANGUAGE_KEY, i18n::GERMAN).unwrap();
        assert_eq!(language(&args(&[]), Some(&path)), i18n::GERMAN);
        CatalogWriter::open(Some(&path)).unwrap().set_int(LANGUAGE_KEY, 9).unwrap();
        assert_eq!(language(&args(&[]), Some(&path)), i18n::TURKISH);
    }

    #[test]
    fn command_line_wins_when_valid() {
        let path = catalog("args");
        CatalogWriter::open(Some(&path)).unwrap().set_int(LANGUAGE_KEY, i18n::GERMAN).unwrap();
        assert_eq!(language(&args(&["--language", "1"]), Some(&path)), i18n::ENGLISH);
        assert_eq!(language(&args(&["--language", "5"]), Some(&path)), i18n::GERMAN);
        assert_eq!(language(&args(&["--language", "en"]), Some(&path)), i18n::GERMAN);
    }

    #[test]
    fn theme_values() {
        assert_eq!(ThemeMode::from_setting(1), ThemeMode::Light);
        assert_eq!(ThemeMode::from_setting(7), ThemeMode::System);
        assert_eq!(ThemeMode::Dark.setting(), 2);
    }
}
