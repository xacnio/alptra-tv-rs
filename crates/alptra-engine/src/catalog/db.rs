//! Opening the channel database and reading its columns the way both apps agree on.

use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{bail, Result};
use rusqlite::types::ValueRef;
use rusqlite::{Connection, OpenFlags, Row};

use crate::{data_folder, text};

pub const NULL_PID: u16 = 0x1FFF;

/// `dtv.db` in the data folder.
pub fn default_path() -> PathBuf {
    data_folder::root().join("dtv.db")
}

pub fn open(path: Option<&Path>, writable: bool) -> Result<Connection> {
    let file = path.map(Path::to_path_buf).unwrap_or_else(default_path);
    if !file.is_file() {
        bail!("The channel database was not found: {}", file.display());
    }
    let flags = if writable { OpenFlags::SQLITE_OPEN_READ_WRITE } else { OpenFlags::SQLITE_OPEN_READ_ONLY }
        | OpenFlags::SQLITE_OPEN_NO_MUTEX
        | OpenFlags::SQLITE_OPEN_PRIVATE_CACHE;
    let connection = Connection::open_with_flags(&file, flags)?;
    connection.busy_timeout(Duration::from_secs(30))?;
    Ok(connection)
}

/// Names were written by the native app as Latin-5 into UTF-8 columns; queries
/// CAST them to BLOB so the raw bytes reach the shared decoder.
pub fn text(row: &Row, index: usize) -> rusqlite::Result<String> {
    Ok(match row.get_ref(index)? {
        ValueRef::Null => String::new(),
        ValueRef::Blob(bytes) | ValueRef::Text(bytes) => text::decode_dtv(bytes),
        ValueRef::Integer(v) => v.to_string(),
        ValueRef::Real(v) => v.to_string(),
    })
}

/// 8191 is the null pid: unknown, the daemon learns it from the tables.
pub fn pid(row: &Row, index: usize) -> rusqlite::Result<u16> {
    let value: i64 = row.get(index)?;
    Ok(u16::try_from(value).unwrap_or(NULL_PID))
}

pub fn int(row: &Row, index: usize) -> rusqlite::Result<i32> {
    let value: i64 = row.get(index)?;
    Ok(value as i32)
}

pub fn flag(row: &Row, index: usize) -> rusqlite::Result<bool> {
    Ok(int(row, index)? != 0)
}

pub fn polarisation(text: &str) -> char {
    text.chars().next().map(|c| c.to_ascii_uppercase()).unwrap_or('V')
}

/// Rows changed through this connection since it opened.
pub fn total_changes(connection: &Connection) -> i64 {
    unsafe { rusqlite::ffi::sqlite3_total_changes64(connection.handle()) }
}
