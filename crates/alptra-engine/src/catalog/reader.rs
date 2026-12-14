//! Reads the channel database read-only: what to tune and which pids to ask for.

use std::collections::HashMap;
use std::path::Path;

use anyhow::Result;
use chrono::{DateTime, Duration, Utc};
use rusqlite::{params, Connection, OptionalExtension};

use super::db::{self, flag, int, pid, polarisation, text, NULL_PID};
use super::models::{category_codes, Channel, EpgEntry, NowNext, Satellite, TkgsMode, Transponder, TuneParameters};
use super::tune;

const RADIO_SERVICE_TYPE: i32 = 2;

/// One look-back for "on air now": a programme can run for hours.
pub const LONGEST_PROGRAMME: Duration = Duration::hours(12);

pub struct ChannelCatalog {
    connection: Connection,
}

#[derive(Clone)]
struct ScannedChannel {
    position: i32,
    service_id: u16,
    pmt_pid: u16,
    video_pid: u16,
    audio_pid: u16,
    teletext_pid: u16,
    ca_system_id: u16,
    ca_pid: u16,
    transponder_position: i32,
    has_video: bool,
    has_audio: bool,
    scrambled: bool,
    favourite: bool,
    categories: String,
    name: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ListKind {
    pub operator_list: bool,
    pub automatic: bool,
}

impl ChannelCatalog {
    pub fn open(path: Option<&Path>) -> Result<Self> {
        Ok(Self { connection: db::open(path, false)? })
    }

    pub fn connection(&self) -> &Connection {
        &self.connection
    }

    pub fn selected_satellite_id(&self) -> i32 {
        self.setting_int("selected_satellite", 0)
    }

    pub fn setting_int(&self, key: &str, fallback: i32) -> i32 {
        setting_int(&self.connection, key, fallback)
    }

    pub fn setting_text(&self, key: &str, fallback: &str) -> String {
        setting_text(&self.connection, key).unwrap_or_else(|| fallback.to_owned())
    }

    /// Every satellite's channels, each tuned through its own satellite. The first
    /// keeps its numbers; each later one starts at the next thousand.
    pub fn channels(&self) -> Result<Vec<Channel>> {
        let mut satellites = self.satellites()?;
        for orphan in self.satellite_ids_with_channels()? {
            if satellites.iter().all(|s| s.id != orphan) {
                if let Some(found) = self.satellite(orphan)? {
                    satellites.push(found);
                }
            }
        }
        satellites.sort_by_key(|s| s.id);
        let mut channels = Vec::new();
        let mut highest = 0;
        for satellite in &satellites {
            let own = self.channels_of(satellite)?;
            if own.is_empty() {
                continue;
            }
            let offset = if highest == 0 { 0 } else { (highest / 1000 + 1) * 1000 };
            for mut channel in own {
                channel.number += offset;
                highest = highest.max(channel.number);
                channels.push(channel);
            }
        }
        Ok(channels)
    }

    /// The operator's list where in use and not empty, else the scan's order.
    pub fn channels_of(&self, satellite: &Satellite) -> Result<Vec<Channel>> {
        let scanned = self.scanned_channels(satellite.id)?;
        let transponders = self.transponders(satellite.id)?;
        if satellite.tkgs_mode != TkgsMode::Off {
            if let Some(tkgs) = self.tkgs_list(satellite.id, satellite.selected_tkgs_list, &scanned, &transponders)? {
                return Ok(tkgs);
            }
        }
        Ok(scan_order(&scanned, &transponders))
    }

    /// Per satellite id: whether its numbers come from an operator list, and whether that list is automatic.
    pub fn list_kinds(&self) -> Result<HashMap<i32, ListKind>> {
        let mut kinds = HashMap::new();
        for satellite in self.satellites()? {
            let mut operator_list = false;
            if satellite.tkgs_mode != TkgsMode::Off {
                operator_list = self.connection.query_row(
                    "SELECT EXISTS (SELECT 1 FROM tkgs_service WHERE satellite_id = ?1 AND list_position = ?2)",
                    params![satellite.id, satellite.selected_tkgs_list],
                    |r| r.get::<_, i64>(0),
                )? != 0;
            }
            kinds.insert(satellite.id, ListKind { operator_list, automatic: satellite.tkgs_mode == TkgsMode::Automatic });
        }
        Ok(kinds)
    }

