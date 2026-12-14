//! Renames, moves and removes channels, with the native application's rules.
//!
//! Under TKGS edits go to the operator list entries: a rename updates the entry and the scanned row, a removal
//! drops only the list entry, and a move keeps the operator's numbers and changes which channel owns each.
//! Without TKGS the stored channel rows are the list. Targeted updates (not a full rewrite) keep untouched
//! Latin-5 names byte for byte.

use std::collections::{HashMap, HashSet};
use std::path::Path;

use anyhow::Result;
use rusqlite::types::ToSql;
use rusqlite::{params, Connection, OptionalExtension, Transaction};

use super::changes;
use super::db;
use super::models::{Channel, EditResult};
use super::tkgs_received;

/// Raw `satellite.tkgs_mode` values; anything but these counts as customisable.
const TKGS_OFF: i32 = 0;
const TKGS_AUTOMATIC: i32 = 1;

pub struct ChannelEditor {
    connection: Connection,
}

impl ChannelEditor {
    pub fn open(path: Option<&Path>) -> Result<Self> {
        Ok(Self { connection: db::open(path, true)? })
    }

    /// Under an automatic TKGS list the order is the operator's, not the user's.
    pub fn can_edit(&self, satellite_id: i32) -> Result<bool> {
        Ok(self.tkgs_state(satellite_id)?.0 != TKGS_AUTOMATIC)
    }

    /// Whether this satellite is currently shown in an operator list.
    pub fn uses_tkgs_order(&self, satellite_id: i32) -> Result<bool> {
        Ok(self.active_tkgs_list(satellite_id)?.is_some())
    }

    pub fn rename(&mut self, channel: &Channel, name: &str) -> Result<EditResult> {
        let name = name.trim();
        if name.is_empty() {
            return Ok(EditResult::Failed);
        }
        if !self.can_edit(channel.satellite_id)? {
            return Ok(EditResult::NotAllowed);
        }
        let tkgs_list = self.active_tkgs_list(channel.satellite_id)?;
        if tkgs_list.is_some() {
            tkgs_received::ensure_kept(&self.connection, channel.satellite_id);
        }

        let transaction = self.connection.transaction()?;
        // The entry's name wins on the next read, so it gets the new one too.
        if let Some(list) = tkgs_list {
            let updated = transaction.execute(
                "UPDATE tkgs_service SET name = ?1 WHERE satellite_id = ?2 AND list_position = ?3 AND service_id = ?4",
                params![name, channel.satellite_id, list, channel.service_id as i32],
            )?;
            if updated == 0 {
                return Ok(EditResult::Failed);
            }
        }
        // Satellite and service are the stable identity; a cached position may be stale after a move.
        transaction.execute(
            "UPDATE channel SET name = ?1 WHERE satellite_id = ?2 AND service_id = ?3",
            params![name, channel.satellite_id, channel.service_id as i32],
        )?;
        transaction.commit()?;
        Ok(EditResult::Ok)
    }

    pub fn remove(&mut self, channel: &Channel) -> Result<EditResult> {
        if !self.can_edit(channel.satellite_id)? {
            return Ok(EditResult::NotAllowed);
        }
        let tkgs_list = self.active_tkgs_list(channel.satellite_id)?;
        if tkgs_list.is_some() {
            tkgs_received::ensure_kept(&self.connection, channel.satellite_id);
        }

        let transaction = self.connection.transaction()?;
        if let Some(list) = tkgs_list {
            // Only the list entry goes; the channel stays in the pool for a later read or scan.
            let position: Option<i64> = transaction
                .query_row(
                    "SELECT position FROM tkgs_service WHERE satellite_id = ?1 AND list_position = ?2 AND service_id = ?3",
                    params![channel.satellite_id, list, channel.service_id as i32],
                    |r| r.get(0),
                )
                .optional()?;
            let Some(position) = position else {
                return Ok(EditResult::Failed);
            };
            transaction.execute(
                "DELETE FROM tkgs_service WHERE satellite_id = ?1 AND list_position = ?2 AND position = ?3",
                params![channel.satellite_id, list, position],
            )?;
            // Positions are array indices in the native list, so the gap closes.
            close_gap(
                &transaction,
                "tkgs_service",
                "satellite_id = $sat AND list_position = $list",
                position,
                &[("$sat", &channel.satellite_id), ("$list", &list)],
            )?;
        } else {
            let position: Option<i64> = transaction
                .query_row(
                    "SELECT position FROM channel WHERE satellite_id = ?1 AND service_id = ?2 ORDER BY position LIMIT 1",
                    params![channel.satellite_id, channel.service_id as i32],
                    |r| r.get(0),
                )
                .optional()?;
            let Some(position) = position else {
                return Ok(EditResult::Failed);
            };
            transaction.execute("DELETE FROM channel WHERE position = ?1", [position])?;
            close_gap(&transaction, "channel", "1 = 1", position, &[])?;
        }
        transaction.commit()?;
        Ok(EditResult::Ok)
    }

