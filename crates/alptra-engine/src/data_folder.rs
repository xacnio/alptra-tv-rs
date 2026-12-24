//! The data folder: `%LOCALAPPDATA%\AlptraTV` (the user data folder elsewhere), or `ALPTRA_TV_DATA`.
//! An older `AlptraDTV` folder is taken over once, never deleted while it holds anything.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Once, OnceLock};

pub const VARIABLE: &str = "ALPTRA_TV_DATA";
const OLD_VARIABLE: &str = "ALPTRA_DTV_DATA";

static MOVE: Once = Once::new();
static SET: OnceLock<PathBuf> = OnceLock::new();

/// The phone apps give their own folder; the first call wins.
pub fn set_root(folder: PathBuf) {
    let _ = SET.set(folder);
}

pub fn root() -> PathBuf {
    if let Some(set) = SET.get() {
        return set.clone();
    }
    if let Some(chosen) = chosen() {
        return chosen;
    }
    let local = local_app_data();
    let root = local.join("AlptraTV");
    let old = local.join("AlptraDTV");
    MOVE.call_once(|| take_over_old_folder(&old, &root));
    root
}

fn chosen() -> Option<PathBuf> {
    [VARIABLE, OLD_VARIABLE]
        .iter()
        .filter_map(std::env::var_os)
        .find(|value| !value.is_empty())
        .map(PathBuf::from)
}

#[cfg(windows)]
pub fn local_app_data() -> PathBuf {
    std::env::var_os("LOCALAPPDATA").map(PathBuf::from).unwrap_or_else(std::env::temp_dir)
}

/// `~/Library/Application Support` on macOS, `$XDG_DATA_HOME` or `~/.local/share` elsewhere.
#[cfg(not(windows))]
pub fn local_app_data() -> PathBuf {
    let home = std::env::var_os("HOME").filter(|h| !h.is_empty()).map(PathBuf::from);
    if cfg!(target_os = "macos") {
        return home.map(|h| h.join("Library").join("Application Support")).unwrap_or_else(std::env::temp_dir);
    }
    std::env::var_os("XDG_DATA_HOME")
        .filter(|d| !d.is_empty())
        .map(PathBuf::from)
        .or_else(|| home.map(|h| h.join(".local").join("share")))
        .unwrap_or_else(std::env::temp_dir)
}

fn has_lists(folder: &Path) -> bool {
    folder.join("dtv.db").exists() || folder.join("iptv.db").exists()
}

pub(crate) fn take_over_old_folder(old: &Path, root: &Path) {
    if !old.is_dir() || has_lists(root) || !has_lists(old) {
        return;
    }
    if fs::create_dir_all(root).is_err() {
        return;
    }
    if let Ok(entries) = fs::read_dir(old) {
        for entry in entries.flatten() {
            take_over(&entry.path(), &root.join(entry.file_name()));
        }
    }
    if is_empty(old) {
        let _ = fs::remove_dir(old);
    }
}

fn is_empty(dir: &Path) -> bool {
    fs::read_dir(dir).map(|mut e| e.next().is_none()).unwrap_or(false)
}

fn take_over(from: &Path, to: &Path) {
    if from.is_dir() {
        if !to.exists() {
            if fs::rename(from, to).is_ok() {
                return;
            }
            duplicate(from, to);
            return;
        }
        if let Ok(entries) = fs::read_dir(from) {
            for entry in entries.flatten() {
                take_over(&entry.path(), &to.join(entry.file_name()));
            }
        }
        if is_empty(from) {
            let _ = fs::remove_dir(from);
        }
        return;
    }
    if to.exists() {
        return;
    }
    if fs::rename(from, to).is_err() {
        // Held open elsewhere: copied, the original stays.
        duplicate(from, to);
    }
}

fn duplicate(from: &Path, to: &Path) {
    if from.is_dir() {
        let _ = fs::create_dir_all(to);
        if let Ok(entries) = fs::read_dir(from) {
            for entry in entries.flatten() {
                duplicate(&entry.path(), &to.join(entry.file_name()));
            }
        }
        return;
    }
    if !to.exists() {
        let _ = fs::copy(from, to);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn takes_over_only_when_new_has_no_lists() {
        let dir = tempfile::tempdir().unwrap();
        let old = dir.path().join("AlptraDTV");
        let new = dir.path().join("AlptraTV");
        fs::create_dir_all(old.join("logo-cache")).unwrap();
        fs::write(old.join("dtv.db"), b"x").unwrap();
        fs::write(old.join("logo-cache").join("a.png"), b"y").unwrap();
        fs::create_dir_all(new.join("logo-cache")).unwrap();
        take_over_old_folder(&old, &new);
        assert!(new.join("dtv.db").exists());
        assert!(new.join("logo-cache").join("a.png").exists());
        assert!(!old.exists());

        fs::create_dir_all(&old).unwrap();
        fs::write(old.join("iptv.db"), b"z").unwrap();
        take_over_old_folder(&old, &new);
        assert!(old.join("iptv.db").exists());
    }
}
