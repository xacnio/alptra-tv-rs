//! The writing side of the database; the reader is read-only. Sharing the file with the native application
//! is safe because only one program can hold the receiver at a time.

use std::collections::{HashMap, HashSet};
use std::hash::Hash;
use std::path::Path;

use anyhow::{bail, Result};
use rusqlite::types::{ToSqlOutput, ValueRef};
use rusqlite::{params, Connection, OptionalExtension, ToSql};

use super::changes;
use super::db::{self, int, polarisation, text};
use super::models::{Satellite, TkgsListRow, TkgsMode, TkgsServiceRow, Transponder};
use super::reader;
use super::satellites::CatalogSatellite;
use super::scan_merge::{ScanChannelRow, ScanMergeReport, ShownListEntry, ShownListReport};
use super::settings_schema::{SettingDefinition, SettingKind, SettingValue};
use super::tkgs_received::{self, Entry};
use crate::text::decode_dtv;

pub use super::tkgs_store::{
    TkgsCarrier, TkgsCategoryRow, TkgsChangeSet, TkgsListChange, TkgsStoredList, TkgsUpdateReport,
};

// --- the writer ---

/// The native catalogue's version (DTV_DEFAULT_CATALOG_VERSION); stamped so it does not refresh what was just written.
const CATALOG_VERSION: i32 = 4;

/// Where a moved row waits while the gap behind it closes.
const PARKED: i64 = -1_000_000;

pub struct CatalogWriter {
    connection: Connection,
    /// Rows written through `set_text`, told apart from the list's on closing.
    setting_rows: i64,
}

impl Drop for CatalogWriter {
    fn drop(&mut self) {
        changes::closing(&self.connection, self.setting_rows);
    }
}

impl CatalogWriter {
    pub fn open(path: Option<&Path>) -> Result<Self> {
        Ok(Self { connection: db::open(path, true)?, setting_rows: 0 })
    }

    pub fn get_int(&self, key: &str, fallback: i32) -> i32 {
        self.get_text(key, "").trim().parse().unwrap_or(fallback)
    }

    pub fn get_text(&self, key: &str, fallback: &str) -> String {
        reader::setting_text(&self.connection, key).unwrap_or_else(|| fallback.to_owned())
    }

    pub fn set_int(&mut self, key: &str, value: i32) -> Result<()> {
        self.set_text(key, &value.to_string())
    }

    /// Written as UTF-8; both applications decode strict UTF-8 first, Latin-5 on failure.
    pub fn set_text(&mut self, key: &str, value: &str) -> Result<()> {
        self.setting_rows += upsert_setting(&self.connection, key, value)? as i64;
        changes::setting_written(key);
        Ok(())
    }

    /// Current value of a schema entry, typed the way the entry describes it.
    pub fn read(&self, setting: &SettingDefinition) -> SettingValue {
        match setting.kind {
            SettingKind::Toggle => SettingValue::Bool(self.get_int(setting.key, setting.default.as_int()) != 0),
            SettingKind::Number | SettingKind::Choice | SettingKind::UtcOffset => {
                SettingValue::Int(self.get_int(setting.key, setting.default.as_int()))
            }
            _ => SettingValue::Text(self.get_text(setting.key, &setting.default.as_text())),
        }
    }

    pub fn write(&mut self, setting: &SettingDefinition, value: &SettingValue) -> Result<()> {
        match setting.kind {
            SettingKind::Toggle => self.set_int(setting.key, i32::from(matches!(value, SettingValue::Bool(true)))),
            SettingKind::Number | SettingKind::UtcOffset | SettingKind::Choice => {
                let number = match value {
                    SettingValue::Bool(b) => i32::from(*b),
                    SettingValue::Int(i) => *i,
                    SettingValue::Text(t) => match t.trim().parse() {
                        Ok(i) => i,
                        Err(_) => bail!("Not a number for {}: {t}", setting.key),
                    },
                };
                self.set_int(setting.key, number)
            }
            _ => {
                let text = match value {
                    // As .NET writes a boolean.
                    SettingValue::Bool(b) => (if *b { "True" } else { "False" }).to_owned(),
                    SettingValue::Int(i) => i.to_string(),
                    SettingValue::Text(t) => t.clone(),
                };
                self.set_text(setting.key, &text)
            }
        }
    }

    // --- the dish, and what it is pointed at ---

    /// Every satellite, hidden ones too, in the order the native application lists them.
    pub fn satellites(&self) -> Result<Vec<Satellite>> {
        Ok(self
            .connection
            .prepare(
                "SELECT id, CAST(name AS BLOB), orbital_tenths, diseqc_port, lnb_low,
                        lnb_high, lnb_switch, diseqc_unc, tone_burst, diseqc_repeat,
                        tone_mode, lnb_power, tkgs_mode, selected_tkgs
                 FROM satellite
                 ORDER BY id",
            )?
            .query_map([], |r| {
                Ok(Satellite {
                    id: int(r, 0)?,
                    name: text(r, 1)?,
                    orbital_tenths: int(r, 2)?,
                    diseqc_port: int(r, 3)? as u32,
                    lnb_low_mhz: int(r, 4)? as u32,
                    lnb_high_mhz: int(r, 5)? as u32,
                    lnb_switch_mhz: int(r, 6)? as u32,
                    diseqc_uncommitted: int(r, 7)? as u32,
                    tone_burst: int(r, 8)? as u32,
                    diseqc_repeat: int(r, 9)? as u32,
                    tone_mode: int(r, 10)? as u32,
                    lnb_power: int(r, 11)? as u32,
                    tkgs_mode: TkgsMode::from_i32(int(r, 12)?),
                    selected_tkgs_list: int(r, 13)?,
                })
            })?
            .collect::<rusqlite::Result<_>>()?)
    }

    /// The dish's numbers only. The name is not touched: the native application
    /// wrote names as Latin-5 bytes, and they stay as they are.
    pub fn save_satellite(&self, satellite: &Satellite) -> Result<()> {
        self.connection.execute(
            "UPDATE satellite
             SET diseqc_port = ?1, lnb_low = ?2, lnb_high = ?3,
                 lnb_switch = ?4, diseqc_unc = ?5, tone_burst = ?6,
                 diseqc_repeat = ?7, tone_mode = ?8, lnb_power = ?9,
                 tkgs_mode = ?10, selected_tkgs = ?11
             WHERE id = ?12",
            params![
                satellite.diseqc_port,
                satellite.lnb_low_mhz,
                satellite.lnb_high_mhz,
                satellite.lnb_switch_mhz,
                satellite.diseqc_uncommitted,
                satellite.tone_burst,
                satellite.diseqc_repeat,
                satellite.tone_mode,
                satellite.lnb_power,
                satellite.tkgs_mode as i32,
                satellite.selected_tkgs_list,
                satellite.id
            ],
        )?;
        Ok(())
    }

