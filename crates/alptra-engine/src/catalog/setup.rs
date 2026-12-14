//! Creates the database a fresh installation lacks, with the native schema column
//! for column, so either application can open the file the other made.

use std::path::Path;

use anyhow::Result;
use rusqlite::Connection;

/// DTV_DB_SCHEMA_VERSION of the native application.
const SCHEMA_VERSION: i32 = 3;

pub const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS setting (
  key   TEXT PRIMARY KEY,
  value TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS satellite (
  id             INTEGER PRIMARY KEY,
  name           TEXT    NOT NULL,
  orbital_tenths INTEGER NOT NULL,
  diseqc_port    INTEGER NOT NULL,
  lnb_low        INTEGER NOT NULL,
  lnb_high       INTEGER NOT NULL,
  lnb_switch     INTEGER NOT NULL,
  hidden         INTEGER NOT NULL DEFAULT 0,
  tkgs_mode      INTEGER NOT NULL DEFAULT 0,
  selected_tkgs  INTEGER NOT NULL DEFAULT 0,
  diseqc_unc     INTEGER NOT NULL DEFAULT 0,
  tone_burst     INTEGER NOT NULL DEFAULT 0,
  diseqc_repeat  INTEGER NOT NULL DEFAULT 0,
  tone_mode      INTEGER NOT NULL DEFAULT 0,
  lnb_power      INTEGER NOT NULL DEFAULT 1);
CREATE TABLE IF NOT EXISTS transponder (
  satellite_id INTEGER NOT NULL,
  position     INTEGER NOT NULL,
  frequency    INTEGER NOT NULL,
  symbol_rate  INTEGER NOT NULL,
  polarization TEXT    NOT NULL,
  PRIMARY KEY (satellite_id, position));
CREATE TABLE IF NOT EXISTS tkgs_transponder (
  satellite_id INTEGER NOT NULL,
  position     INTEGER NOT NULL,
  frequency    INTEGER NOT NULL,
  symbol_rate  INTEGER NOT NULL,
  polarization TEXT    NOT NULL,
  table_pid    INTEGER NOT NULL,
  PRIMARY KEY (satellite_id, position));
CREATE TABLE IF NOT EXISTS tkgs_list (
  satellite_id INTEGER NOT NULL,
  position     INTEGER NOT NULL,
  list_id      INTEGER NOT NULL,
  name         TEXT    NOT NULL,
  PRIMARY KEY (satellite_id, position));
CREATE TABLE IF NOT EXISTS tkgs_category (
  satellite_id INTEGER NOT NULL,
  position     INTEGER NOT NULL,
  code         INTEGER NOT NULL,
  user_defined INTEGER NOT NULL DEFAULT 0,
  name         TEXT    NOT NULL,
  PRIMARY KEY (satellite_id, position));
CREATE TABLE IF NOT EXISTS tkgs_service (
  satellite_id  INTEGER NOT NULL,
  list_position INTEGER NOT NULL,
  position      INTEGER NOT NULL,
  service_id    INTEGER NOT NULL,
  lcn           INTEGER NOT NULL,
  video_pid     INTEGER NOT NULL,
  audio_pid     INTEGER NOT NULL,
  frequency     INTEGER NOT NULL,
  symbol_rate   INTEGER NOT NULL,
  polarization  TEXT    NOT NULL,
  service_type  INTEGER NOT NULL,
  category      INTEGER NOT NULL,
  scrambled     INTEGER NOT NULL,
  name          TEXT    NOT NULL,
  PRIMARY KEY (satellite_id, list_position, position));
CREATE TABLE IF NOT EXISTS epg_event (
  service_id INTEGER NOT NULL,
  start_utc  INTEGER NOT NULL,
  duration   INTEGER NOT NULL,
  event_id   INTEGER NOT NULL DEFAULT 0,
  title      TEXT    NOT NULL,
  text       TEXT    NOT NULL DEFAULT '',
  PRIMARY KEY (service_id, start_utc));
CREATE TABLE IF NOT EXISTS input_device (
  id   TEXT PRIMARY KEY,
  name TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS input_map (
  device  TEXT    NOT NULL,
  action  INTEGER NOT NULL,
  code    INTEGER NOT NULL,
  gesture INTEGER NOT NULL DEFAULT 0,
  PRIMARY KEY (device, action));
CREATE TABLE IF NOT EXISTS channel (
  position          INTEGER PRIMARY KEY,
  satellite_id      INTEGER NOT NULL,
  transponder_pos   INTEGER NOT NULL,
  service_id        INTEGER NOT NULL,
  pmt_pid           INTEGER NOT NULL,
  video_pid         INTEGER NOT NULL,
  audio_pid         INTEGER NOT NULL,
  teletext_pid      INTEGER NOT NULL DEFAULT 8191,
  ca_system_id      INTEGER NOT NULL DEFAULT 0,
  ca_pid            INTEGER NOT NULL DEFAULT 8191,
  service_type      INTEGER NOT NULL,
  video_stream_type INTEGER NOT NULL,
  audio_stream_type INTEGER NOT NULL,
  has_video         INTEGER NOT NULL,
  has_audio         INTEGER NOT NULL,
  scrambled         INTEGER NOT NULL,
  categories        TEXT    NOT NULL DEFAULT '',
  favorite          INTEGER NOT NULL DEFAULT 0,
  name              TEXT    NOT NULL,
  provider          TEXT    NOT NULL);
";

/// Creates the database with its tables where there is none; true when it did.
/// An existing file is left exactly as it is.
pub fn ensure_created(path: Option<&Path>) -> Result<bool> {
    let file = path.map(Path::to_path_buf).unwrap_or_else(super::db::default_path);
    if file.exists() {
        return Ok(false);
    }
    if let Some(parent) = file.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let connection = Connection::open(&file)?;
    // The native journal mode, so neither side changes it under the other.
    connection.execute_batch(&format!("PRAGMA journal_mode=WAL; {SCHEMA} PRAGMA user_version={SCHEMA_VERSION};"))?;
    Ok(true)
}