    /// Visible satellites in the order they were added.
    pub fn satellites(&self) -> Result<Vec<Satellite>> {
        let ids: Vec<i32> = self
            .connection
            .prepare("SELECT id FROM satellite WHERE hidden = 0 ORDER BY id")?
            .query_map([], |r| int(r, 0))?
            .collect::<rusqlite::Result<_>>()?;
        let mut satellites = Vec::new();
        for id in ids {
            if let Some(s) = self.satellite(id)? {
                satellites.push(s);
            }
        }
        Ok(satellites)
    }

    fn satellite_ids_with_channels(&self) -> Result<Vec<i32>> {
        Ok(self
            .connection
            .prepare("SELECT DISTINCT satellite_id FROM channel")?
            .query_map([], |r| int(r, 0))?
            .collect::<rusqlite::Result<_>>()?)
    }

    fn scanned_channels(&self, satellite_id: i32) -> Result<HashMap<u16, ScannedChannel>> {
        let mut statement = self.connection.prepare(
            "SELECT position, service_id, pmt_pid, video_pid, audio_pid, teletext_pid,
                    ca_system_id, ca_pid, transponder_pos, has_video, has_audio,
                    scrambled, favorite, categories, CAST(name AS BLOB)
             FROM channel WHERE satellite_id = ?1 ORDER BY position",
        )?;
        let rows = statement.query_map([satellite_id], |r| {
            Ok(ScannedChannel {
                position: int(r, 0)?,
                service_id: pid(r, 1)?,
                pmt_pid: pid(r, 2)?,
                video_pid: pid(r, 3)?,
                audio_pid: pid(r, 4)?,
                teletext_pid: pid(r, 5)?,
                ca_system_id: pid(r, 6)?,
                ca_pid: pid(r, 7)?,
                transponder_position: int(r, 8)?,
                has_video: flag(r, 9)?,
                has_audio: flag(r, 10)?,
                scrambled: flag(r, 11)?,
                favourite: flag(r, 12)?,
                categories: r.get(13)?,
                name: text(r, 14)?,
            })
        })?;
        let mut by_service = HashMap::new();
        for row in rows {
            let row = row?;
            // The first row wins if a scan ever produced two.
            by_service.entry(row.service_id).or_insert(row);
        }
        Ok(by_service)
    }

    fn transponders(&self, satellite_id: i32) -> Result<HashMap<i32, Transponder>> {
        let mut statement = self.connection.prepare(
            "SELECT satellite_id, position, frequency, symbol_rate, polarization FROM transponder WHERE satellite_id = ?1",
        )?;
        let rows = statement.query_map([satellite_id], |r| {
            Ok(Transponder {
                satellite_id: int(r, 0)?,
                position: int(r, 1)?,
                frequency_mhz: int(r, 2)? as u32,
                symbol_rate_ksps: int(r, 3)? as u32,
                polarisation: polarisation(&r.get::<_, String>(4)?),
            })
        })?;
        let mut map = HashMap::new();
        for t in rows {
            let t = t?;
            map.insert(t.position, t);
        }
        Ok(map)
    }