    /// Installs a catalogue satellite as natively (dtv_satellite_config_install) and selects it: name, oscillators,
    /// carriers, port, LNB powered, and at the operator list's position that list on Automatic. A satellite already
    /// at that position keeps its rows; only its port is set. Ids continue from the last, as natively.
    pub fn install_satellite(&mut self, entry: &CatalogSatellite, diseqc_port: u32) -> Result<i32> {
        let transaction = self.connection.transaction()?;
        let existing: Option<i64> = transaction
            .query_row("SELECT id FROM satellite WHERE orbital_tenths = ?1", [entry.orbital_tenths], |r| r.get(0))
            .optional()?;
        let id = match existing {
            Some(existing) => {
                let id = existing as i32;
                transaction.execute("UPDATE satellite SET diseqc_port = ?1 WHERE id = ?2", params![diseqc_port, id])?;
                id
            }
            None => {
                let id: i64 =
                    transaction.query_row("SELECT COALESCE(MAX(id), -1) + 1 FROM satellite", [], |r| r.get(0))?;
                let id = id as i32;
                let tkgs = if entry.has_tkgs() { TkgsMode::Automatic } else { TkgsMode::Off };
                transaction.execute(
                    "INSERT INTO satellite (id, name, orbital_tenths, diseqc_port, lnb_low, lnb_high, lnb_switch,
                                            hidden, tkgs_mode, selected_tkgs, diseqc_unc, tone_burst,
                                            diseqc_repeat, tone_mode, lnb_power)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 0, ?8, 0, 0, 0, 0, 0, 1)",
                    params![
                        id,
                        entry.name,
                        entry.orbital_tenths,
                        diseqc_port,
                        entry.lnb_low_mhz,
                        entry.lnb_high_mhz,
                        entry.lnb_switch_mhz,
                        tkgs as i32
                    ],
                )?;
                for (at, carrier) in entry.transponders.iter().enumerate() {
                    transaction.execute(
                        "INSERT INTO transponder (satellite_id, position, frequency, symbol_rate, polarization)
                         VALUES (?1, ?2, ?3, ?4, ?5)",
                        params![
                            id,
                            at as i64,
                            carrier.frequency_mhz,
                            carrier.symbol_rate_ksps,
                            carrier.polarisation.to_string()
                        ],
                    )?;
                }
                if entry.has_tkgs() {
                    for carrier in TkgsCarrier::DEFAULTS {
                        transaction.execute(
                            "INSERT OR REPLACE INTO tkgs_transponder (satellite_id, position, frequency, symbol_rate, polarization, table_pid)
                             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                            params![
                                id,
                                carrier.position,
                                carrier.frequency_mhz,
                                carrier.symbol_rate_ksps,
                                carrier.polarisation.to_string(),
                                carrier.table_pid
                            ],
                        )?;
                    }
                }
                id
            }
        };
        for (key, value) in [
            ("selected_satellite", id.to_string()),
            ("selected_transponder", "0".to_owned()),
            ("catalog_version", CATALOG_VERSION.to_string()),
        ] {
            upsert_setting(&transaction, key, &value)?;
        }
        transaction.commit()?;
        Ok(id)
    }

    /// Removes a dish and everything only it owns. The selected dish falls back to the first one left.
    pub fn remove_satellite(&mut self, satellite_id: i32) -> Result<bool> {
        let transaction = self.connection.transaction()?;
        if !satellite_exists(&transaction, satellite_id as i64)? {
            return Ok(false);
        }
        let selected_before: i64 = transaction
            .query_row("SELECT CAST(value AS INTEGER) FROM setting WHERE key = 'selected_satellite'", [], |r| {
                r.get::<_, Option<i64>>(0)
            })
            .optional()?
            .flatten()
            .unwrap_or(0);
        for table in ["channel", "tkgs_service", "tkgs_category", "tkgs_list", "tkgs_transponder", "transponder"] {
            transaction.execute(&format!("DELETE FROM {table} WHERE satellite_id = ?1"), [satellite_id])?;
        }
        transaction.execute("DELETE FROM satellite WHERE id = ?1", [satellite_id])?;
        let selected = if selected_before != satellite_id as i64 && satellite_exists(&transaction, selected_before)? {
            selected_before
        } else {
            transaction
                .query_row("SELECT id FROM satellite ORDER BY id LIMIT 1", [], |r| r.get(0))
                .optional()?
                .unwrap_or(0)
        };
        upsert_setting(&transaction, "selected_satellite", &selected.to_string())?;
        upsert_setting(&transaction, "selected_transponder", "0")?;
        transaction.commit()?;
        Ok(true)
    }

    /// One satellite's transponders, lowest carrier first.
    pub fn transponders(&self, satellite_id: i32) -> Result<Vec<Transponder>> {
        Ok(self
            .connection
            .prepare(
                "SELECT satellite_id, position, frequency, symbol_rate, polarization
                 FROM transponder
                 WHERE satellite_id = ?1
                 ORDER BY frequency, polarization",
            )?
            .query_map([satellite_id], |r| {
                Ok(Transponder {
                    satellite_id: int(r, 0)?,
                    position: int(r, 1)?,
                    frequency_mhz: int(r, 2)? as u32,
                    symbol_rate_ksps: int(r, 3)? as u32,
                    polarisation: polarisation(&text(r, 4)?),
                })
            })?
            .collect::<rusqlite::Result<_>>()?)
    }

    /// Adds a transponder at the next free position, never a gap: the channel
    /// table points at positions, and one used again would hand channels to the wrong carrier.
    pub fn add_transponder(
        &self,
        satellite_id: i32,
        frequency_mhz: u32,
        symbol_rate_ksps: u32,
        polarisation: char,
    ) -> Result<Transponder> {
        let position: i64 = self.connection.query_row(
            "SELECT COALESCE(MAX(position), -1) + 1 FROM transponder WHERE satellite_id = ?1",
            [satellite_id],
            |r| r.get(0),
        )?;
        let transponder = Transponder {
            satellite_id,
            position: position as i32,
            frequency_mhz,
            symbol_rate_ksps,
            polarisation: polarisation.to_uppercase().next().unwrap_or(polarisation),
        };
        self.connection.execute(
            "INSERT INTO transponder (satellite_id, position, frequency, symbol_rate, polarization)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![
                transponder.satellite_id,
                transponder.position,
                transponder.frequency_mhz,
                transponder.symbol_rate_ksps,
                transponder.polarisation.to_string()
            ],
        )?;
        Ok(transponder)
    }

    pub fn save_transponder(&self, transponder: &Transponder) -> Result<()> {
        self.connection.execute(
            "UPDATE transponder
             SET frequency = ?1, symbol_rate = ?2, polarization = ?3
             WHERE satellite_id = ?4 AND position = ?5",
            params![
                transponder.frequency_mhz,
                transponder.symbol_rate_ksps,
                transponder.polarisation.to_string(),
                transponder.satellite_id,
                transponder.position
            ],
        )?;
        Ok(())
    }

    /// Removes a transponder and the channels found on it: a channel on a carrier
    /// no longer described cannot be tuned and fails with no way to say why.
    pub fn delete_transponder(&self, satellite_id: i32, position: i32) -> Result<()> {
        self.connection.execute(
            "DELETE FROM channel WHERE satellite_id = ?1 AND transponder_pos = ?2",
            params![satellite_id, position],
        )?;
        self.connection.execute(
            "DELETE FROM transponder WHERE satellite_id = ?1 AND position = ?2",
            params![satellite_id, position],
        )?;
        Ok(())
    }

    // --- what a scan found ---

    /// Merges a search into the channel table, only on the carriers scanned. Known services keep their row,
    /// position, favourite and categories; new ones are appended; ones the carrier no longer has are removed.
    /// Removal goes by what the search saw, not what was ticked: unticked means "do not write", never "delete".
    pub fn merge_scan(
        &mut self,
        satellite_id: i32,
        scanned_transponders: &[i32],
        chosen: &[ScanChannelRow],
        seen: &[u16],
    ) -> Result<ScanMergeReport> {
        let transaction = self.connection.transaction()?;
        let known: HashSet<u16> = transaction
            .prepare("SELECT service_id, position FROM channel WHERE satellite_id = ?1")?
            .query_map([satellite_id], |r| Ok(int(r, 0)? as u16))?
            .collect::<rusqlite::Result<_>>()?;
        // Over the whole table: position is its primary key, shared by every satellite.
        let mut next_position: i64 =
            transaction.query_row("SELECT COALESCE(MAX(position), -1) + 1 FROM channel", [], |r| r.get(0))?;
        let mut report = ScanMergeReport::default();
        for row in chosen {
            if known.contains(&row.service_id) {
                update_channel(&transaction, row, satellite_id)?;
                report.updated += 1;
            } else {
                insert_channel(&transaction, row, satellite_id, next_position)?;
                next_position += 1;
                report.added += 1;
            }
        }
        let survivors: HashSet<u16> = seen.iter().copied().collect();
        for &position in scanned_transponders {
            let on_carrier: Vec<u16> = transaction
                .prepare("SELECT service_id FROM channel WHERE satellite_id = ?1 AND transponder_pos = ?2")?
                .query_map(params![satellite_id, position], |r| Ok(int(r, 0)? as u16))?
                .collect::<rusqlite::Result<_>>()?;
            for service_id in on_carrier {
                if survivors.contains(&service_id) {
                    continue;
                }
                transaction.execute(
                    "DELETE FROM channel WHERE satellite_id = ?1 AND service_id = ?2",
                    params![satellite_id, service_id],
                )?;
                report.removed += 1;
            }
        }
        transaction.commit()?;
        Ok(report)
    }

    /// Puts what a search kept into the list on screen. With an operator list in use the channels are also
    /// appended to it after its last entry; `readd` channels move to the end, others already there stay.
    /// An operator list on Automatic is not changed, and the report says so.
    pub fn apply_to_shown_list(
        &mut self,
        satellite_id: i32,
        chosen: &[ShownListEntry],
        readd: &HashSet<u16>,
    ) -> Result<ShownListReport> {
        let (mode, list) = tkgs_now(&self.connection, satellite_id)?;
        let operator_list = mode != TkgsMode::Off && list_has_entries(&self.connection, satellite_id, list);
        if !operator_list {
            let readded = self.move_to_end(satellite_id, chosen, readd)?;
            return Ok(ShownListReport { readded, ..Default::default() });
        }
        if mode == TkgsMode::Automatic {
            return Ok(ShownListReport { operator_list: true, locked: true, ..Default::default() });
        }
        tkgs_received::ensure_kept(&self.connection, satellite_id);
        let mut report = ShownListReport { operator_list: true, ..Default::default() };
        let transaction = self.connection.transaction()?;
        for entry in chosen {
            let found: Option<i64> = transaction
                .query_row(
                    "SELECT position FROM tkgs_service WHERE satellite_id = ?1 AND list_position = ?2 AND service_id = ?3",
                    params![satellite_id, list, entry.service_id],
                    |r| r.get(0),
                )
                .optional()?;
            match found {
                Some(position) => {
                    if !readd.contains(&entry.service_id) {
                        report.already_there += 1;
                        continue;
                    }
                    transaction.execute(
                        "DELETE FROM tkgs_service WHERE satellite_id = ?1 AND list_position = ?2 AND position = ?3",
                        params![satellite_id, list, position],
                    )?;
                    shift(
                        &transaction,
                        "tkgs_service",
                        "satellite_id = :sat AND list_position = :list",
                        position,
                        &[(":sat", &satellite_id as &dyn ToSql), (":list", &list)],
                    )?;
                    report.readded += 1;
                }
                None => report.appended += 1,
            }
            let next: i64 = transaction.query_row(
                "SELECT COALESCE(MAX(position), -1) + 1 FROM tkgs_service WHERE satellite_id = ?1 AND list_position = ?2",
                params![satellite_id, list],
                |r| r.get(0),
            )?;
            let lcn: i64 = transaction.query_row(
                "SELECT COALESCE(MAX(lcn), 0) + 1 FROM tkgs_service WHERE satellite_id = ?1 AND list_position = ?2",
                params![satellite_id, list],
                |r| r.get(0),
            )?;
            transaction.execute(
                "INSERT INTO tkgs_service (satellite_id, list_position, position, service_id, lcn, video_pid,
                                           audio_pid, frequency, symbol_rate, polarization, service_type,
                                           category, scrambled, name)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, 0, ?12, ?13)",
                params![
                    satellite_id,
                    list,
                    next,
                    entry.service_id,
                    lcn,
                    entry.video_pid,
                    entry.audio_pid,
                    entry.frequency_mhz,
                    entry.symbol_rate_ksps,
                    entry.polarisation.to_string(),
                    entry.service_type,
                    i32::from(entry.scrambled),
                    entry.name
                ],
            )?;
        }
        transaction.commit()?;
        Ok(report)
    }

    /// With no operator's list the channel table is the list; a merged channel
    /// keeps its place unless asked to be added again, which puts it last.
    fn move_to_end(&mut self, satellite_id: i32, chosen: &[ShownListEntry], readd: &HashSet<u16>) -> Result<usize> {
        if readd.is_empty() {
            return Ok(0);
        }
        let mut moved = 0;
        let transaction = self.connection.transaction()?;
        for entry in chosen {
            if !readd.contains(&entry.service_id) {
                continue;
            }
            let Some(position): Option<i64> = transaction
                .query_row(
                    "SELECT position FROM channel WHERE satellite_id = ?1 AND service_id = ?2",
                    params![satellite_id, entry.service_id],
                    |r| r.get(0),
                )
                .optional()?
            else {
                continue;
            };
            let end: i64 = transaction
                .query_row("SELECT MAX(position) FROM channel", [], |r| r.get::<_, Option<i64>>(0))?
                .unwrap_or(position);
            if position == end {
                continue;
            }
            // Parked out of the way, the gap closed behind it, then put last.
            transaction.execute("UPDATE channel SET position = ?1 WHERE position = ?2", params![PARKED, position])?;
            shift(&transaction, "channel", "position >= 0", position, &[])?;
            transaction.execute("UPDATE channel SET position = ?1 WHERE position = ?2", params![end, PARKED])?;
            moved += 1;
        }
        transaction.commit()?;
        Ok(moved)
    }

    // --- the operator's own channel list ---

    /// The carriers to look for the operator's list on, in order. None stored
    /// means a fresh installation, and the known carriers are better than nothing.
    pub fn tkgs_carriers(&self, satellite_id: i32) -> Vec<TkgsCarrier> {
        let stored = || -> rusqlite::Result<Vec<TkgsCarrier>> {
            self.connection
                .prepare(
                    "SELECT position, frequency, symbol_rate, polarization, table_pid
                     FROM tkgs_transponder
                     WHERE satellite_id = ?1
                     ORDER BY position",
                )?
                .query_map([satellite_id], |r| {
                    Ok(TkgsCarrier {
                        position: int(r, 0)?,
                        frequency_mhz: int(r, 1)? as u32,
                        symbol_rate_ksps: int(r, 2)? as u32,
                        polarisation: polarisation(&text(r, 3)?),
                        table_pid: int(r, 4)? as u16,
                    })
                })?
                .collect()
        };
        // A database written before the table existed keeps the defaults.
        match stored() {
            Ok(carriers) if !carriers.is_empty() => carriers,
            _ => TkgsCarrier::DEFAULTS.to_vec(),
        }
    }

    /// The lists stored for one satellite, with how many channels each holds.
    pub fn tkgs_lists(&self, satellite_id: i32) -> Vec<TkgsStoredList> {
        let mut lists = Vec::new();
        let mut read = || -> rusqlite::Result<()> {
            let mut statement = self.connection.prepare(
                "SELECT l.position, l.list_id, CAST(l.name AS BLOB),
                        (SELECT COUNT(*) FROM tkgs_service s
                         WHERE s.satellite_id = l.satellite_id AND s.list_position = l.position)
                 FROM tkgs_list l
                 WHERE l.satellite_id = ?1
                 ORDER BY l.position",
            )?;
            let mut rows = statement.query([satellite_id])?;
            while let Some(r) = rows.next()? {
                lists.push(TkgsStoredList {
                    position: int(r, 0)?,
                    list_id: int(r, 1)? as u32,
                    name: text(r, 2)?,
                    services: int(r, 3)?,
                });
            }
            Ok(())
        };
        // A database written before the table existed has none.
        let _ = read();
        lists
    }

    /// Which of the stored lists is the channel list.
    pub fn set_selected_tkgs_list(&self, satellite_id: i32, position: i32) -> Result<()> {
        self.connection
            .execute("UPDATE satellite SET selected_tkgs = ?1 WHERE id = ?2", params![position, satellite_id])?;
        Ok(())
    }

    /// Compares a fresh broadcast with the list it maintains: Automatic (and Off) against the stored rows, so local
    /// damage is repaired; Customisable against the last broadcast, so the user's edits stay.
    pub fn compare_tkgs(
        &self,
        satellite_id: i32,
        lists: &[TkgsListRow],
        categories: &[TkgsCategoryRow],
    ) -> Result<TkgsChangeSet> {
        let connection = &self.connection;
        let technical = own_tkgs_lists(connection, satellite_id)?;
        let (mode, _) = tkgs_now(connection, satellite_id)?;
        let before: Ordered<i64, Ordered<u16, Entry>> = if mode == TkgsMode::Customisable {
            // A list received before the baseline table existed is its own first baseline.
            tkgs_received::ensure_kept(connection, satellite_id);
            received_in_order(tkgs_received::read(connection, satellite_id)?.unwrap_or_default())
        } else {
            // On Automatic the database caches the broadcast; comparing against it heals deleted rows and
            // partial writes.
            technical.map(|list| list.map(|s| Entry { lcn: s.lcn as i32, name: s.name.bytes() }))
        };

        let old_names: HashMap<i64, String> = connection
            .prepare("SELECT list_id, CAST(name AS BLOB) FROM tkgs_list WHERE satellite_id = ?1")?
            .query_map([satellite_id], |r| Ok((r.get::<_, i64>(0)?, text(r, 1)?)))?
            .collect::<rusqlite::Result<_>>()?;
        let mut old_categories: Ordered<u16, String> = Ordered::default();
        for row in connection
            .prepare("SELECT code, CAST(name AS BLOB) FROM tkgs_category WHERE satellite_id = ?1 AND user_defined = 0")?
            .query_map([satellite_id], |r| Ok((int(r, 0)? as u16, text(r, 1)?)))?
        {
            let (code, name) = row?;
            old_categories.set(code, name);
        }

        let empty = Ordered::default();
        let mut changes = Vec::new();
        let mut fresh_ids = HashSet::new();
        for list in lists {
            let id = list.list_id as i64;
            fresh_ids.insert(id);
            let mut fresh: Ordered<u16, &TkgsServiceRow> = Ordered::default();
            for channel in &list.services {
                fresh.add(channel.service_id, channel);
            }
            let added_list = !before.contains(&id);
            let old = before.get(&id).unwrap_or(&empty);
            let old_technical = technical.get(&id);

            let mut change = TkgsListChange {
                list_id: list.list_id,
                name: list.name.clone(),
                added_list,
                added_channels: fresh.iter().filter(|(k, _)| !old.contains(*k)).map(|(_, c)| c.name.clone()).collect(),
                removed_channels: old
                    .iter()
                    .filter(|(k, _)| !fresh.contains(*k))
                    .map(|(_, e)| decode_dtv(&e.name))
                    .collect(),
                ..Default::default()
            };
            for (service_id, channel) in fresh.iter() {
                if let Some(previous) = old.get(service_id) {
                    let previous_name = decode_dtv(&previous.name);
                    if previous_name != channel.name {
                        change.renamed_channels.push(format!("{previous_name} \u{2192} {}", channel.name));
                    }
                    if previous.lcn as i64 != channel.lcn as i64 {
                        change
                            .renumbered_channels
                            .push(format!("{}: {} \u{2192} {}", channel.name, previous.lcn, channel.lcn));
                    }
                }
                if let Some(was) = old_technical.and_then(|t| t.get(service_id)) {
                    if !same_technical_service(was, channel) {
                        change.updated_channels.push(channel.name.clone());
                    }
                }
            }
            change.previous_name = old_names.get(&id).filter(|old| **old != list.name).cloned();
            if change.has_changes() {
                changes.push(change);
            }
        }
        for (id, removed) in before.iter() {
            if fresh_ids.contains(id) {
                continue;
            }
            changes.push(TkgsListChange {
                list_id: *id as u32,
                name: old_names.get(id).cloned().unwrap_or_else(|| id.to_string()),
                removed_list: true,
                removed_channels: removed.iter().map(|(_, e)| decode_dtv(&e.name)).collect(),
                ..Default::default()
            });
        }

        let mut fresh_categories: Ordered<u16, &TkgsCategoryRow> = Ordered::default();
        for category in categories {
            fresh_categories.add(category.code, category);
        }
        Ok(TkgsChangeSet {
            lists: changes,
            added_categories: fresh_categories
                .iter()
                .filter(|(code, _)| !old_categories.contains(*code))
                .map(|(_, c)| c.name.clone())
                .collect(),
            removed_categories: old_categories
                .iter()
                .filter(|(code, _)| !fresh_categories.contains(*code))
                .map(|(_, name)| name.clone())
                .collect(),
            renamed_categories: fresh_categories
                .iter()
                .filter_map(|(code, c)| {
                    let old = old_categories.get(code)?;
                    (*old != c.name).then(|| format!("{old} \u{2192} {}", c.name))
                })
                .collect(),
        })
    }

    /// Stores the operator's lists for one satellite as just read off the carrier.
    ///
    /// On Automatic or Off it replaces what was there. On Customisable the reading is merged per service against
    /// the list as last received: the user's renumbers, renames, removals and additions stay; untouched entries
    /// follow the operator; new ones come in at the operator's number; dropped ones go. A number the user gave is
    /// kept and the operator's channel for it goes to the end. The selected list and user categories are untouched.
    pub fn save_tkgs(
        &mut self,
        satellite_id: i32,
        lists: &[TkgsListRow],
        categories: &[TkgsCategoryRow],
        scrambled_marked: usize,
    ) -> Result<TkgsUpdateReport> {
        let (mode, _) = tkgs_now(&self.connection, satellite_id)?;
        let own =
            if mode == TkgsMode::Customisable { Some(own_tkgs_lists(&self.connection, satellite_id)?) } else { None };
        let received = if own.is_some() { tkgs_received::read(&self.connection, satellite_id)? } else { None };

        let transaction = self.connection.transaction()?;
        transaction.execute("DELETE FROM tkgs_service WHERE satellite_id = ?1", [satellite_id])?;
        transaction.execute("DELETE FROM tkgs_list WHERE satellite_id = ?1", [satellite_id])?;
        // Only the broadcast's: a category made up here is the user's to keep.
        transaction
            .execute("DELETE FROM tkgs_category WHERE satellite_id = ?1 AND user_defined = 0", [satellite_id])?;

        let mut services = 0;
        for (at, list) in lists.iter().enumerate() {
            transaction.execute(
                "INSERT INTO tkgs_list (satellite_id, position, list_id, name) VALUES (?1, ?2, ?3, ?4)",
                params![satellite_id, at as i64, list.list_id, list.name],
            )?;
            let id = list.list_id as i64;
            let rows: Vec<StoredService> = match own.as_ref().and_then(|own| own.get(&id)).filter(|m| !m.is_empty()) {
                Some(mine) => merge_tkgs_list(list, mine, received.as_ref().and_then(|r| r.get(&id))),
                None => list.services.iter().map(StoredService::from_row).collect(),
            };
            let mut insert = transaction.prepare(
                "INSERT INTO tkgs_service (satellite_id, list_position, position, service_id,
                                           lcn, video_pid, audio_pid, frequency, symbol_rate,
                                           polarization, service_type, category, scrambled, name)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)",
            )?;
            for (row, service) in rows.iter().enumerate() {
                insert.execute(params![
                    satellite_id,
                    at as i64,
                    row as i64,
                    service.service_id,
                    service.lcn,
                    service.video_pid,
                    service.audio_pid,
                    service.frequency_mhz,
                    service.symbol_rate_ksps,
                    service.polarisation,
                    service.service_type,
                    service.category,
                    i32::from(service.scrambled),
                    service.name
                ])?;
                services += 1;
            }
        }

        tkgs_received::replace(&transaction, satellite_id, lists)?;

        // After the user's own, so the positions the broadcast fills start above anything kept.
        let next: i64 = transaction.query_row(
            "SELECT COALESCE(MAX(position), -1) + 1 FROM tkgs_category WHERE satellite_id = ?1",
            [satellite_id],
            |r| r.get(0),
        )?;
        for (position, category) in (next..).zip(categories) {
            transaction.execute(
                "INSERT INTO tkgs_category (satellite_id, position, code, user_defined, name) VALUES (?1, ?2, ?3, 0, ?4)",
                params![satellite_id, position, category.code, category.name],
            )?;
        }

        // A chosen list beyond the new count would leave the reader on nothing.
        transaction.execute(
            "UPDATE satellite SET selected_tkgs = 0 WHERE id = ?1 AND selected_tkgs >= ?2",
            params![satellite_id, lists.len() as i64],
        )?;
        transaction.commit()?;
        Ok(TkgsUpdateReport { lists: lists.len(), services, categories: categories.len(), scrambled_marked })
    }

    /// Marks a service scrambled, learned from its own table while tuning (the operator list has no access info).
    /// Both tables are marked. Never cleared: one missed descriptor does not make a channel free.
    pub fn mark_scrambled(&self, satellite_id: i32, service_id: u16, ca_system_id: u16, ca_pid: u16) -> Result<()> {
        self.connection.execute(
            "UPDATE channel
             SET scrambled = 1,
                 ca_system_id = CASE WHEN ?1 > 0 THEN ?1 ELSE ca_system_id END,
                 ca_pid = CASE WHEN ?1 > 0 THEN ?2 ELSE ca_pid END
             WHERE satellite_id = ?3 AND service_id = ?4",
            params![ca_system_id, ca_pid, satellite_id, service_id],
        )?;
        // A database written before the operator's list had a table.
        let _ = self.connection.execute(
            "UPDATE tkgs_service SET scrambled = 1 WHERE satellite_id = ?1 AND service_id = ?2",
            params![satellite_id, service_id],
        );
        Ok(())
    }

    /// Marks a channel by satellite and service id: the operator's list has its
    /// own positions, while the stored row carries the mark.
    pub fn set_favourite(&self, satellite_id: i32, service_id: u16, favourite: bool) -> Result<()> {
        self.connection.execute(
            "UPDATE channel SET favorite = ?1 WHERE satellite_id = ?2 AND service_id = ?3",
            params![i32::from(favourite), satellite_id, service_id],
        )?;
        Ok(())
    }
}