    /// Moves a channel to where another one is, television and radio alike.
    /// Everything in between shifts one place toward the gap it left.
    pub fn move_channel(&mut self, moved: &Channel, target: &Channel) -> Result<EditResult> {
        if moved.service_id == target.service_id && moved.position == target.position {
            return Ok(EditResult::Failed);
        }
        if moved.satellite_id != target.satellite_id {
            return Ok(EditResult::Failed);
        }
        if !self.can_edit(moved.satellite_id)? {
            return Ok(EditResult::NotAllowed);
        }
        match self.active_tkgs_list(moved.satellite_id)? {
            Some(list) => self.move_in_tkgs_list(moved, target, list),
            None => self.move_in_scan_order(moved, target),
        }
    }

    /// Bulk [`Self::move_channel`] for one satellite, in one transaction. A search list takes it as the full
    /// order; an operator list deals the channels' own numbers out again. Rows already in place are not written.
    pub fn apply_order(&mut self, satellite_id: i32, service_ids: &[u16]) -> Result<EditResult> {
        if service_ids.is_empty() || service_ids.iter().collect::<HashSet<_>>().len() != service_ids.len() {
            return Ok(EditResult::Failed);
        }
        if !self.can_edit(satellite_id)? {
            return Ok(EditResult::NotAllowed);
        }
        if let Some(list) = self.active_tkgs_list(satellite_id)? {
            tkgs_received::ensure_kept(&self.connection, satellite_id);
            return self.apply_tkgs_order(satellite_id, list, service_ids);
        }
        self.apply_scan_order(satellite_id, service_ids)
    }

    /// Gives channels of an operator's list the numbers asked for, empty numbers
    /// included; only the numbers that changed are written.
    pub fn apply_numbers(&mut self, satellite_id: i32, numbers: &HashMap<u16, i32>) -> Result<EditResult> {
        if !self.can_edit(satellite_id)? {
            return Ok(EditResult::NotAllowed);
        }
        let Some(list) = self.active_tkgs_list(satellite_id)? else {
            return Ok(EditResult::Failed);
        };
        tkgs_received::ensure_kept(&self.connection, satellite_id);
        let current: HashMap<u16, i32> = self
            .connection
            .prepare("SELECT service_id, lcn FROM tkgs_service WHERE satellite_id = ?1 AND list_position = ?2")?
            .query_map(params![satellite_id, list], |r| Ok((r.get::<_, i64>(0)? as u16, r.get::<_, i64>(1)? as i32)))?
            .collect::<rusqlite::Result<_>>()?;
        if numbers.keys().any(|service| !current.contains_key(service)) {
            return Ok(EditResult::Failed);
        }

        let transaction = self.connection.transaction()?;
        {
            let mut update = transaction.prepare(UPDATE_LCN)?;
            for (&service_id, &number) in numbers {
                if current[&service_id] == number {
                    continue;
                }
                update.execute(params![number, satellite_id, list, service_id as i32])?;
            }
        }
        transaction.commit()?;
        Ok(EditResult::Ok)
    }