    fn tkgs_list(
        &self,
        satellite_id: i32,
        list_position: i32,
        scanned: &HashMap<u16, ScannedChannel>,
        transponders: &HashMap<i32, Transponder>,
    ) -> Result<Option<Vec<Channel>>> {
        let mut statement = self.connection.prepare(
            "SELECT position, lcn, service_id, video_pid, audio_pid, frequency,
                    symbol_rate, polarization, service_type, category, scrambled, CAST(name AS BLOB)
             FROM tkgs_service WHERE satellite_id = ?1 AND list_position = ?2 ORDER BY position",
        )?;
        let rows = statement.query_map(params![satellite_id, list_position], |r| {
            let service_id = pid(r, 2)?;
            let row = scanned.get(&service_id);
            // The scan knows the real pids and carrier; the operator list still carries the carrier.
            let transponder = match row.and_then(|row| transponders.get(&row.transponder_position)) {
                Some(stored) => stored.clone(),
                None => Transponder {
                    satellite_id,
                    position: -1,
                    frequency_mhz: int(r, 5)? as u32,
                    symbol_rate_ksps: int(r, 6)? as u32,
                    polarisation: polarisation(&r.get::<_, String>(7)?),
                },
            };
            Ok(Channel {
                number: int(r, 1)?,
                position: row.map_or(-1, |c| c.position),
                satellite_id,
                service_id,
                pmt_pid: row.map_or(NULL_PID, |c| c.pmt_pid),
                video_pid: match row {
                    Some(c) => c.video_pid,
                    None => pid(r, 3)?,
                },
                audio_pid: match row {
                    Some(c) => c.audio_pid,
                    None => pid(r, 4)?,
                },
                teletext_pid: row.map_or(NULL_PID, |c| c.teletext_pid),
                ca_system_id: row.map_or(0, |c| c.ca_system_id),
                ca_pid: row.map_or(NULL_PID, |c| c.ca_pid),
                has_video: match row {
                    Some(c) => c.has_video,
                    None => int(r, 8)? != RADIO_SERVICE_TYPE,
                },
                has_audio: row.is_none_or(|c| c.has_audio),
                scrambled: match row {
                    Some(c) => c.scrambled,
                    None => flag(r, 10)?,
                },
                favourite: row.is_some_and(|c| c.favourite),
                categories: tkgs_categories(int(r, 9)?, row.map(|c| c.categories.as_str())),
                name: text(r, 11)?,
                transponder,
            })
        })?;
        let mut channels: Vec<Channel> = rows.collect::<rusqlite::Result<_>>()?;
        if channels.is_empty() {
            return Ok(None);
        }
        // LCN zero is unnumbered and goes after everything numbered.
        channels.sort_by_key(|c| (c.number == 0, if c.number == 0 { i32::MAX } else { c.number }));
        Ok(Some(channels))
    }

    pub fn satellite(&self, id: i32) -> Result<Option<Satellite>> {
        Ok(self
            .connection
            .query_row(
                "SELECT id, CAST(name AS BLOB), orbital_tenths, diseqc_port, lnb_low,
                        lnb_high, lnb_switch, diseqc_unc, tone_burst, diseqc_repeat,
                        tone_mode, lnb_power, tkgs_mode, selected_tkgs
                 FROM satellite WHERE id = ?1",
                [id],
                |r| {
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
                },
            )
            .optional()?)
    }

    pub fn tkgs_lists(&self, satellite_id: i32) -> Result<Vec<(i32, String)>> {
        Ok(self
            .connection
            .prepare("SELECT position, CAST(name AS BLOB) FROM tkgs_list WHERE satellite_id = ?1 ORDER BY position")?
            .query_map([satellite_id], |r| Ok((int(r, 0)?, text(r, 1)?)))?
            .collect::<rusqlite::Result<_>>()?)
    }

    /// Now and next per service, from a window around the moment.
    pub fn now_next(&self, moment: DateTime<Utc>) -> Result<HashMap<u16, NowNext>> {
        let from = (moment - LONGEST_PROGRAMME).timestamp();
        let to = (moment + Duration::hours(12)).timestamp();
        let mut statement = self.connection.prepare(
            "SELECT service_id, start_utc, duration, CAST(title AS BLOB), CAST(text AS BLOB)
             FROM epg_event WHERE start_utc BETWEEN ?1 AND ?2 ORDER BY service_id, start_utc",
        )?;
        let mut by_service: HashMap<u16, NowNext> = HashMap::new();
        for entry in statement.query_map(params![from, to], epg_row)? {
            let entry = entry?;
            let current = by_service.entry(entry.service_id).or_default();
            if entry.covers(moment) {
                current.now = Some(entry);
            } else if entry.start_utc > moment && current.next.as_ref().is_none_or(|n| entry.start_utc < n.start_utc) {
                current.next = Some(entry);
            }
        }
        by_service.retain(|_, n| n.now.is_some() || n.next.is_some());
        Ok(by_service)
    }