fn upsert_setting(connection: &Connection, key: &str, value: &str) -> rusqlite::Result<usize> {
    connection.execute(
        "INSERT INTO setting (key, value) VALUES (?1, ?2) ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        params![key, value],
    )
}

fn satellite_exists(connection: &Connection, id: i64) -> rusqlite::Result<bool> {
    Ok(connection.query_row("SELECT id FROM satellite WHERE id = ?1", [id], |_| Ok(())).optional()?.is_some())
}

fn tkgs_now(connection: &Connection, satellite_id: i32) -> rusqlite::Result<(TkgsMode, i32)> {
    Ok(connection
        .query_row("SELECT tkgs_mode, selected_tkgs FROM satellite WHERE id = ?1", [satellite_id], |r| {
            Ok((TkgsMode::from_i32(int(r, 0)?), int(r, 1)?))
        })
        .optional()?
        .unwrap_or((TkgsMode::Off, 0)))
}

fn list_has_entries(connection: &Connection, satellite_id: i32, list: i32) -> bool {
    connection
        .query_row(
            "SELECT COUNT(*) FROM tkgs_service WHERE satellite_id = ?1 AND list_position = ?2",
            params![satellite_id, list],
            |r| r.get::<_, i64>(0),
        )
        .is_ok_and(|count| count > 0)
}