    /// The rows are the list sorted by LCN, so the numbers are the positions: take
    /// the numbers off, move the channel, hand them back in the same order.
    fn move_in_tkgs_list(&mut self, moved: &Channel, target: &Channel, list: i32) -> Result<EditResult> {
        tkgs_received::ensure_kept(&self.connection, moved.satellite_id);
        let mut rows: Vec<(u16, i32)> = self
            .connection
            .prepare(
                "SELECT service_id, lcn FROM tkgs_service WHERE satellite_id = ?1 AND list_position = ?2 ORDER BY position",
            )?
            .query_map(params![moved.satellite_id, list], |r| {
                Ok((r.get::<_, i64>(0)? as u16, r.get::<_, i64>(1)? as i32))
            })?
            .collect::<rusqlite::Result<_>>()?;
        // The order the list is shown in: by LCN, unnumbered entries last.
        rows.sort_by_key(|&(_, lcn)| (lcn == 0, if lcn == 0 { i32::MAX } else { lcn }));

        let from = rows.iter().position(|r| r.0 == moved.service_id);
        let to = rows.iter().position(|r| r.0 == target.service_id);
        let (Some(from), Some(to)) = (from, to) else {
            return Ok(EditResult::Failed);
        };

        let numbers: Vec<i32> = rows.iter().map(|r| r.1).collect();
        let owners = rotate(rows.iter().map(|r| r.0).collect(), from, to);

        let transaction = self.connection.transaction()?;
        {
            let mut update = transaction.prepare(UPDATE_LCN)?;
            for i in from.min(to)..=from.max(to) {
                if update.execute(params![numbers[i], moved.satellite_id, list, owners[i] as i32])? != 1 {
                    return Ok(EditResult::Failed);
                }
            }
        }
        transaction.commit()?;
        Ok(EditResult::Ok)
    }

    /// Without TKGS the order is the pool order: the satellite's channels keep the positions they hold
    /// and are dealt out again in the new order.
    fn move_in_scan_order(&mut self, moved: &Channel, target: &Channel) -> Result<EditResult> {
        if moved.position < 0 || target.position < 0 {
            return Ok(EditResult::Failed);
        }
        let positions: Vec<i32> = self
            .connection
            .prepare("SELECT position FROM channel WHERE satellite_id = ?1 ORDER BY position")?
            .query_map([moved.satellite_id], |r| Ok(r.get::<_, i64>(0)? as i32))?
            .collect::<rusqlite::Result<_>>()?;
        let from = positions.iter().position(|&p| p == moved.position);
        let to = positions.iter().position(|&p| p == target.position);
        let (Some(from), Some(to)) = (from, to) else {
            return Ok(EditResult::Failed);
        };

        let order = rotate(positions.clone(), from, to);
        let changed: Vec<(i32, i32)> = (from.min(to)..=from.max(to))
            .filter(|&i| order[i] != positions[i])
            .map(|i| (order[i], positions[i]))
            .collect();

        let transaction = self.connection.transaction()?;
        reassign_scan_positions(&transaction, &changed)?;
        transaction.commit()?;
        Ok(EditResult::Ok)
    }

    fn apply_scan_order(&mut self, satellite_id: i32, service_ids: &[u16]) -> Result<EditResult> {
        let current: Vec<(i32, u16)> = self
            .connection
            .prepare("SELECT position, service_id FROM channel WHERE satellite_id = ?1 ORDER BY position")?
            .query_map([satellite_id], |r| Ok((r.get::<_, i64>(0)? as i32, r.get::<_, i64>(1)? as u16)))?
            .collect::<rusqlite::Result<_>>()?;
        if !same_services(current.iter().map(|r| r.1), service_ids) {
            return Ok(EditResult::Failed);
        }

        let old_positions: HashMap<u16, i32> = current.iter().map(|&(p, s)| (s, p)).collect();
        let changed: Vec<(i32, i32)> = service_ids
            .iter()
            .enumerate()
            .map(|(index, service)| (old_positions[service], current[index].0))
            .filter(|(old, new)| old != new)
            .collect();
        if changed.is_empty() {
            return Ok(EditResult::Ok);
        }

        let transaction = self.connection.transaction()?;
        reassign_scan_positions(&transaction, &changed)?;
        transaction.commit()?;
        Ok(EditResult::Ok)
    }