    pub fn schedule(&self, service_id: u16, from: DateTime<Utc>) -> Result<Vec<EpgEntry>> {
        Ok(self
            .connection
            .prepare(
                "SELECT service_id, start_utc, duration, CAST(title AS BLOB), CAST(text AS BLOB)
                 FROM epg_event WHERE service_id = ?1 AND start_utc >= ?2 ORDER BY start_utc",
            )?
            .query_map(params![service_id, from.timestamp()], epg_row)?
            .collect::<rusqlite::Result<_>>()?)
    }

    pub fn resolve_tune(&self, channel: &Channel) -> Result<Option<(Satellite, TuneParameters)>> {
        let Some(satellite) = self.satellite(channel.satellite_id)? else { return Ok(None) };
        Ok(tune::resolve(&satellite, &channel.transponder).map(|t| (satellite, t)))
    }
}

fn epg_row(r: &rusqlite::Row) -> rusqlite::Result<EpgEntry> {
    Ok(EpgEntry {
        service_id: int(r, 0)? as u16,
        start_utc: DateTime::from_timestamp(r.get(1)?, 0).unwrap_or_default(),
        duration: Duration::seconds(r.get(2)?),
        title: text(r, 3)?,
        description: text(r, 4)?,
    })
}

/// The operator's category always, with the viewer's own beside it.
fn tkgs_categories(operator_category: i32, filed: Option<&str>) -> String {
    let mut categories = category_codes::parse(filed);
    if !categories.contains(&operator_category) {
        categories.insert(0, operator_category);
    }
    category_codes::format(&categories)
}

fn scan_order(scanned: &HashMap<u16, ScannedChannel>, transponders: &HashMap<i32, Transponder>) -> Vec<Channel> {
    let mut rows: Vec<&ScannedChannel> = scanned.values().collect();
    rows.sort_by_key(|c| c.position);
    let mut number = 1;
    let mut channels = Vec::new();
    for row in rows {
        let Some(transponder) = transponders.get(&row.transponder_position) else { continue };
        channels.push(Channel {
            number,
            position: row.position,
            satellite_id: transponder.satellite_id,
            service_id: row.service_id,
            pmt_pid: row.pmt_pid,
            video_pid: row.video_pid,
            audio_pid: row.audio_pid,
            teletext_pid: row.teletext_pid,
            ca_system_id: row.ca_system_id,
            ca_pid: row.ca_pid,
            has_video: row.has_video,
            has_audio: row.has_audio,
            scrambled: row.scrambled,
            favourite: row.favourite,
            categories: row.categories.clone(),
            name: row.name.clone(),
            transponder: transponder.clone(),
        });
        number += 1;
    }
    channels
}

pub fn setting_int(connection: &Connection, key: &str, fallback: i32) -> i32 {
    connection
        .query_row("SELECT value FROM setting WHERE key = ?1", [key], |r| {
            Ok(match r.get_ref(0)? {
                rusqlite::types::ValueRef::Integer(v) => Some(v as i32),
                rusqlite::types::ValueRef::Text(t) => std::str::from_utf8(t).ok().and_then(|s| s.trim().parse().ok()),
                _ => None,
            })
        })
        .optional()
        .ok()
        .flatten()
        .flatten()
        .unwrap_or(fallback)
}

pub fn setting_text(connection: &Connection, key: &str) -> Option<String> {
    connection
        .query_row("SELECT CAST(value AS BLOB) FROM setting WHERE key = ?1", [key], |r| text(r, 0))
        .optional()
        .ok()
        .flatten()
}