/// Closes the gap a removed row leaves, through negative values so the primary
/// key never meets a duplicate. The parked row is kept out of the second step.
fn shift(
    connection: &Connection,
    table: &str,
    scope: &str,
    removed: i64,
    args: &[(&str, &dyn ToSql)],
) -> rusqlite::Result<()> {
    let mut first: Vec<(&str, &dyn ToSql)> = args.to_vec();
    first.push((":removed", &removed));
    connection.execute(
        &format!("UPDATE {table} SET position = -position WHERE {scope} AND position > :removed"),
        first.as_slice(),
    )?;
    connection.execute(
        &format!("UPDATE {table} SET position = -position - 1 WHERE position < 0 AND position > {PARKED}"),
        [],
    )?;
    Ok(())
}

fn insert_channel(
    connection: &Connection,
    row: &ScanChannelRow,
    satellite_id: i32,
    position: i64,
) -> rusqlite::Result<()> {
    connection.execute(
        "INSERT INTO channel (position, satellite_id, transponder_pos, service_id,
                              pmt_pid, video_pid, audio_pid, teletext_pid, service_type,
                              video_stream_type, audio_stream_type, has_video, has_audio,
                              scrambled, ca_system_id, ca_pid, categories, favorite,
                              name, provider)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, '', 0, ?17, ?18)",
        params![
            position,
            satellite_id,
            row.transponder_position,
            row.service_id,
            row.pmt_pid,
            row.video_pid,
            row.audio_pid,
            row.teletext_pid,
            row.service_type,
            row.video_stream_type,
            row.audio_stream_type,
            i32::from(row.has_video),
            i32::from(row.has_audio),
            i32::from(row.scrambled),
            row.ca_system_id,
            row.ca_pid,
            row.name,
            row.provider
        ],
    )?;
    Ok(())
}