    fn apply_tkgs_order(&mut self, satellite_id: i32, list: i32, service_ids: &[u16]) -> Result<EditResult> {
        let wanted: HashSet<u16> = service_ids.iter().copied().collect();
        let current: Vec<(u16, i32)> = self
            .connection
            .prepare(
                "SELECT service_id, lcn
                 FROM tkgs_service
                 WHERE satellite_id = ?1 AND list_position = ?2
                 ORDER BY CASE WHEN lcn = 0 THEN 1 ELSE 0 END, lcn, position",
            )?
            .query_map(params![satellite_id, list], |r| Ok((r.get::<_, i64>(0)? as u16, r.get::<_, i64>(1)? as i32)))?
            .collect::<rusqlite::Result<Vec<_>>>()?
            .into_iter()
            .filter(|(service, _)| wanted.contains(service))
            .collect();
        if !same_services(current.iter().map(|r| r.0), service_ids) {
            return Ok(EditResult::Failed);
        }

        let changed: Vec<(u16, i32)> = service_ids
            .iter()
            .zip(&current)
            .filter(|(service, row)| **service != row.0)
            .map(|(&service, row)| (service, row.1))
            .collect();
        if changed.is_empty() {
            return Ok(EditResult::Ok);
        }

        let transaction = self.connection.transaction()?;
        {
            let mut update = transaction.prepare(UPDATE_LCN)?;
            for (service_id, number) in changed {
                if update.execute(params![number, satellite_id, list, service_id as i32])? != 1 {
                    return Ok(EditResult::Failed);
                }
            }
        }
        transaction.commit()?;
        Ok(EditResult::Ok)
    }

    /// Mode and selected list; no row reads as off.
    fn tkgs_state(&self, satellite_id: i32) -> Result<(i32, i32)> {
        Ok(self
            .connection
            .query_row("SELECT tkgs_mode, selected_tkgs FROM satellite WHERE id = ?1", [satellite_id], |r| {
                Ok((db::int(r, 0)?, db::int(r, 1)?))
            })
            .optional()?
            .unwrap_or((TKGS_OFF, 0)))
    }

    /// The list the channel list is built from, the same test the reader uses:
    /// TKGS switched on and the selected list actually holding entries.
    fn active_tkgs_list(&self, satellite_id: i32) -> Result<Option<i32>> {
        let (mode, list) = self.tkgs_state(satellite_id)?;
        if mode == TKGS_OFF {
            return Ok(None);
        }
        let count: i64 = self.connection.query_row(
            "SELECT COUNT(*) FROM tkgs_service WHERE satellite_id = ?1 AND list_position = ?2",
            params![satellite_id, list],
            |r| r.get(0),
        )?;
        Ok((count > 0).then_some(list))
    }
}

impl Drop for ChannelEditor {
    fn drop(&mut self) {
        changes::closing(&self.connection, 0);
    }
}

const UPDATE_LCN: &str =
    "UPDATE tkgs_service SET lcn = ?1 WHERE satellite_id = ?2 AND list_position = ?3 AND service_id = ?4";

/// The same count and the same set.
fn same_services(current: impl Iterator<Item = u16> + Clone, wanted: &[u16]) -> bool {
    current.clone().count() == wanted.len()
        && current.collect::<HashSet<_>>() == wanted.iter().copied().collect::<HashSet<_>>()
}

/// Position is the primary key: only changed rows are parked at negative values, then moved to their destination.
fn reassign_scan_positions(transaction: &Transaction, changed: &[(i32, i32)]) -> rusqlite::Result<()> {
    if changed.is_empty() {
        return Ok(());
    }
    transaction.execute_batch(
        "CREATE TEMP TABLE IF NOT EXISTS pending_channel_order (old_position INTEGER PRIMARY KEY, new_position INTEGER NOT NULL);
         DELETE FROM pending_channel_order;",
    )?;
    {
        let mut insert =
            transaction.prepare("INSERT INTO pending_channel_order (old_position, new_position) VALUES (?1, ?2)")?;
        for &(old, new) in changed {
            insert.execute([old, new])?;
        }
    }
    transaction.execute_batch(
        "UPDATE channel SET position = -position - 1 WHERE position IN (SELECT old_position FROM pending_channel_order);
         UPDATE channel
         SET position = (SELECT new_position FROM pending_channel_order WHERE old_position = -channel.position - 1)
         WHERE position < 0
           AND EXISTS (SELECT 1 FROM pending_channel_order WHERE old_position = -channel.position - 1);
         DELETE FROM pending_channel_order;",
    )
}

