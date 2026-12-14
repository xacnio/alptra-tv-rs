//! Key and remote bindings, kept in two places on purpose.
//!
//! The native `input_map` holds remote codes for the native app's thirteen actions, in its own format, so a
//! remote taught in either program works in both; its keyboard rows are left alone. Everything else is one
//! JSON value in `setting`, which the native app never reads.

use std::collections::BTreeMap;
use std::path::Path;

use anyhow::Result;
use rusqlite::{params, Connection, OptionalExtension};

use super::db::{self, int, text};
use crate::text::decode_dtv;

/// The setting that carries this application's own bindings.
pub const APP_BINDINGS_KEY: &str = "cs_input_map";

/// A remote the user added: `hid:VVVV:PPPP` and the name it was given.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InputDevice {
    pub id: String,
    pub name: String,
}

/// A code and how it is pressed (single, double, triple, hold), numbered as natively.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct InputCode {
    pub code: u32,
    pub gesture: i32,
}

pub struct InputBindingStore {
    connection: Connection,
}

impl InputBindingStore {
    pub fn open(path: Option<&Path>) -> Result<Self> {
        let connection = db::open(path, true)?;
        // The native statements, so a database either program made first suits both.
        connection.execute_batch(
            "CREATE TABLE IF NOT EXISTS input_device (
               id   TEXT PRIMARY KEY,
               name TEXT NOT NULL);
             CREATE TABLE IF NOT EXISTS input_map (
               device  TEXT    NOT NULL,
               action  INTEGER NOT NULL,
               code    INTEGER NOT NULL,
               gesture INTEGER NOT NULL DEFAULT 0,
               PRIMARY KEY (device, action));",
        )?;
        Ok(Self { connection })
    }

    pub fn devices(&self) -> Result<Vec<InputDevice>> {
        Ok(self
            .connection
            .prepare("SELECT id, CAST(name AS BLOB) FROM input_device ORDER BY rowid")?
            .query_map([], |r| Ok(InputDevice { id: text(r, 0)?, name: text(r, 1)? }))?
            .collect::<rusqlite::Result<_>>()?)
    }

    pub fn add_device(&self, id: &str, name: &str) -> Result<()> {
        self.connection.execute("INSERT OR IGNORE INTO input_device (id, name) VALUES (?1, ?2)", params![id, name])?;
        Ok(())
    }

    pub fn rename_device(&self, id: &str, name: &str) -> Result<()> {
        self.connection.execute("UPDATE input_device SET name = ?2 WHERE id = ?1", params![id, name])?;
        Ok(())
    }

    /// Forgets a remote and every code taught for it, as natively.
    pub fn remove_device(&mut self, id: &str) -> Result<()> {
        let transaction = self.connection.transaction()?;
        transaction.execute("DELETE FROM input_device WHERE id = ?1", [id])?;
        transaction.execute("DELETE FROM input_map WHERE device = ?1", [id])?;
        transaction.commit()?;
        Ok(())
    }

    /// A device's native rows, by native action number.
    pub fn native_codes(&self, device: &str) -> Result<BTreeMap<i32, InputCode>> {
        let mut codes = BTreeMap::new();
        let mut statement = self.connection.prepare("SELECT action, code, gesture FROM input_map WHERE device = ?1")?;
        let mut rows = statement.query([device])?;
        while let Some(r) = rows.next()? {
            // Stored as a signed 32-bit integer by the native cast.
            let code = r.get::<_, i64>(1)? as u32;
            if code != 0 {
                codes.insert(int(r, 0)?, InputCode { code, gesture: int(r, 2)? });
            }
        }
        Ok(codes)
    }

    /// Teaches or forgets (code 0) one native action's code, with the native upsert.
    pub fn set_native_code(&self, device: &str, action: i32, code: InputCode) -> Result<()> {
        if code.code == 0 {
            self.connection
                .execute("DELETE FROM input_map WHERE device = ?1 AND action = ?2", params![device, action])?;
        } else {
            self.connection.execute(
                "INSERT INTO input_map (device, action, code, gesture) VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT(device, action) DO UPDATE SET code = excluded.code, gesture = excluded.gesture",
                params![device, action, code.code as i32, code.gesture],
            )?;
        }
        Ok(())
    }

    /// This application's own bindings as stored, or empty.
    pub fn app_bindings_json(&self) -> Result<String> {
        let value: Option<Vec<u8>> = self
            .connection
            .query_row("SELECT CAST(value AS BLOB) FROM setting WHERE key = ?1", [APP_BINDINGS_KEY], |r| r.get(0))
            .optional()?;
        Ok(value.map(|bytes| decode_dtv(&bytes)).unwrap_or_default())
    }

    pub fn set_app_bindings_json(&self, json: &str) -> Result<()> {
        self.connection.execute(
            "INSERT INTO setting (key, value) VALUES (?1, ?2) ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![APP_BINDINGS_KEY, json],
        )?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn store() -> (tempfile::TempDir, InputBindingStore) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("dtv.db");
        Connection::open(&path).unwrap().execute_batch(super::super::setup::SCHEMA).unwrap();
        let store = InputBindingStore::open(Some(&path)).unwrap();
        (dir, store)
    }

    #[test]
    fn devices_and_native_codes() {
        let (_dir, mut store) = store();
        store.add_device("hid:0001:0002", "Remote").unwrap();
        store.add_device("hid:0001:0002", "Ignored").unwrap();
        store.add_device("hid:0003:0004", "Other").unwrap();
        store.rename_device("hid:0003:0004", "Kumanda Ş").unwrap();
        let devices = store.devices().unwrap();
        assert_eq!(devices.len(), 2);
        assert_eq!(devices[0].name, "Remote");
        assert_eq!(devices[1].name, "Kumanda Ş");

        let high = InputCode { code: 0xC00F_0001, gesture: 2 };
        store.set_native_code("hid:0001:0002", 4, high).unwrap();
        store.set_native_code("hid:0001:0002", 5, InputCode { code: 7, gesture: 0 }).unwrap();
        store.set_native_code("hid:0001:0002", 5, InputCode { code: 8, gesture: 1 }).unwrap();
        let stored: i64 = store
            .connection
            .query_row("SELECT code FROM input_map WHERE action = 4", [], |r| r.get(0))
            .unwrap();
        assert!(stored < 0, "kept as a signed 32-bit value");
        let codes = store.native_codes("hid:0001:0002").unwrap();
        assert_eq!(codes[&4], high);
        assert_eq!(codes[&5], InputCode { code: 8, gesture: 1 });

        store.set_native_code("hid:0001:0002", 5, InputCode { code: 0, gesture: 0 }).unwrap();
        assert_eq!(store.native_codes("hid:0001:0002").unwrap().len(), 1);

        store.remove_device("hid:0001:0002").unwrap();
        assert_eq!(store.devices().unwrap().len(), 1);
        assert!(store.native_codes("hid:0001:0002").unwrap().is_empty());
    }

    #[test]
    fn app_bindings_round_trip() {
        let (_dir, store) = store();
        assert_eq!(store.app_bindings_json().unwrap(), "");
        store.set_app_bindings_json("{\"a\":1}").unwrap();
        store.set_app_bindings_json("{\"b\":2}").unwrap();
        assert_eq!(store.app_bindings_json().unwrap(), "{\"b\":2}");
        // Latin-5 bytes a native write left behind still read.
        store.connection.execute("UPDATE setting SET value = CAST(X'DE' AS TEXT) WHERE key = ?1", [APP_BINDINGS_KEY]).unwrap();
        assert_eq!(store.app_bindings_json().unwrap(), "Ş");
    }
}
