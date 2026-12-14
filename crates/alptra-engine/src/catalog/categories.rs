//! Categories and filing channels under them. Allowed on any list, the automatic TKGS one included:
//! like favourites they are stored on the channel row, never on the TKGS entry.

use std::collections::BTreeMap;
use std::path::Path;

use anyhow::Result;
use rusqlite::{params, Connection, OptionalExtension, Transaction};

use super::changes;
use super::db::{self, int, text};
use super::models::{category_codes, Category, Channel, EditResult};

pub struct CategoryEditor {
    connection: Connection,
}

impl CategoryEditor {
    pub fn open(path: Option<&Path>) -> Result<Self> {
        Ok(Self { connection: db::open(path, true)? })
    }

    pub fn categories(&self, satellite_id: i32) -> Result<Vec<Category>> {
        categories_of(&self.connection, satellite_id)
    }

    /// Every satellite's categories as one menu; a code is listed once, by the first satellite with it.
    pub fn categories_of_all(&self, satellite_ids: &[i32]) -> Result<Vec<Category>> {
        let mut merged: Vec<Category> = Vec::new();
        let mut seen = Vec::new();
        for &id in satellite_ids {
            if seen.contains(&id) {
                continue;
            }
            seen.push(id);
            for category in self.categories(id)? {
                if merged.iter().all(|known| known.code != category.code) {
                    let position = merged.len() as i32;
                    merged.push(Category { position, ..category });
                }
            }
        }
        Ok(merged)
    }

    /// One user category under one code on every satellite; None when the name is
    /// empty, there is no satellite, or one of them is full.
    pub fn add_user_category_all(&mut self, satellite_ids: &[i32], name: &str) -> Result<Option<i32>> {
        let name = name.trim();
        if name.is_empty() || satellite_ids.is_empty() {
            return Ok(None);
        }
        let mut existing = BTreeMap::new();
        for &id in satellite_ids {
            existing.entry(id).or_insert(self.categories(id)?);
        }
        if existing.values().any(|c| c.len() >= category_codes::MAX_PER_SATELLITE) {
            return Ok(None);
        }
        let mut code = category_codes::USER_BASE;
        while existing.values().any(|c| c.iter().any(|c| c.code == code)) {
            code += 1;
        }
        let transaction = self.connection.transaction()?;
        for (id, categories) in &existing {
            transaction.execute(
                "INSERT INTO tkgs_category (satellite_id, position, code, user_defined, name) VALUES (?1, ?2, ?3, 1, ?4)",
                params![id, categories.len() as i32, code, name],
            )?;
        }
        transaction.commit()?;
        Ok(Some(code))
    }

    pub fn delete_user_category_all(&mut self, satellite_ids: &[i32], code: i32) -> Result<EditResult> {
        let mut result = EditResult::Failed;
        let mut seen = Vec::new();
        for &id in satellite_ids {
            if seen.contains(&id) {
                continue;
            }
            seen.push(id);
            let one = self.delete_user_category(id, code)?;
            if one == EditResult::Ok || (one == EditResult::NotAllowed && result == EditResult::Failed) {
                result = one;
            }
        }
        Ok(result)
    }

    /// Files the channel under the category, or takes it out.
    pub fn toggle(&self, channel: &Channel, code: i32) -> Result<EditResult> {
        if code == category_codes::ALL || channel.position < 0 {
            return Ok(EditResult::Failed);
        }
        let filed: Option<String> = self
            .connection
            .query_row("SELECT categories FROM channel WHERE position = ?1", [channel.position], |r| r.get(0))
            .optional()?;
        let mut codes = category_codes::parse(filed.as_deref());
        if codes.contains(&code) {
            codes.retain(|&c| c != code);
        } else {
            // Eight slots, as in the native pool.
            if codes.len() >= category_codes::MAX_PER_CHANNEL {
                return Ok(EditResult::Failed);
            }
            codes.push(code);
        }
        self.connection.execute(
            "UPDATE channel SET categories = ?1 WHERE position = ?2",
            params![category_codes::format(&codes), channel.position],
        )?;
        Ok(EditResult::Ok)
    }

    pub fn add_user_category(&self, satellite_id: i32, name: &str) -> Result<Option<i32>> {
        let name = name.trim();
        if name.is_empty() {
            return Ok(None);
        }
        let existing = self.categories(satellite_id)?;
        if existing.len() >= category_codes::MAX_PER_SATELLITE {
            return Ok(None);
        }
        let mut code = category_codes::USER_BASE;
        while existing.iter().any(|c| c.code == code) {
            code += 1;
        }
        // Positions are dense; a new one goes at the end.
        self.connection.execute(
            "INSERT INTO tkgs_category (satellite_id, position, code, user_defined, name) VALUES (?1, ?2, ?3, 1, ?4)",
            params![satellite_id, existing.len() as i32, code, name],
        )?;
        Ok(Some(code))
    }

    /// The operator's genres come and go with the list; only the user's are deleted.
    pub fn delete_user_category(&mut self, satellite_id: i32, code: i32) -> Result<EditResult> {
        let Some(category) = self.categories(satellite_id)?.into_iter().find(|c| c.code == code) else {
            return Ok(EditResult::Failed);
        };
        if !category.user_defined {
            return Ok(EditResult::NotAllowed);
        }
        let transaction = self.connection.transaction()?;
        transaction.execute(
            "DELETE FROM tkgs_category WHERE satellite_id = ?1 AND position = ?2",
            params![satellite_id, category.position],
        )?;
        close_gap(&transaction, satellite_id, category.position)?;
        // Stripped from the whole pool, as the native app does.
        let filed: Vec<(i64, Vec<i32>)> = transaction
            .prepare("SELECT position, categories FROM channel WHERE categories <> ''")?
            .query_map([], |r| Ok((r.get::<_, i64>(0)?, category_codes::parse(Some(&r.get::<_, String>(1)?)))))?
            .filter_map(|row| row.ok())
            .filter(|(_, codes)| codes.contains(&code))
            .collect();
        for (position, mut codes) in filed {
            codes.retain(|&c| c != code);
            transaction.execute(
                "UPDATE channel SET categories = ?1 WHERE position = ?2",
                params![category_codes::format(&codes), position],
            )?;
        }
        transaction.commit()?;
        Ok(EditResult::Ok)
    }
}

impl Drop for CategoryEditor {
    fn drop(&mut self) {
        changes::closing(&self.connection, 0);
    }
}

pub(crate) fn categories_of(connection: &Connection, satellite_id: i32) -> Result<Vec<Category>> {
    Ok(connection
        .prepare(
            "SELECT position, code, user_defined, CAST(name AS BLOB) FROM tkgs_category WHERE satellite_id = ?1 ORDER BY position",
        )?
        .query_map([satellite_id], |r| {
            Ok(Category { position: int(r, 0)?, code: int(r, 1)?, user_defined: int(r, 2)? != 0, name: text(r, 3)? })
        })?
        .collect::<rusqlite::Result<_>>()?)
}

/// Closes the gap through negative values so the primary key never sees a duplicate.
fn close_gap(transaction: &Transaction, satellite_id: i32, position: i32) -> rusqlite::Result<()> {
    transaction.execute(
        "UPDATE tkgs_category SET position = -position WHERE satellite_id = ?1 AND position > ?2",
        params![satellite_id, position],
    )?;
    transaction.execute(
        "UPDATE tkgs_category SET position = -position - 1 WHERE satellite_id = ?1 AND position < 0",
        [satellite_id],
    )?;
    Ok(())
}