/// Names are written as UTF-8; the reader tries UTF-8 before Latin-5, so both read back the same.
fn update_channel(connection: &Connection, row: &ScanChannelRow, satellite_id: i32) -> rusqlite::Result<()> {
    connection.execute(
        "UPDATE channel
         SET transponder_pos = ?1, pmt_pid = ?2, video_pid = ?3,
             audio_pid = ?4, teletext_pid = ?5, service_type = ?6,
             video_stream_type = ?7, audio_stream_type = ?8,
             has_video = ?9, has_audio = ?10, scrambled = ?11,
             ca_system_id = ?12, ca_pid = ?13, name = ?14, provider = ?15
         WHERE satellite_id = ?16 AND service_id = ?17",
        params![
            row.transponder_position,
            row.pmt_pid,
            row.video_pid,
            row.audio_pid,
            row.teletext_pid,
            row.service_type,
            row.video_stream_type,
            row.audio_stream_type,
            i32::from(row.has_video),
            i32::from(row.has_audio),
            i32::from(row.scrambled),
            row.ca_system_id,
            row.ca_pid,
            row.name,
            row.provider,
            satellite_id,
            row.service_id
        ],
    )?;
    Ok(())
}

// --- operator list merging ---

/// A name as written: fresh text, or the stored bytes of one kept from the user's list.
#[derive(Clone, Debug, PartialEq, Eq)]
enum StoredName {
    Text(String),
    /// Bound as a blob so a Latin-5 name the native app wrote keeps its bytes.
    Bytes(Vec<u8>),
}

impl StoredName {
    fn bytes(&self) -> Vec<u8> {
        match self {
            Self::Text(text) => text.as_bytes().to_vec(),
            Self::Bytes(bytes) => bytes.clone(),
        }
    }
}

impl ToSql for StoredName {
    fn to_sql(&self) -> rusqlite::Result<ToSqlOutput<'_>> {
        Ok(ToSqlOutput::Borrowed(match self {
            Self::Text(text) => ValueRef::Text(text.as_bytes()),
            Self::Bytes(bytes) => ValueRef::Blob(bytes),
        }))
    }
}

/// One entry of an operator's list as it is written.
#[derive(Clone, Debug, PartialEq, Eq)]
struct StoredService {
    service_id: u16,
    lcn: i64,
    video_pid: i32,
    audio_pid: i32,
    frequency_mhz: i64,
    symbol_rate_ksps: i64,
    polarisation: String,
    service_type: i32,
    category: i32,
    scrambled: bool,
    name: StoredName,
}

