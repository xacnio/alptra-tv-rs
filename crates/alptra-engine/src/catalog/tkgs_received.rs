//! The operator's list as last received, kept beside the user's customised list so a new reading merges into it.
//! This application's own table; the native one never reads it.

use std::collections::HashMap;

use rusqlite::types::ValueRef;
use rusqlite::{params, Connection, Row};

use super::models::TkgsListRow;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    pub lcn: i32,
    /// The stored bytes, compared as they are.
    pub name: Vec<u8>,
}

pub type Received = HashMap<i64, HashMap<u16, Entry>>;

pub fn create_table(connection: &Connection) -> rusqlite::Result<()> {
    connection.execute_batch(
        "CREATE TABLE IF NOT EXISTS tkgs_received (
           satellite_id INTEGER NOT NULL,
           list_id      INTEGER NOT NULL,
           service_id   INTEGER NOT NULL,
           lcn          INTEGER NOT NULL,
           name         TEXT    NOT NULL,
           PRIMARY KEY (satellite_id, list_id, service_id))",
    )
}

/// Before the first edit of a list received before this table existed, the list
/// as it stands is taken as the one received.
pub fn ensure_kept(connection: &Connection, satellite_id: i32) {
    let keep = || -> rusqlite::Result<()> {
        create_table(connection)?;
        let any: i64 = connection.query_row(
            "SELECT EXISTS (SELECT 1 FROM tkgs_received WHERE satellite_id = ?1)",
            [satellite_id],
            |r| r.get(0),
        )?;
        if any != 0 {
            return Ok(());
        }
        connection.execute(
            "INSERT OR IGNORE INTO tkgs_received (satellite_id, list_id, service_id, lcn, name)
             SELECT s.satellite_id, l.list_id, s.service_id, s.lcn, s.name
             FROM tkgs_service s
             JOIN tkgs_list l ON l.satellite_id = s.satellite_id AND l.position = s.list_position
             WHERE s.satellite_id = ?1",
            [satellite_id],
        )?;
        Ok(())
    };
    // A database without the operator's list tables has nothing to keep.
    let _ = keep();
}

/// What was received per list id; None where nothing was kept for the satellite.
pub fn read(connection: &Connection, satellite_id: i32) -> rusqlite::Result<Option<Received>> {
    create_table(connection)?;
    let mut statement = connection
        .prepare("SELECT list_id, service_id, lcn, CAST(name AS BLOB) FROM tkgs_received WHERE satellite_id = ?1")?;
    let mut rows = statement.query([satellite_id])?;
    let mut lists: Received = HashMap::new();
    while let Some(row) = rows.next()? {
        let list_id: i64 = row.get(0)?;
        let service_id: i64 = row.get(1)?;
        let lcn: i64 = row.get(2)?;
        lists.entry(list_id).or_default().insert(service_id as u16, Entry { lcn: lcn as i32, name: bytes(row, 3)? });
    }
    Ok((!lists.is_empty()).then_some(lists))
}

/// Run inside the caller's transaction.
pub fn replace(connection: &Connection, satellite_id: i32, lists: &[TkgsListRow]) -> rusqlite::Result<()> {
    create_table(connection)?;
    connection.execute("DELETE FROM tkgs_received WHERE satellite_id = ?1", [satellite_id])?;
    let mut insert = connection.prepare(
        "INSERT OR IGNORE INTO tkgs_received (satellite_id, list_id, service_id, lcn, name) VALUES (?1, ?2, ?3, ?4, ?5)",
    )?;
    for list in lists {
        for entry in &list.services {
            insert.execute(params![
                satellite_id,
                list.list_id as i64,
                entry.service_id as i64,
                entry.lcn as i64,
                entry.name
            ])?;
        }
    }
    Ok(())
}

/// A column's raw bytes; text that is not a blob as its UTF-8.
pub fn bytes(row: &Row, index: usize) -> rusqlite::Result<Vec<u8>> {
    Ok(match row.get_ref(index)? {
        ValueRef::Null => Vec::new(),
        ValueRef::Blob(b) | ValueRef::Text(b) => b.to_vec(),
        ValueRef::Integer(v) => v.to_string().into_bytes(),
        ValueRef::Real(v) => v.to_string().into_bytes(),
    })
}