/// Takes the item at `from` out and puts it at `to`.
fn rotate<T>(mut items: Vec<T>, from: usize, to: usize) -> Vec<T> {
    let item = items.remove(from);
    items.insert(to, item);
    items
}

/// Shifts every row after a removed one down by one, through negative values so
/// the primary key never sees a duplicate.
fn close_gap(
    transaction: &Transaction,
    table: &str,
    scope: &str,
    removed: i64,
    args: &[(&str, &dyn ToSql)],
) -> rusqlite::Result<()> {
    let mut with_removed = args.to_vec();
    with_removed.push(("$removed", &removed));
    transaction.execute(
        &format!("UPDATE {table} SET position = -position WHERE {scope} AND position > $removed"),
        with_removed.as_slice(),
    )?;
    transaction
        .execute(&format!("UPDATE {table} SET position = -position - 1 WHERE {scope} AND position < 0"), args)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::catalog::models::Transponder;
    use crate::catalog::setup::SCHEMA;

    struct Db {
        _dir: tempfile::TempDir,
        path: std::path::PathBuf,
    }

    impl Db {
        fn new() -> Self {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("dtv.db");
            Connection::open(&path).unwrap().execute_batch(SCHEMA).unwrap();
            Self { _dir: dir, path }
        }

        fn conn(&self) -> Connection {
            Connection::open(&self.path).unwrap()
        }

        fn editor(&self) -> ChannelEditor {
            ChannelEditor::open(Some(&self.path)).unwrap()
        }
    }

    fn satellite(c: &Connection, id: i32, mode: i32, list: i32) {
        c.execute(
            "INSERT INTO satellite (id, name, orbital_tenths, diseqc_port, lnb_low, lnb_high, lnb_switch, tkgs_mode, selected_tkgs)
             VALUES (?1, 'S', 420, 0, 9750, 10600, 11700, ?2, ?3)",
            params![id, mode, list],
        )
        .unwrap();
    }

    fn scanned(c: &Connection, position: i32, satellite_id: i32, service_id: i32, name: &[u8]) {
        c.execute(
            "INSERT INTO channel (position, satellite_id, transponder_pos, service_id, pmt_pid, video_pid, audio_pid,
                                  service_type, video_stream_type, audio_stream_type, has_video, has_audio, scrambled, name, provider)
             VALUES (?1, ?2, 0, ?3, 100, 101, 102, 1, 2, 3, 1, 1, 0, CAST(?4 AS TEXT), '')",
            params![position, satellite_id, service_id, name],
        )
        .unwrap();
    }

    fn entry(c: &Connection, satellite_id: i32, list: i32, position: i32, service_id: i32, lcn: i32) {
        c.execute(
            "INSERT INTO tkgs_service (satellite_id, list_position, position, service_id, lcn, video_pid, audio_pid,
                                       frequency, symbol_rate, polarization, service_type, category, scrambled, name)
             VALUES (?1, ?2, ?3, ?4, ?5, 0, 0, 12000, 27500, 'V', 1, 0, 0, 'E' || ?4)",
            params![satellite_id, list, position, service_id, lcn],
        )
        .unwrap();
    }

    fn channel(satellite_id: i32, service_id: u16, position: i32) -> Channel {
        Channel {
            number: 0,
            position,
            satellite_id,
            service_id,
            pmt_pid: 0,
            video_pid: 0,
            audio_pid: 0,
            teletext_pid: 0,
            ca_system_id: 0,
            ca_pid: 0,
            has_video: true,
            has_audio: true,
            scrambled: false,
            favourite: false,
            categories: String::new(),
            name: String::new(),
            transponder: Transponder {
                satellite_id,
                position: 0,
                frequency_mhz: 0,
                symbol_rate_ksps: 0,
                polarisation: 'V',
            },
        }
    }

    fn pool(c: &Connection) -> Vec<(i32, i32, i32)> {
        c.prepare("SELECT position, satellite_id, service_id FROM channel ORDER BY position")
            .unwrap()
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .unwrap()
            .map(|r| r.unwrap())
            .collect()
    }

    fn lcns(c: &Connection, satellite_id: i32, list: i32) -> Vec<(i32, i32, i32)> {
        c.prepare("SELECT position, service_id, lcn FROM tkgs_service WHERE satellite_id = ?1 AND list_position = ?2 ORDER BY position")
            .unwrap()
            .query_map([satellite_id, list], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .unwrap()
            .map(|r| r.unwrap())
            .collect()
    }

    #[test]
    fn scan_move_reuses_the_satellites_positions_only() {
        let db = Db::new();
        let c = db.conn();
        satellite(&c, 1, 0, 0);
        satellite(&c, 2, 0, 0);
        scanned(&c, 0, 1, 10, b"A");
        scanned(&c, 1, 2, 99, b"X");
        scanned(&c, 2, 1, 11, b"B");
        scanned(&c, 3, 1, 12, b"C");
        let mut editor = db.editor();
        assert_eq!(editor.move_channel(&channel(1, 12, 3), &channel(1, 10, 0)).unwrap(), EditResult::Ok);
        assert_eq!(pool(&c), vec![(0, 1, 12), (1, 2, 99), (2, 1, 10), (3, 1, 11)]);
        assert_eq!(editor.move_channel(&channel(1, 12, 0), &channel(2, 99, 1)).unwrap(), EditResult::Failed);
        assert_eq!(editor.move_channel(&channel(1, 12, 0), &channel(1, 12, 0)).unwrap(), EditResult::Failed);
    }

    #[test]
    fn scan_remove_closes_the_gap_and_keeps_untouched_bytes() {
        let db = Db::new();
        let c = db.conn();
        satellite(&c, 1, 0, 0);
        scanned(&c, 0, 1, 10, b"A");
        scanned(&c, 1, 1, 11, b"B");
        scanned(&c, 2, 1, 12, &[0x49, 0xFE, 0x4B]);
        let mut editor = db.editor();
        assert_eq!(editor.remove(&channel(1, 11, 1)).unwrap(), EditResult::Ok);
        assert_eq!(pool(&c), vec![(0, 1, 10), (1, 1, 12)]);
        let raw: Vec<u8> =
            c.query_row("SELECT CAST(name AS BLOB) FROM channel WHERE position = 1", [], |r| r.get(0)).unwrap();
        assert_eq!(raw, vec![0x49, 0xFE, 0x4B]);
        assert_eq!(editor.remove(&channel(1, 77, 5)).unwrap(), EditResult::Failed);
    }

    #[test]
    fn apply_scan_order_needs_the_whole_set() {
        let db = Db::new();
        let c = db.conn();
        satellite(&c, 1, 0, 0);
        scanned(&c, 0, 1, 10, b"A");
        scanned(&c, 1, 1, 11, b"B");
        scanned(&c, 2, 1, 12, b"C");
        let mut editor = db.editor();
        assert_eq!(editor.apply_order(1, &[12, 10]).unwrap(), EditResult::Failed);
        assert_eq!(editor.apply_order(1, &[12, 12, 10]).unwrap(), EditResult::Failed);
        assert_eq!(editor.apply_order(1, &[11, 12, 10]).unwrap(), EditResult::Ok);
        assert_eq!(pool(&c), vec![(0, 1, 11), (1, 1, 12), (2, 1, 10)]);
    }

    #[test]
    fn tkgs_move_keeps_numbers_and_changes_owners() {
        let db = Db::new();
        let c = db.conn();
        satellite(&c, 1, 2, 0);
        entry(&c, 1, 0, 0, 10, 5);
        entry(&c, 1, 0, 1, 11, 0);
        entry(&c, 1, 0, 2, 12, 1);
        entry(&c, 1, 0, 3, 13, 3);
        c.execute("INSERT INTO tkgs_list (satellite_id, position, list_id, name) VALUES (1, 0, 42, 'L')", []).unwrap();
        let mut editor = db.editor();
        assert!(editor.uses_tkgs_order(1).unwrap());
        // Shown order: 12 (1), 13 (3), 10 (5), 11 (0).
        assert_eq!(editor.move_channel(&channel(1, 10, -1), &channel(1, 12, -1)).unwrap(), EditResult::Ok);
        assert_eq!(lcns(&c, 1, 0), vec![(0, 10, 1), (1, 11, 0), (2, 12, 3), (3, 13, 5)]);
        // The list as it stood was kept as the one received.
        let kept: i64 =
            c.query_row("SELECT COUNT(*) FROM tkgs_received WHERE satellite_id = 1", [], |r| r.get(0)).unwrap();
        assert_eq!(kept, 4);
    }

    #[test]
    fn tkgs_order_and_numbers() {
        let db = Db::new();
        let c = db.conn();
        satellite(&c, 1, 2, 0);
        entry(&c, 1, 0, 0, 10, 1);
        entry(&c, 1, 0, 1, 11, 2);
        entry(&c, 1, 0, 2, 12, 7);
        let mut editor = db.editor();
        assert_eq!(editor.apply_order(1, &[12, 10]).unwrap(), EditResult::Ok);
        assert_eq!(lcns(&c, 1, 0), vec![(0, 10, 7), (1, 11, 2), (2, 12, 1)]);
        assert_eq!(editor.apply_order(1, &[12, 99]).unwrap(), EditResult::Failed);

        let numbers = HashMap::from([(10u16, 9), (11u16, 2)]);
        assert_eq!(editor.apply_numbers(1, &numbers).unwrap(), EditResult::Ok);
        assert_eq!(lcns(&c, 1, 0), vec![(0, 10, 9), (1, 11, 2), (2, 12, 1)]);
        assert_eq!(editor.apply_numbers(1, &HashMap::from([(55u16, 1)])).unwrap(), EditResult::Failed);
    }

    #[test]
    fn tkgs_remove_takes_only_the_entry_and_rename_writes_both() {
        let db = Db::new();
        let c = db.conn();
        satellite(&c, 1, 2, 0);
        entry(&c, 1, 0, 0, 10, 1);
        entry(&c, 1, 0, 1, 11, 2);
        entry(&c, 1, 0, 2, 12, 3);
        scanned(&c, 0, 1, 11, b"B");
        let mut editor = db.editor();
        assert_eq!(editor.rename(&channel(1, 11, 0), "  New  ").unwrap(), EditResult::Ok);
        let names: (String, String) = c
            .query_row(
                "SELECT (SELECT name FROM tkgs_service WHERE service_id = 11), (SELECT name FROM channel WHERE service_id = 11)",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(names, ("New".into(), "New".into()));
        assert_eq!(editor.rename(&channel(1, 11, 0), "  ").unwrap(), EditResult::Failed);
        assert_eq!(editor.rename(&channel(1, 99, -1), "X").unwrap(), EditResult::Failed);

        assert_eq!(editor.remove(&channel(1, 11, 0)).unwrap(), EditResult::Ok);
        assert_eq!(lcns(&c, 1, 0), vec![(0, 10, 1), (1, 12, 3)]);
        assert_eq!(pool(&c), vec![(0, 1, 11)]);
    }

    #[test]
    fn automatic_list_is_not_editable() {
        let db = Db::new();
        let c = db.conn();
        satellite(&c, 1, 1, 0);
        entry(&c, 1, 0, 0, 10, 1);
        entry(&c, 1, 0, 1, 11, 2);
        let mut editor = db.editor();
        assert!(!editor.can_edit(1).unwrap());
        assert_eq!(editor.rename(&channel(1, 10, -1), "X").unwrap(), EditResult::NotAllowed);
        assert_eq!(editor.remove(&channel(1, 10, -1)).unwrap(), EditResult::NotAllowed);
        assert_eq!(editor.apply_order(1, &[11, 10]).unwrap(), EditResult::NotAllowed);
        // An empty selected list falls back to the scan order.
        assert!(editor.can_edit(5).unwrap());
        assert!(!editor.uses_tkgs_order(5).unwrap());
    }
}