impl StoredService {
    fn from_row(row: &TkgsServiceRow) -> Self {
        Self {
            service_id: row.service_id,
            lcn: row.lcn as i64,
            video_pid: row.video_pid as i32,
            audio_pid: row.audio_pid as i32,
            frequency_mhz: row.frequency_mhz as i64,
            symbol_rate_ksps: row.symbol_rate_ksps as i64,
            polarisation: row.polarisation.to_string(),
            service_type: row.service_type as i32,
            category: row.category as i32,
            scrambled: row.scrambled,
            name: StoredName::Text(row.name.clone()),
        }
    }
}

fn same_technical_service(before: &StoredService, fresh: &TkgsServiceRow) -> bool {
    before.video_pid == fresh.video_pid as i32
        && before.audio_pid == fresh.audio_pid as i32
        && before.frequency_mhz == fresh.frequency_mhz as i64
        && before.symbol_rate_ksps == fresh.symbol_rate_ksps as i64
        && before.polarisation == fresh.polarisation.to_string()
        && before.service_type == fresh.service_type as i32
        && before.category == fresh.category as i32
}

/// The satellite's operator lists as they stand, by list id, in stored order.
fn own_tkgs_lists(
    connection: &Connection,
    satellite_id: i32,
) -> rusqlite::Result<Ordered<i64, Ordered<u16, StoredService>>> {
    let mut statement = connection.prepare(
        "SELECT l.list_id, s.service_id, s.lcn, s.video_pid, s.audio_pid, s.frequency, s.symbol_rate,
                s.polarization, s.service_type, s.category, s.scrambled, CAST(s.name AS BLOB)
         FROM tkgs_service s
         JOIN tkgs_list l ON l.satellite_id = s.satellite_id AND l.position = s.list_position
         WHERE s.satellite_id = ?1
         ORDER BY s.list_position, s.position",
    )?;
    let mut rows = statement.query([satellite_id])?;
    let mut lists: Ordered<i64, Ordered<u16, StoredService>> = Ordered::default();
    while let Some(r) = rows.next()? {
        let id: i64 = r.get(0)?;
        let row = StoredService {
            service_id: int(r, 1)? as u16,
            lcn: r.get(2)?,
            video_pid: int(r, 3)?,
            audio_pid: int(r, 4)?,
            frequency_mhz: r.get(5)?,
            symbol_rate_ksps: r.get(6)?,
            polarisation: text(r, 7)?,
            service_type: int(r, 8)?,
            category: int(r, 9)?,
            scrambled: int(r, 10)? != 0,
            name: StoredName::Bytes(tkgs_received::bytes(r, 11)?),
        };
        lists.entry(id).add(row.service_id, row);
    }
    Ok(lists)
}

/// In the order SQLite hands the rows out: by list id, then service id.
fn received_in_order(received: tkgs_received::Received) -> Ordered<i64, Ordered<u16, Entry>> {
    let mut ids: Vec<_> = received.into_iter().collect();
    ids.sort_by_key(|(id, _)| *id);
    let mut ordered: Ordered<i64, Ordered<u16, Entry>> = Ordered::default();
    for (id, services) in ids {
        let mut services: Vec<_> = services.into_iter().collect();
        services.sort_by_key(|(service_id, _)| *service_id);
        let list = ordered.entry(id);
        for (service_id, entry) in services {
            list.add(service_id, entry);
        }
    }
    ordered
}

/// One list read off the carrier merged into the user's own version of it (see
/// `save_tkgs`). Without a list kept as received, the user's list stands for it:
/// nothing in it is taken as changed by hand.
fn merge_tkgs_list(
    fresh: &TkgsListRow,
    mine: &Ordered<u16, StoredService>,
    before: Option<&HashMap<u16, Entry>>,
) -> Vec<StoredService> {
    let derived: HashMap<u16, Entry>;
    let before = match before {
        Some(before) => before,
        None => {
            derived = mine.iter().map(|(k, v)| (*k, Entry { lcn: v.lcn as i32, name: v.name.bytes() })).collect();
            &derived
        }
    };

    let mut users: Vec<(StoredService, i64)> = Vec::new();
    let mut operators: Vec<(StoredService, i64)> = Vec::new();
    let mut sent = HashSet::new();
    for service in &fresh.services {
        if !sent.insert(service.service_id) {
            continue;
        }
        let mut row = StoredService::from_row(service);
        if let Some(own) = mine.get(&service.service_id) {
            let was = before.get(&service.service_id);
            let renamed = was.is_none_or(|was| was.name != own.name.bytes());
            if renamed {
                row.name = own.name.clone();
            }
            let renumbered = was.is_none_or(|was| was.lcn as i64 != own.lcn);
            if renumbered {
                users.push((row, own.lcn));
            } else {
                operators.push((row, service.lcn as i64));
            }
        } else if !before.contains_key(&service.service_id) {
            operators.push((row, service.lcn as i64));
        }
    }

    // Added by the user, not the operator: kept whatever the operator sends.
    for (service_id, own) in mine.iter() {
        if !sent.contains(service_id) && !before.contains_key(service_id) {
            users.push((own.clone(), own.lcn));
        }
    }

    let mut taken = HashSet::new();
    let mut placed: Vec<(StoredService, i64)> = Vec::new();
    let mut left = Vec::new();
    for (row, lcn) in users.into_iter().chain(operators) {
        if lcn == 0 || taken.insert(lcn) {
            placed.push((row, lcn));
        } else {
            left.push(row);
        }
    }
    let mut end = taken.iter().copied().max().unwrap_or(0);
    for row in left {
        end += 1;
        placed.push((row, end));
    }
    // Stable: equal numbers keep the order they were placed in.
    placed.sort_by_key(|(_, lcn)| (*lcn == 0, *lcn));
    placed.into_iter().map(|(row, lcn)| StoredService { lcn, ..row }).collect()
}

/// A map that keeps insertion order.
#[derive(Clone, Debug)]
struct Ordered<K, V> {
    index: HashMap<K, usize>,
    items: Vec<(K, V)>,
}

impl<K, V> Default for Ordered<K, V> {
    fn default() -> Self {
        Self { index: HashMap::new(), items: Vec::new() }
    }
}

impl<K: Hash + Eq + Copy, V> Ordered<K, V> {
    fn get(&self, key: &K) -> Option<&V> {
        self.index.get(key).map(|&at| &self.items[at].1)
    }

    fn contains(&self, key: &K) -> bool {
        self.index.contains_key(key)
    }

    fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    /// The first value for a key wins.
    fn add(&mut self, key: K, value: V) {
        if !self.index.contains_key(&key) {
            self.index.insert(key, self.items.len());
            self.items.push((key, value));
        }
    }

    /// Replaces the value in place, or adds it at the end.
    fn set(&mut self, key: K, value: V) {
        match self.index.get(&key) {
            Some(&at) => self.items[at].1 = value,
            None => self.add(key, value),
        }
    }

    fn entry(&mut self, key: K) -> &mut V
    where
        V: Default,
    {
        if !self.index.contains_key(&key) {
            self.add(key, V::default());
        }
        let at = self.index[&key];
        &mut self.items[at].1
    }

    fn iter(&self) -> impl Iterator<Item = (&K, &V)> {
        self.items.iter().map(|(k, v)| (k, v))
    }

