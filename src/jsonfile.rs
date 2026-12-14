//! Safe read-modify-write for JSON files in the data folder.
//!
//! A file that exists but does not parse may be half written by another process: reads retry briefly, then
//! fail, and the caller skips its write instead of replacing the file with partial data.

use std::io::{Error, ErrorKind, Result};
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde_json::{Map, Value};

const ATTEMPTS: u32 = 5;

/// `path` with `.suffix` added to its whole name: `a.json` gives `a.json.bak`.
fn beside(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.file_name().unwrap_or_default().to_os_string();
    name.push(".");
    name.push(suffix);
    path.with_file_name(name)
}

pub fn backup_path(path: &Path) -> PathBuf {
    beside(path, "bak")
}

/// `Ok(None)` when the file is missing.
pub fn read(path: &Path) -> Result<Option<Value>> {
    let mut last = None;
    for attempt in 0..ATTEMPTS {
        if attempt > 0 {
            std::thread::sleep(Duration::from_millis(100));
        }
        let text = match std::fs::read_to_string(path) {
            Ok(text) => text,
            Err(err) if err.kind() == ErrorKind::NotFound => return Ok(None),
            Err(err) => {
                last = Some(err);
                continue;
            }
        };
        match serde_json::from_str::<Value>(text.trim_start_matches('\u{feff}')) {
            Ok(value) => return Ok(Some(value)),
            Err(err) => last = Some(Error::other(err)),
        }
    }
    let reason = last.map(|e| e.to_string()).unwrap_or_default();
    Err(Error::other(format!("{} is unreadable, left untouched: {reason}", path.display())))
}

/// Like [`read`] but the top level must be an object; a missing file gives an empty one.
pub fn read_object(path: &Path) -> Result<Map<String, Value>> {
    match read(path)? {
        None => Ok(Map::new()),
        Some(Value::Object(map)) => Ok(map),
        Some(_) => Err(Error::other(format!("{} is not an object, left untouched", path.display()))),
    }
}

/// Keeps the previous file as `.bak`, then replaces it through a temporary file.
pub fn write(path: &Path, value: &Value) -> Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let text = serde_json::to_string_pretty(value)?;
    let tmp = beside(path, "tmp");
    std::fs::write(&tmp, text)?;
    if path.exists() {
        if let Err(err) = std::fs::copy(path, backup_path(path)) {
            log::warn!("{}: no backup: {err}", path.display());
        }
    }
    std::fs::rename(&tmp, path)
}

/// Reads the object, lets `change` edit it and writes it back; nothing is written
/// when the file could not be read.
pub fn update(path: &Path, change: impl FnOnce(&mut Map<String, Value>)) -> Result<Map<String, Value>> {
    let mut map = read_object(path)?;
    change(&mut map);
    write(path, &Value::Object(map.clone()))?;
    Ok(map)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("alptra-jsonfile-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        dir.join(name)
    }

    #[test]
    fn missing_is_empty() {
        assert!(read_object(&temp("missing.json")).unwrap().is_empty());
    }

    #[test]
    fn corrupt_is_an_error_and_untouched() {
        let path = temp("corrupt.json");
        std::fs::write(&path, "{\"a\": 1, ").unwrap();
        assert!(read_object(&path).is_err());
        assert!(update(&path, |map| {
            map.insert("b".into(), 2.into());
        })
        .is_err());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "{\"a\": 1, ");
    }

    #[test]
    fn not_an_object_is_untouched() {
        let path = temp("array.json");
        std::fs::write(&path, "[1]").unwrap();
        assert!(update(&path, |_| {}).is_err());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "[1]");
    }

    #[test]
    fn write_keeps_backup_and_leaves_no_temporary() {
        let path = temp("backup.json");
        write(&path, &serde_json::json!({ "a": 1 })).unwrap();
        update(&path, |map| {
            map.insert("a".into(), 2.into());
        })
        .unwrap();
        assert_eq!(backup_path(&path).file_name().unwrap(), "backup.json.bak");
        assert_eq!(read_object(&backup_path(&path)).unwrap()["a"], 1);
        assert_eq!(read_object(&path).unwrap()["a"], 2);
        assert!(!beside(&path, "tmp").exists());
    }

    #[test]
    fn byte_order_mark_is_accepted() {
        let path = temp("bom.json");
        std::fs::write(&path, "\u{feff}{\"a\": true}").unwrap();
        assert_eq!(read_object(&path).unwrap()["a"], true);
    }
}