    fn map<W>(&self, f: impl Fn(&V) -> W) -> Ordered<K, W> {
        Ordered { index: self.index.clone(), items: self.items.iter().map(|(k, v)| (*k, f(v))).collect() }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::catalog::satellites::CatalogTransponder;
    use crate::catalog::settings_schema;
    use crate::catalog::setup::SCHEMA;

    fn writer() -> CatalogWriter {
        let connection = Connection::open_in_memory().unwrap();
        connection.execute_batch(SCHEMA).unwrap();
        CatalogWriter { connection, setting_rows: 0 }
    }

    fn satellite(w: &CatalogWriter, id: i32, tkgs_mode: i32) {
        w.connection
            .execute(
                "INSERT INTO satellite (id, name, orbital_tenths, diseqc_port, lnb_low, lnb_high, lnb_switch, tkgs_mode)
                 VALUES (?1, 'S', ?2, 0, 9750, 10600, 11700, ?3)",
                params![id, 100 + id, tkgs_mode],
            )
            .unwrap();
    }

    fn channel(w: &CatalogWriter, position: i64, satellite_id: i32, transponder: i32, service_id: u16) {
        w.connection
            .execute(
                "INSERT INTO channel (position, satellite_id, transponder_pos, service_id, pmt_pid, video_pid, audio_pid,
                                      service_type, video_stream_type, audio_stream_type, has_video, has_audio,
                                      scrambled, categories, favorite, name, provider)
                 VALUES (?1, ?2, ?3, ?4, 100, 101, 102, 1, 2, 3, 1, 1, 0, '5', 1, 'Old', '')",
                params![position, satellite_id, transponder, service_id],
            )
            .unwrap();
    }

    fn scanned(service_id: u16, transponder_position: i32, name: &str) -> ScanChannelRow {
        ScanChannelRow {
            transponder_position,
            service_id,
            pmt_pid: 200,
            video_pid: 201,
            audio_pid: 202,
            teletext_pid: 8191,
            service_type: 1,
            video_stream_type: 2,
            audio_stream_type: 3,
            has_video: true,
            has_audio: true,
            scrambled: false,
            ca_system_id: 0,
            ca_pid: 8191,
            name: name.to_owned(),
            provider: "P".to_owned(),
        }
    }

    fn service(service_id: u16, lcn: u32, name: &str) -> TkgsServiceRow {
        TkgsServiceRow {
            service_id,
            lcn,
            video_pid: 100,
            audio_pid: 101,
            frequency_mhz: 12380,
            symbol_rate_ksps: 27500,
            polarisation: 'V',
            service_type: 1,
            category: 1,
            scrambled: false,
            name: name.to_owned(),
        }
    }

    fn list(services: Vec<TkgsServiceRow>) -> Vec<TkgsListRow> {
        vec![TkgsListRow { list_id: 7, name: "Liste".to_owned(), services }]
    }

    /// (service id, lcn, name bytes) in stored order.
    fn stored(w: &CatalogWriter) -> Vec<(u16, i64, Vec<u8>)> {
        w.connection
            .prepare("SELECT service_id, lcn, CAST(name AS BLOB) FROM tkgs_service ORDER BY list_position, position")
            .unwrap()
            .query_map([], |r| Ok((int(r, 0)? as u16, r.get(1)?, tkgs_received::bytes(r, 2)?)))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap()
    }

    fn channel_order(w: &CatalogWriter) -> Vec<(i64, u16)> {
        w.connection
            .prepare("SELECT position, service_id FROM channel ORDER BY position")
            .unwrap()
            .query_map([], |r| Ok((r.get(0)?, int(r, 1)? as u16)))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap()
    }

    #[test]
    fn settings_round_trip() {
        let mut w = writer();
        w.set_int("volume", 55).unwrap();
        assert_eq!(w.get_int("volume", 0), 55);
        assert_eq!(w.get_int("missing", 9), 9);
        w.connection.execute("INSERT INTO setting VALUES ('name', CAST(X'DD5A' AS TEXT))", []).unwrap();
        assert_eq!(w.get_text("name", ""), "\u{130}Z");

        let muted = settings_schema::find("muted").unwrap();
        assert_eq!(w.read(muted), SettingValue::Bool(false));
        w.write(muted, &SettingValue::Bool(true)).unwrap();
        assert_eq!(w.get_text("muted", ""), "1");
        assert_eq!(w.read(muted), SettingValue::Bool(true));
        let format = settings_schema::find("recording_name_format").unwrap();
        assert_eq!(w.read(format), SettingValue::Text("{yyyyMMdd}-{HHmm}-{number}-{title}".to_owned()));
        assert_eq!(w.setting_rows, 2);
    }

    #[test]
    fn merge_keeps_rows_and_removes_only_unseen() {
        let mut w = writer();
        satellite(&w, 0, 0);
        satellite(&w, 1, 0);
        channel(&w, 0, 1, 0, 10);
        channel(&w, 1, 0, 0, 99);
        channel(&w, 2, 1, 0, 11);
        channel(&w, 3, 1, 1, 12);
        channel(&w, 4, 1, 0, 13);
        let report = w.merge_scan(1, &[0], &[scanned(10, 0, "Yeni"), scanned(20, 0, "Ek")], &[10, 20, 13]).unwrap();
        assert_eq!(report, ScanMergeReport { added: 1, updated: 1, removed: 1 });
        assert_eq!(channel_order(&w), [(0, 10), (1, 99), (3, 12), (4, 13), (5, 20)]);
        let (name, favourite, categories, pmt): (String, i64, String, i64) = w
            .connection
            .query_row("SELECT name, favorite, categories, pmt_pid FROM channel WHERE position = 0", [], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
            })
            .unwrap();
        assert_eq!((name.as_str(), favourite, categories.as_str(), pmt), ("Yeni", 1, "5", 200));
    }

    #[test]
    fn install_and_remove_satellites() {
        let mut w = writer();
        let turksat = CatalogSatellite {
            name: "Türksat".to_owned(),
            orbital_tenths: 420,
            lnb_low_mhz: 9750,
            lnb_high_mhz: 10600,
            lnb_switch_mhz: 11700,
            transponders: vec![CatalogTransponder { frequency_mhz: 11054, symbol_rate_ksps: 30000, polarisation: 'V' }],
        };
        let other = CatalogSatellite { name: "Other".to_owned(), orbital_tenths: 130, ..turksat.clone() };
        assert_eq!(w.install_satellite(&turksat, 0).unwrap(), 0);
        assert_eq!(w.install_satellite(&other, 1).unwrap(), 1);
        assert_eq!(w.get_int("selected_satellite", -1), 1);
        assert_eq!(w.get_int("catalog_version", 0), 4);
        assert_eq!(w.tkgs_carriers(0).len(), 5);
        let carriers: i64 = w.connection.query_row("SELECT COUNT(*) FROM tkgs_transponder", [], |r| r.get(0)).unwrap();
        assert_eq!(carriers, 5);

        // Again at the same position: only the port changes.
        assert_eq!(w.install_satellite(&turksat, 3).unwrap(), 0);
        let satellites = w.satellites().unwrap();
        assert_eq!((satellites[0].diseqc_port, satellites[0].tkgs_mode), (3, TkgsMode::Automatic));
        assert_eq!(satellites[1].tkgs_mode, TkgsMode::Off);
        assert_eq!(w.transponders(0).unwrap().len(), 1);

        w.set_int("selected_satellite", 1).unwrap();
        assert!(w.remove_satellite(1).unwrap());
        assert!(!w.remove_satellite(1).unwrap());
        assert_eq!(w.get_int("selected_satellite", -1), 0);
        assert_eq!(w.satellites().unwrap().len(), 1);
    }

    #[test]
    fn transponders_take_the_next_position() {
        let w = writer();
        satellite(&w, 0, 0);
        assert_eq!(w.add_transponder(0, 12000, 27500, 'h').unwrap().position, 0);
        let second = w.add_transponder(0, 11000, 27500, 'v').unwrap();
        assert_eq!((second.position, second.polarisation), (1, 'V'));
        w.delete_transponder(0, 0).unwrap();
        assert_eq!(w.add_transponder(0, 12500, 27500, 'H').unwrap().position, 2);
        let frequencies: Vec<u32> = w.transponders(0).unwrap().iter().map(|t| t.frequency_mhz).collect();
        assert_eq!(frequencies, [11000, 12500]);
    }

    #[test]
    fn customisable_merge_keeps_the_users_edits() {
        let mut w = writer();
        satellite(&w, 0, 1);
        w.save_tkgs(0, &list(vec![service(1, 1, "A"), service(2, 2, "B"), service(3, 3, "C")]), &[], 0).unwrap();
        w.connection.execute("UPDATE satellite SET tkgs_mode = 2", []).unwrap();
        tkgs_received::ensure_kept(&w.connection, 0);
        // The user renames A to a Latin-5 name, renumbers B, deletes C and adds D.
        w.connection.execute("UPDATE tkgs_service SET name = CAST(X'C7DD' AS TEXT) WHERE service_id = 1", []).unwrap();
        w.connection.execute("UPDATE tkgs_service SET lcn = 5 WHERE service_id = 2", []).unwrap();
        w.connection.execute("DELETE FROM tkgs_service WHERE service_id = 3", []).unwrap();
        w.connection
            .execute(
                "INSERT INTO tkgs_service SELECT satellite_id, list_position, 9, 4, 7, video_pid, audio_pid, frequency,
                        symbol_rate, polarization, service_type, category, scrambled, 'D'
                 FROM tkgs_service WHERE service_id = 2",
                [],
            )
            .unwrap();

        let fresh = list(vec![
            service(1, 1, "A2"),
            service(2, 2, "B"),
            service(3, 3, "C"),
            service(5, 5, "E"),
            service(6, 6, "F"),
        ]);
        let changes = w.compare_tkgs(0, &fresh, &[]).unwrap();
        assert_eq!(changes.lists[0].added_channels, ["E", "F"]);
        assert_eq!(changes.lists[0].renamed_channels, ["A \u{2192} A2"]);

        let report = w.save_tkgs(0, &fresh, &[], 2).unwrap();
        assert_eq!((report.lists, report.services, report.scrambled_marked), (1, 5, 2));
        assert_eq!(
            stored(&w),
            [
                (1, 1, vec![0xC7, 0xDD]),
                (2, 5, b"B".to_vec()),
                (6, 6, b"F".to_vec()),
                (4, 7, b"D".to_vec()),
                (5, 8, b"E".to_vec()),
            ]
        );
        let received = tkgs_received::read(&w.connection, 0).unwrap().unwrap();
        assert_eq!(received[&7][&2], Entry { lcn: 2, name: b"B".to_vec() });
        assert_eq!(received[&7].len(), 5);
    }

    #[test]
    fn automatic_replaces_and_compares_with_the_stored_rows() {
        let mut w = writer();
        satellite(&w, 0, 1);
        w.connection.execute("UPDATE satellite SET selected_tkgs = 3", []).unwrap();
        w.connection
            .execute("INSERT INTO tkgs_category (satellite_id, position, code, user_defined, name) VALUES (0, 0, 32768, 1, 'Mine')", [])
            .unwrap();
        let categories = [
            TkgsCategoryRow { code: 1, name: "Haber".to_owned() },
            TkgsCategoryRow { code: 2, name: "Spor".to_owned() },
        ];
        w.save_tkgs(0, &list(vec![service(1, 1, "A"), service(2, 2, "B")]), &categories, 0).unwrap();
        assert_eq!(w.satellites().unwrap()[0].selected_tkgs_list, 0);
        let lists = w.tkgs_lists(0);
        assert_eq!((lists[0].list_id, lists[0].name.as_str(), lists[0].services), (7, "Liste", 2));

        // A row lost locally shows as added again.
        w.connection.execute("DELETE FROM tkgs_service WHERE service_id = 2", []).unwrap();
        let mut moved = service(1, 3, "A");
        moved.video_pid = 300;
        let fresh = list(vec![moved, service(2, 2, "B")]);
        let new_categories = [
            TkgsCategoryRow { code: 1, name: "Haberler".to_owned() },
            TkgsCategoryRow { code: 3, name: "Film".to_owned() },
        ];
        let changes = w.compare_tkgs(0, &fresh, &new_categories).unwrap();
        assert!(changes.has_changes());
        let change = &changes.lists[0];
        assert_eq!(change.added_channels, ["B"]);
        assert_eq!(change.renumbered_channels, ["A: 1 \u{2192} 3"]);
        assert_eq!(change.updated_channels, ["A"]);
        assert_eq!(changes.added_categories, ["Film"]);
        assert_eq!(changes.removed_categories, ["Spor"]);
        assert_eq!(changes.renamed_categories, ["Haber \u{2192} Haberler"]);

        let gone = w.compare_tkgs(0, &[], &categories).unwrap();
        assert!(gone.lists[0].removed_list);
        assert_eq!(gone.lists[0].name, "Liste");

        w.save_tkgs(0, &fresh, &new_categories, 0).unwrap();
        assert_eq!(stored(&w), [(1, 3, b"A".to_vec()), (2, 2, b"B".to_vec())]);
        let names: Vec<(i64, i64, String)> = w
            .connection
            .prepare("SELECT position, code, name FROM tkgs_category ORDER BY position")
            .unwrap()
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        assert_eq!(names, [(0, 32768, "Mine".to_owned()), (1, 1, "Haberler".to_owned()), (2, 3, "Film".to_owned())]);
    }

    fn shown(service_id: u16) -> ShownListEntry {
        ShownListEntry {
            service_id,
            video_pid: 100,
            audio_pid: 101,
            frequency_mhz: 12380,
            symbol_rate_ksps: 27500,
            polarisation: 'V',
            service_type: 1,
            scrambled: false,
            name: format!("S{service_id}"),
        }
    }

    #[test]
    fn shown_list_without_operator_list_moves_to_end() {
        let mut w = writer();
        satellite(&w, 0, 0);
        for (position, service_id) in [(0, 1), (1, 2), (2, 3)] {
            channel(&w, position, 0, 0, service_id);
        }
        let report = w.apply_to_shown_list(0, &[shown(1), shown(3)], &HashSet::from([1, 3])).unwrap();
        assert_eq!(report, ShownListReport { readded: 2, ..Default::default() });
        assert_eq!(channel_order(&w), [(0, 2), (1, 1), (2, 3)]);
    }

    #[test]
    fn shown_list_appends_to_a_customisable_list() {
        let mut w = writer();
        satellite(&w, 0, 1);
        w.save_tkgs(0, &list(vec![service(1, 1, "A"), service(2, 4, "B")]), &[], 0).unwrap();
        let locked = w.apply_to_shown_list(0, &[shown(9)], &HashSet::new()).unwrap();
        assert!(locked.locked && locked.operator_list);

        w.connection.execute("UPDATE satellite SET tkgs_mode = 2", []).unwrap();
        let report = w.apply_to_shown_list(0, &[shown(2), shown(9), shown(1)], &HashSet::from([2])).unwrap();
        assert_eq!(
            report,
            ShownListReport { appended: 1, readded: 1, already_there: 1, operator_list: true, locked: false }
        );
        assert_eq!(stored(&w), [(1, 1, b"A".to_vec()), (2, 2, b"S2".to_vec()), (9, 3, b"S9".to_vec())]);
    }

    #[test]
    fn scrambled_is_marked_on_both_tables() {
        let mut w = writer();
        satellite(&w, 0, 1);
        channel(&w, 0, 0, 0, 1);
        w.save_tkgs(0, &list(vec![service(1, 1, "A")]), &[], 0).unwrap();
        w.mark_scrambled(0, 1, 0x0B00, 300).unwrap();
        w.mark_scrambled(0, 1, 0, 0).unwrap();
        w.set_favourite(0, 1, false).unwrap();
        let row: (i64, i64, i64, i64) = w
            .connection
            .query_row("SELECT scrambled, ca_system_id, ca_pid, favorite FROM channel", [], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
            })
            .unwrap();
        assert_eq!(row, (1, 0x0B00, 300, 0));
        let operator: i64 = w.connection.query_row("SELECT scrambled FROM tkgs_service", [], |r| r.get(0)).unwrap();
        assert_eq!(operator, 1);
    }
}
