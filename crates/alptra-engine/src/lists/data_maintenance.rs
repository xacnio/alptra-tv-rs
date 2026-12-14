//! Resets, backups and restores of what the program keeps.
//!
//! A backup uses SQLite's online backup, so it runs while the program does. Resets and restores are scheduled
//! and done at the next start, before the window, its timers or the receiver daemon open the databases.

use std::fmt;
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, LazyLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{bail, Result};
use chrono::{DateTime, FixedOffset, Local};
use rusqlite::{Connection, DatabaseName, OpenFlags};
use serde::de::{self, Deserializer, Visitor};
use serde::{Deserialize, Serialize, Serializer};
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipArchive, ZipWriter};

use crate::catalog::{db, settings_schema, setup};
use crate::iptv::store::IptvStore;

/// One part of what the program keeps, reset, backed up and restored on its own.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum DataPart {
    Settings,
    Satellite,
    Internet,
    Shortcuts,
    Recordings,
    Guide,
    Caches,
}

impl DataPart {
    pub const ALL: [DataPart; 7] =
        [Self::Settings, Self::Satellite, Self::Internet, Self::Shortcuts, Self::Recordings, Self::Guide, Self::Caches];

    pub fn name(self) -> &'static str {
        match self {
            Self::Settings => "Settings",
            Self::Satellite => "Satellite",
            Self::Internet => "Internet",
            Self::Shortcuts => "Shortcuts",
            Self::Recordings => "Recordings",
            Self::Guide => "Guide",
            Self::Caches => "Caches",
        }
    }
}

impl fmt::Display for DataPart {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

impl Serialize for DataPart {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.name())
    }
}

/// By name in any case, or by number, as the other application reads it.
impl<'de> Deserialize<'de> for DataPart {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct PartVisitor;

        impl Visitor<'_> for PartVisitor {
            type Value = DataPart;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a data part")
            }

            fn visit_str<E: de::Error>(self, value: &str) -> Result<DataPart, E> {
                let value = value.trim();
                DataPart::ALL
                    .into_iter()
                    .find(|part| part.name().eq_ignore_ascii_case(value))
                    .ok_or_else(|| E::custom(format!("unknown data part {value}")))
            }

            fn visit_u64<E: de::Error>(self, value: u64) -> Result<DataPart, E> {
                usize::try_from(value)
                    .ok()
                    .and_then(|index| DataPart::ALL.get(index).copied())
                    .ok_or_else(|| E::custom(format!("unknown data part {value}")))
            }

            fn visit_i64<E: de::Error>(self, value: i64) -> Result<DataPart, E> {
                match u64::try_from(value) {
                    Ok(value) => self.visit_u64(value),
                    Err(_) => Err(E::custom(format!("unknown data part {value}"))),
                }
            }
        }

        deserializer.deserialize_any(PartVisitor)
    }
}

/// What a part is made of in the two databases and on disk.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DataPartInfo {
    pub part: DataPart,
    pub title: &'static str,
    pub description: &'static str,
    pub dtv_tables: &'static [&'static str],
    pub iptv_tables: &'static [&'static str],
    /// Rows of dtv.db's setting table; None for none.
    pub dtv_keys: Option<Vec<&'static str>>,
    /// Rows of iptv.db's setting table; None for none.
    pub iptv_keys: Option<Vec<&'static str>>,
    /// Folders beside the databases, for a part that is only files.
    pub folders: &'static [&'static str],
    /// Whether a backup carries it; the guide and the caches are only ever read again.
    pub backed_up: bool,
}

/// A reset or a restore, waiting for the next start.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct PendingMaintenance {
    #[serde(default)]
    pub kind: String,
    #[serde(default)]
    pub parts: Vec<DataPart>,
    #[serde(default)]
    pub factory: bool,
    #[serde(default)]
    pub backup: Option<PathBuf>,
}

impl PendingMaintenance {
    pub fn reset(parts: Vec<DataPart>) -> Self {
        Self { kind: "reset".into(), parts, factory: false, backup: None }
    }

    pub fn factory_reset() -> Self {
        Self { kind: "reset".into(), parts: DataPart::ALL.to_vec(), factory: true, backup: None }
    }

    pub fn restore(parts: Vec<DataPart>, backup: PathBuf) -> Self {
        Self { kind: "restore".into(), parts, factory: false, backup: Some(backup) }
    }
}

/// What a backup file says it holds.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct BackupManifest {
    #[serde(default)]
    pub format: i32,
    #[serde(default = "no_time", with = "offset_time")]
    pub created: DateTime<FixedOffset>,
    #[serde(default)]
    pub version: String,
    #[serde(default)]
    pub parts: Vec<DataPart>,
}

fn no_time() -> DateTime<FixedOffset> {
    DateTime::<chrono::Utc>::MIN_UTC.fixed_offset()
}

/// A moment with its offset, as ISO 8601: "2026-12-10T14:05:09.1234567+03:00".
mod offset_time {
    use chrono::{DateTime, FixedOffset};
    use serde::{Deserialize, Deserializer, Serializer};

    pub fn serialize<S: Serializer>(moment: &DateTime<FixedOffset>, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&moment.format("%Y-%m-%dT%H:%M:%S%.f%:z").to_string())
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<DateTime<FixedOffset>, D::Error> {
        let text = String::deserialize(deserializer)?;
        DateTime::parse_from_rfc3339(&text).map_err(serde::de::Error::custom)
    }
}

/// The settings the settings pages show, and a few more of the program's own look.
fn setting_keys() -> Vec<&'static str> {
    let mut keys: Vec<&'static str> = Vec::new();
    for key in
        settings_schema::ALL.iter().map(|setting| setting.key).chain(["osd_compact", "no_copyright", "vout_mode"])
    {
        if !keys.contains(&key) {
            keys.push(key);
        }
    }
    keys
}

static PARTS: LazyLock<Vec<DataPartInfo>> = LazyLock::new(|| {
    vec![
        DataPartInfo {
            part: DataPart::Settings,
            title: "Settings",
            description:
                "Everything on the settings pages: the language, the look, the picture, subtitles and recording.",
            dtv_tables: &[],
            iptv_tables: &[],
            dtv_keys: Some(setting_keys()),
            iptv_keys: Some(vec!["preferred_country", "country", "country_chosen", "usage"]),
            folders: &[],
            backed_up: true,
        },
        DataPartInfo {
            part: DataPart::Satellite,
            title: "Satellites and channels",
            description: "The dish's satellites and transponders, the channel list with its numbers, favourites and \
                          categories, and the operator's list.",
            dtv_tables: &[
                "satellite",
                "transponder",
                "channel",
                "tkgs_category",
                "tkgs_list",
                "tkgs_service",
                "tkgs_transponder",
            ],
            iptv_tables: &[],
            dtv_keys: Some(vec![
                "catalog_version",
                "selected_satellite",
                "selected_transponder",
                "tkgs_last_read",
                "setup_done",
                "last_channel",
                "last_channel_satellite",
                "last_channel_sid",
                "last_channel_transponder",
            ]),
            iptv_keys: None,
            folders: &[],
            backed_up: true,
        },
        DataPartInfo {
            part: DataPart::Internet,
            title: "Internet channels and lists",
            description: "Playlists, their channels' names, groups and favourites, the internet sources of the mixed \
                          list, lists of one's own and saved filters.",
            dtv_tables: &[],
            iptv_tables: &[
                "source",
                "channel",
                "channel_pref",
                "group_pref",
                "backup_pref",
                "favourite",
                "custom_list",
                "custom_list_item",
                "saved_filter",
            ],
            dtv_keys: None,
            iptv_keys: Some(vec!["last_channel_key"]),
            folders: &[],
            backed_up: true,
        },
        DataPartInfo {
            part: DataPart::Shortcuts,
            title: "Shortcuts and remotes",
            description: "Keys and remote buttons, and the remotes taught to the program.",
            dtv_tables: &["input_device", "input_map"],
            iptv_tables: &[],
            dtv_keys: Some(vec!["cs_input_map", "input_actions_v2"]),
            iptv_keys: None,
            folders: &[],
            backed_up: true,
        },
        DataPartInfo {
            part: DataPart::Recordings,
            title: "Recording plans and history",
            description: "Planned recordings and the list of those done. The recorded files themselves are left where \
                          they are.",
            dtv_tables: &["recording_plan"],
            iptv_tables: &[],
            dtv_keys: None,
            iptv_keys: None,
            folders: &[],
            backed_up: true,
        },
        DataPartInfo {
            part: DataPart::Guide,
            title: "Programme guide",
            description:
                "What the satellite and the playlists have said is on. It is read again as channels are watched.",
            dtv_tables: &["epg_event"],
            iptv_tables: &["programme"],
            dtv_keys: None,
            iptv_keys: None,
            folders: &[],
            backed_up: false,
        },
        DataPartInfo {
            part: DataPart::Caches,
            title: "Caches",
            description: "Channel logos fetched from the internet and teletext pages kept from broadcasts.",
            dtv_tables: &[],
            iptv_tables: &[],
            dtv_keys: None,
            iptv_keys: None,
            folders: &["logo-cache", "teletext"],
            backed_up: false,
        },
    ]
});

pub fn parts() -> &'static [DataPartInfo] {
    &PARTS
}

pub fn info(part: DataPart) -> &'static DataPartInfo {
    PARTS.iter().find(|info| info.part == part).expect("every part is described")
}

fn joined(parts: &[DataPart]) -> String {
    parts.iter().map(|part| part.name()).collect::<Vec<_>>().join(",")
}

type Log = Arc<dyn Fn(&str) + Send + Sync>;

/// The two databases maintained, and where each step is written down.
#[derive(Clone)]
pub struct DataMaintenance {
    /// The channel database; another one only for a test on copies.
    pub dtv_path: PathBuf,
    /// The internet channels' database; another one only for a test on copies.
    pub iptv_path: PathBuf,
    log: Log,
}

impl Default for DataMaintenance {
    fn default() -> Self {
        Self::new(db::default_path(), IptvStore::default_path())
    }
}

impl DataMaintenance {
    pub fn new(dtv_path: PathBuf, iptv_path: PathBuf) -> Self {
        Self { dtv_path, iptv_path, log: Arc::new(|_| {}) }
    }

    /// Where each step is written down; the application gives its diagnostic log.
    pub fn with_log(mut self, log: impl Fn(&str) + Send + Sync + 'static) -> Self {
        self.log = Arc::new(log);
        self
    }

    fn log(&self, line: &str) {
        (self.log)(line);
    }

    pub fn folder(&self) -> PathBuf {
        self.dtv_path.parent().map(Path::to_path_buf).unwrap_or_default()
    }

    fn pending_path(&self) -> PathBuf {
        self.folder().join("pending-maintenance.json")
    }

    // --- waiting for the next start ---

    pub fn schedule(&self, work: &PendingMaintenance) -> Result<()> {
        fs::create_dir_all(self.folder())?;
        write_atomically(&self.pending_path(), serde_json::to_string_pretty(work)?.as_bytes())?;
        self.log(&format!(
            "maintenance scheduled: {}{} {}",
            work.kind,
            if work.factory { " (factory)" } else { "" },
            joined(&work.parts)
        ));
        Ok(())
    }

    /// A scheduled reset or restore given up before the program started again.
    pub fn cancel_pending(&self) {
        self.try_delete(&self.pending_path());
        self.try_delete(&self.folder().join("pending-restore.zip"));
    }

    /// At start, before the window and before any database is opened: does what was scheduled, once.
    pub fn run_pending(&self) {
        let pending = self.pending_path();
        if !pending.is_file() {
            return;
        }

        let read = fs::read_to_string(&pending)
            .map_err(anyhow::Error::from)
            .and_then(|text| Ok(serde_json::from_str::<Option<PendingMaintenance>>(&text)?));
        // Never twice: work that failed half way is not tried again at every start.
        let _ = fs::remove_file(&pending);
        let work = match read {
            Ok(Some(work)) => work,
            Ok(None) => return,
            Err(error) => {
                self.log(&format!("maintenance: the pending work could not be read: {error}"));
                return;
            }
        };

        let done = match (&work.backup, work.kind.as_str()) {
            (Some(backup), "restore") => self.restore(backup, &work.parts).map(|()| self.try_delete(backup)),
            _ if work.factory => {
                self.factory_reset();
                Ok(())
            }
            _ => self.reset(&work.parts),
        };
        match done {
            Ok(()) => self.log(&format!("maintenance done: {} {}", work.kind, joined(&work.parts))),
            Err(error) => self.log(&format!("maintenance failed: {error:?}")),
        }
    }

    // --- reset ---

    /// After a reset, sync's memory (sync-last.json) would make the next sync treat every emptied record as a user
    /// deletion and push it to other devices. Forgetting it makes a reset empty this device, not the account.
    fn forget_sync_memory(&self, sign_out: bool) {
        let folder = self.folder();
        self.try_delete(&folder.join("sync-last.json"));
        if !sign_out {
            return;
        }

        // A factory reset also signs out: email, refresh token and read-file record go (cloud data is untouched).
        self.try_delete(&folder.join("sync-state.json"));
        self.try_delete(&folder.join("sync-token.dat"));
    }

    fn factory_reset(&self) {
        self.forget_sync_memory(true);
        for database in [&self.dtv_path, &self.iptv_path] {
            for suffix in ["", "-wal", "-shm"] {
                let mut file = database.clone().into_os_string();
                file.push(suffix);
                self.try_delete(Path::new(&file));
            }
        }

        let folder = self.folder();
        for info in parts() {
            for name in info.folders {
                self.try_delete_folder(&folder.join(name));
            }
        }
    }

    fn reset(&self, chosen_parts: &[DataPart]) -> Result<()> {
        let chosen: Vec<&DataPartInfo> = chosen_parts.iter().map(|part| info(*part)).collect();
        if chosen_parts.iter().any(|part| matches!(part, DataPart::Internet | DataPart::Settings | DataPart::Satellite))
        {
            self.forget_sync_memory(false);
        }
        with_database(&self.dtv_path, None, |connection| {
            for info in &chosen {
                clear(connection, "main", info.dtv_tables, info.dtv_keys.as_deref())?;
            }
            Ok(())
        })?;
        with_database(&self.iptv_path, None, |connection| {
            for info in &chosen {
                clear(connection, "main", info.iptv_tables, info.iptv_keys.as_deref())?;
            }
            Ok(())
        })?;

        let folder = self.folder();
        for info in &chosen {
            for name in info.folders {
                self.try_delete_folder(&folder.join(name));
            }
        }
        Ok(())
    }

    // --- backup ---

    /// The chosen parts of both databases, copied as they are now, into one zip file.
    pub fn create_backup(&self, zip_path: &Path, chosen_parts: &[DataPart]) -> Result<()> {
        let work = std::env::temp_dir().join(format!("alptra-tv-backup-{}", unique_suffix()));
        fs::create_dir_all(&work)?;
        let made = self.write_backup(&work, zip_path, chosen_parts);
        self.try_delete_folder(&work);
        made?;
        self.log(&format!("backup written: {} ({})", zip_path.display(), joined(chosen_parts)));
        Ok(())
    }

    fn write_backup(&self, work: &Path, zip_path: &Path, chosen_parts: &[DataPart]) -> Result<()> {
        let left: Vec<&DataPartInfo> = parts().iter().filter(|info| !chosen_parts.contains(&info.part)).collect();
        let chosen: Vec<&DataPartInfo> = parts().iter().filter(|info| chosen_parts.contains(&info.part)).collect();
        copy_database(&self.dtv_path, &work.join("dtv.db"), false, |connection| {
            for info in &left {
                clear(connection, "main", info.dtv_tables, info.dtv_keys.as_deref())?;
            }
            keep_only(connection, chosen.iter().flat_map(|info| info.dtv_keys.iter().flatten().copied()))
        })?;
        copy_database(&self.iptv_path, &work.join("iptv.db"), true, |connection| {
            for info in &left {
                clear(connection, "main", info.iptv_tables, info.iptv_keys.as_deref())?;
            }
            keep_only(connection, chosen.iter().flat_map(|info| info.iptv_keys.iter().flatten().copied()))
        })?;

        let manifest = BackupManifest {
            format: 1,
            created: Local::now().fixed_offset(),
            version: env!("CARGO_PKG_VERSION").to_owned(),
            parts: chosen_parts.to_vec(),
        };
        fs::write(work.join("manifest.json"), serde_json::to_string_pretty(&manifest)?)?;

        // Written beside the file first, so a backup already there is replaced only by a whole one.
        let mut temporary = zip_path.as_os_str().to_owned();
        temporary.push(".tmp");
        let temporary = PathBuf::from(temporary);
        let zipped = zip_folder(work, &temporary).and_then(|()| Ok(fs::rename(&temporary, zip_path)?));
        if zipped.is_err() {
            let _ = fs::remove_file(&temporary);
        }
        zipped
    }

    /// What a backup file holds; None when it is not one of this program's.
    pub fn read_backup(&self, zip_path: &Path) -> Option<BackupManifest> {
        match read_manifest(zip_path) {
            Ok(manifest) => manifest.filter(|manifest| manifest.format == 1),
            Err(error) => {
                self.log(&format!("backup could not be read: {error}"));
                None
            }
        }
    }

    // --- restore, at start ---

    fn restore(&self, zip_path: &Path, chosen_parts: &[DataPart]) -> Result<()> {
        let work = std::env::temp_dir().join(format!("alptra-tv-restore-{}", unique_suffix()));
        let done = self.restore_from(zip_path, &work, chosen_parts);
        self.try_delete_folder(&work);
        done
    }

    fn restore_from(&self, zip_path: &Path, work: &Path, chosen_parts: &[DataPart]) -> Result<()> {
        ZipArchive::new(File::open(zip_path)?)?.extract(work)?;
        let chosen: Vec<&DataPartInfo> =
            chosen_parts.iter().map(|part| info(*part)).filter(|info| info.backed_up).collect();

        let dtv_backup = work.join("dtv.db");
        if dtv_backup.is_file() && chosen.iter().any(|info| !info.dtv_tables.is_empty() || info.dtv_keys.is_some()) {
            setup::ensure_created(Some(&self.dtv_path))?;
            with_database(&self.dtv_path, Some(&dtv_backup), |connection| {
                for info in &chosen {
                    copy_part(connection, info.dtv_tables, info.dtv_keys.as_deref())?;
                }
                Ok(())
            })?;
        }

        let iptv_backup = work.join("iptv.db");
        if iptv_backup.is_file() && chosen.iter().any(|info| !info.iptv_tables.is_empty() || info.iptv_keys.is_some()) {
            // Opened once so its tables are there to be filled.
            drop(IptvStore::open(Some(&self.iptv_path))?);
            with_database(&self.iptv_path, Some(&iptv_backup), |connection| {
                for info in &chosen {
                    copy_part(connection, info.iptv_tables, info.iptv_keys.as_deref())?;
                }
                Ok(())
            })?;
        }
        Ok(())
    }

    fn try_delete(&self, file: &Path) {
        if !file.is_file() {
            return;
        }
        if let Err(error) = fs::remove_file(file) {
            self.log(&format!("maintenance: {} could not be deleted: {error}", file.display()));
        }
    }

    fn try_delete_folder(&self, folder: &Path) {
        if !folder.is_dir() {
            return;
        }
        if let Err(error) = fs::remove_dir_all(folder) {
            self.log(&format!("maintenance: {} could not be deleted: {error}", folder.display()));
        }
    }
}

// --- plumbing ---

/// A part's tables and setting rows, the backup's in place of those here, column by column where both have it.
fn copy_part(connection: &Connection, tables: &[&str], keys: Option<&[&str]>) -> Result<()> {
    for table in tables {
        let here = columns(connection, "main", table)?;
        let there = columns(connection, "backup", table)?;
        if here.is_empty() || there.is_empty() {
            continue;
        }

        let mut shared: Vec<&String> = Vec::new();
        for column in &here {
            if there.iter().any(|other| other.eq_ignore_ascii_case(column))
                && !shared.iter().any(|taken| taken.eq_ignore_ascii_case(column))
            {
                shared.push(column);
            }
        }
        let list = shared.iter().map(|column| format!("\"{column}\"")).collect::<Vec<_>>().join(", ");
        execute(connection, &format!("DELETE FROM main.\"{table}\""))?;
        execute(connection, &format!("INSERT INTO main.\"{table}\" ({list}) SELECT {list} FROM backup.\"{table}\""))?;
    }

    if let Some(keys) = keys {
        if !columns(connection, "backup", "setting")?.is_empty() {
            clear(connection, "main", &[], Some(keys))?;
            for key in keys {
                connection.execute(
                    "INSERT OR REPLACE INTO main.setting(key, value) SELECT key, value FROM backup.setting WHERE key = ?1",
                    [key],
                )?;
            }
        }
    }
    Ok(())
}

/// A part's tables emptied and its setting rows removed; what is not there is passed over.
fn clear(connection: &Connection, schema: &str, tables: &[&str], keys: Option<&[&str]>) -> Result<()> {
    for table in tables {
        if !columns(connection, schema, table)?.is_empty() {
            execute(connection, &format!("DELETE FROM {schema}.\"{table}\""))?;
        }
    }

    let Some(keys) = keys else { return Ok(()) };
    if columns(connection, schema, "setting")?.is_empty() {
        return Ok(());
    }
    for key in keys {
        connection.execute(&format!("DELETE FROM {schema}.setting WHERE key = ?1"), [key])?;
    }
    Ok(())
}

/// A backup's setting rows cut down to the chosen parts' own. A restore only ever reads those, and whatever else a
/// database holds -- a card server's password the native application keeps, for one -- stays out of the file.
fn keep_only<'a>(connection: &Connection, keys: impl Iterator<Item = &'a str>) -> Result<()> {
    if columns(connection, "main", "setting")?.is_empty() {
        return Ok(());
    }

    execute(connection, "CREATE TEMP TABLE kept(key TEXT PRIMARY KEY)")?;
    for key in keys {
        connection.execute("INSERT OR IGNORE INTO temp.kept(key) VALUES (?1)", [key])?;
    }
    execute(connection, "DELETE FROM main.setting WHERE key NOT IN (SELECT key FROM temp.kept)")?;
    execute(connection, "DROP TABLE temp.kept")?;
    Ok(())
}

fn columns(connection: &Connection, schema: &str, table: &str) -> Result<Vec<String>> {
    let mut statement = connection.prepare(&format!("PRAGMA {schema}.table_info(\"{table}\")"))?;
    let rows = statement.query_map([], |row| row.get::<_, String>(1))?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

fn open(file: &Path, flags: OpenFlags) -> Result<Connection> {
    let connection = Connection::open_with_flags(file, flags)?;
    connection.busy_timeout(Duration::from_secs(30))?;
    Ok(connection)
}

/// A database changed in one transaction; one that is not there is left alone. A backup to copy from is attached
/// first: SQLite attaches nothing inside a transaction.
fn with_database(file: &Path, attach: Option<&Path>, change: impl FnOnce(&Connection) -> Result<()>) -> Result<()> {
    if !file.is_file() {
        return Ok(());
    }

    let connection = open(file, OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX)?;
    if let Some(backup) = attach {
        connection.execute("ATTACH DATABASE ?1 AS backup", [backup.to_string_lossy()])?;
    }

    execute(&connection, "BEGIN IMMEDIATE")?;
    if let Err(error) = change(&connection).and_then(|()| execute(&connection, "COMMIT")) {
        let _ = execute(&connection, "ROLLBACK");
        return Err(error);
    }

    if attach.is_some() {
        execute(&connection, "DETACH DATABASE backup")?;
    }
    execute(&connection, "PRAGMA wal_checkpoint(TRUNCATE)")?;
    Ok(())
}

/// A consistent copy of a database in use, then trimmed and made small.
fn copy_database(from: &Path, to: &Path, iptv: bool, trim: impl FnOnce(&Connection) -> Result<()>) -> Result<()> {
    if !from.is_file() {
        return Ok(());
    }

    let source = open(from, OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX)?;
    source.backup(DatabaseName::Main, to, None)?;
    drop(source);

    let copy = open(to, OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX)?;
    // The guide is never carried: it is large and read again anyway.
    for info in parts().iter().filter(|info| !info.backed_up) {
        clear(&copy, "main", if iptv { info.iptv_tables } else { info.dtv_tables }, None)?;
    }
    trim(&copy)?;
    execute(&copy, "PRAGMA journal_mode=DELETE")?;
    execute(&copy, "VACUUM")?;
    Ok(())
}

/// Every file of a folder, by name, into a new zip file.
fn zip_folder(folder: &Path, zip_path: &Path) -> Result<()> {
    let mut files: Vec<PathBuf> = fs::read_dir(folder)?
        .filter_map(|entry| entry.ok().map(|entry| entry.path()))
        .filter(|path| path.is_file())
        .collect();
    files.sort();

    let mut writer = ZipWriter::new(File::create(zip_path)?);
    for file in files {
        let name = file.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default();
        let large = fs::metadata(&file)?.len() >= u64::from(u32::MAX);
        let options = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated).large_file(large);
        writer.start_file(name, options)?;
        io::copy(&mut File::open(&file)?, &mut writer)?;
    }
    writer.finish()?.sync_all()?;
    Ok(())
}

fn read_manifest(zip_path: &Path) -> Result<Option<BackupManifest>> {
    let mut archive = ZipArchive::new(File::open(zip_path)?)?;
    let mut entry = match archive.by_name("manifest.json") {
        Ok(entry) => entry,
        Err(zip::result::ZipError::FileNotFound) => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    let mut text = String::new();
    entry.read_to_string(&mut text)?;
    Ok(serde_json::from_str::<Option<BackupManifest>>(text.trim_start_matches('\u{feff}'))?)
}

/// Written beside the file and then put in its place, so a reader never sees half of it.
fn write_atomically(file: &Path, bytes: &[u8]) -> Result<()> {
    let mut temporary = file.as_os_str().to_owned();
    temporary.push(".tmp");
    let temporary = PathBuf::from(temporary);
    let written = File::create(&temporary).and_then(|mut out| {
        out.write_all(bytes)?;
        out.sync_all()
    });
    if let Err(error) = written.and_then(|()| fs::rename(&temporary, file)) {
        let _ = fs::remove_file(&temporary);
        bail!("{} could not be written: {error}", file.display());
    }
    Ok(())
}

fn execute(connection: &Connection, sql: &str) -> Result<()> {
    connection.execute_batch(sql)?;
    Ok(())
}

/// A name no other run of this or another process takes.
fn unique_suffix() -> String {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let nanos = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |since| since.as_nanos() as u64);
    format!("{:016x}{:08x}{:08x}", nanos, std::process::id(), COUNTER.fetch_add(1, Ordering::Relaxed))
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use super::*;
    use crate::iptv::{IptvSource, IptvSourceKind, PlaylistEntry};

    struct Copies {
        _dir: tempfile::TempDir,
        folder: PathBuf,
        maintenance: DataMaintenance,
        lines: Arc<Mutex<Vec<String>>>,
    }

    fn copies() -> Copies {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("data");
        let dtv = folder.join("dtv.db");
        let iptv = folder.join("iptv.db");
        setup::ensure_created(Some(&dtv)).unwrap();
        let connection = Connection::open(&dtv).unwrap();
        connection
            .execute_batch(
                "INSERT INTO satellite (id, name, orbital_tenths, diseqc_port, lnb_low, lnb_high, lnb_switch)
                     VALUES (0, 'Turksat', 420, 0, 9750, 10600, 11700);
                 INSERT INTO input_device (id, name) VALUES ('kb', 'Keyboard');
                 INSERT INTO input_map (device, action, code) VALUES ('kb', 1, 38), ('kb', 2, 40);
                 INSERT INTO setting (key, value) VALUES ('language', '1'), ('setup_done', '1'),
                     ('selected_satellite', '0'), ('cam_password', 'secret'), ('cs_input_map', 'x');
                 INSERT INTO epg_event (service_id, start_utc, duration, title) VALUES (1, 0, 60, 'News');",
            )
            .unwrap();
        drop(connection);

        let store = IptvStore::open(Some(&iptv)).unwrap();
        let source = store
            .add_source(&IptvSource::new(
                0,
                IptvSourceKind::M3u,
                "Provider",
                "http://example.invalid/a.m3u",
                "",
                "",
                "",
            ))
            .unwrap();
        let entry = |name: &str| PlaylistEntry {
            name: name.into(),
            group: "A".into(),
            stream_url: format!("http://example.invalid/{name}"),
            ..Default::default()
        };
        store.replace_channels(source, &[entry("One"), entry("Two")]).unwrap();
        store.set_text("preferred_country", "TR").unwrap();
        store.set_text("last_channel_key", "iptv:1:One").unwrap();
        drop(store);

        fs::create_dir_all(folder.join("logo-cache")).unwrap();
        fs::write(folder.join("logo-cache").join("a.png"), "x").unwrap();
        fs::write(folder.join("sync-last.json"), "{}").unwrap();
        fs::write(folder.join("sync-token.dat"), "t").unwrap();

        let lines = Arc::new(Mutex::new(Vec::new()));
        let written = lines.clone();
        let maintenance =
            DataMaintenance::new(dtv, iptv).with_log(move |line| written.lock().unwrap().push(line.to_owned()));
        Copies { _dir: dir, folder, maintenance, lines }
    }

    fn rows(file: &Path, table: &str) -> i64 {
        let connection = Connection::open(file).unwrap();
        let exists: i64 = connection
            .query_row("SELECT count(*) FROM sqlite_master WHERE type = 'table' AND name = ?1", [table], |r| r.get(0))
            .unwrap();
        if exists == 0 {
            return -1;
        }
        connection.query_row(&format!("SELECT count(*) FROM \"{table}\""), [], |r| r.get(0)).unwrap()
    }

    fn has_key(file: &Path, key: &str) -> bool {
        let connection = Connection::open(file).unwrap();
        connection.query_row("SELECT count(*) FROM setting WHERE key = ?1", [key], |r| r.get::<_, i64>(0)).unwrap() > 0
    }

    fn backed_up() -> Vec<DataPart> {
        parts().iter().filter(|info| info.backed_up).map(|info| info.part).collect()
    }

    #[test]
    fn backup_reset_and_restore() {
        let c = copies();
        let m = &c.maintenance;
        let (dtv, iptv) = (m.dtv_path.clone(), m.iptv_path.clone());

        let zip = c.folder.join("backup.zip");
        m.create_backup(&zip, &backed_up()).unwrap();
        let manifest = m.read_backup(&zip).unwrap();
        assert_eq!(manifest.parts, backed_up());
        assert_eq!(manifest.format, 1);
        assert!(!zip.with_extension("zip.tmp").exists());

        // Nothing outside the parts, and no guide, in the file.
        let opened = c.folder.join("opened");
        ZipArchive::new(File::open(&zip).unwrap()).unwrap().extract(&opened).unwrap();
        assert!(!has_key(&opened.join("dtv.db"), "cam_password"));
        assert!(has_key(&opened.join("dtv.db"), "language"));
        assert_eq!(rows(&opened.join("dtv.db"), "epg_event"), 0);
        assert_eq!(rows(&dtv, "epg_event"), 1);
        assert_eq!(rows(&opened.join("iptv.db"), "channel"), 2);

        // Channels and internet lists reset: they are gone, the rest is not.
        m.schedule(&PendingMaintenance::reset(vec![DataPart::Satellite, DataPart::Internet, DataPart::Caches]))
            .unwrap();
        m.run_pending();
        assert_eq!((rows(&dtv, "satellite"), rows(&iptv, "channel"), rows(&iptv, "source")), (0, 0, 0));
        assert_eq!(rows(&dtv, "input_map"), 2);
        assert!(has_key(&dtv, "language") && !has_key(&dtv, "setup_done"));
        assert!(!has_key(&iptv, "last_channel_key") && has_key(&iptv, "preferred_country"));
        assert!(!c.folder.join("logo-cache").exists());
        assert!(!c.folder.join("sync-last.json").exists() && c.folder.join("sync-token.dat").exists());
        assert!(!c.folder.join("pending-maintenance.json").exists());

        // Settings and shortcuts reset as well, then everything restored.
        m.schedule(&PendingMaintenance::reset(vec![DataPart::Settings, DataPart::Shortcuts])).unwrap();
        m.run_pending();
        assert!(!has_key(&dtv, "language") && !has_key(&iptv, "preferred_country"));
        assert_eq!(rows(&dtv, "input_map"), 0);
        assert!(has_key(&dtv, "cam_password"));

        let kept = c.folder.join("pending-restore.zip");
        fs::copy(&zip, &kept).unwrap();
        m.schedule(&PendingMaintenance::restore(backed_up(), kept.clone())).unwrap();
        m.run_pending();
        assert_eq!((rows(&dtv, "satellite"), rows(&dtv, "input_map")), (1, 2));
        assert_eq!((rows(&iptv, "channel"), rows(&iptv, "source")), (2, 1));
        assert!(has_key(&dtv, "language") && has_key(&dtv, "setup_done") && has_key(&dtv, "cs_input_map"));
        assert!(has_key(&iptv, "preferred_country") && has_key(&iptv, "last_channel_key"));
        assert!(has_key(&dtv, "cam_password"), "a setting no part owns is left as it is");
        assert!(!kept.exists());

        // A restore of one part leaves the others as they are.
        m.schedule(&PendingMaintenance::reset(vec![DataPart::Satellite, DataPart::Shortcuts])).unwrap();
        m.run_pending();
        fs::copy(&zip, &kept).unwrap();
        m.schedule(&PendingMaintenance::restore(vec![DataPart::Satellite], kept.clone())).unwrap();
        m.run_pending();
        assert_eq!((rows(&dtv, "satellite"), rows(&dtv, "input_map")), (1, 0));

        m.schedule(&PendingMaintenance::factory_reset()).unwrap();
        m.run_pending();
        assert!(!dtv.exists() && !iptv.exists());
        assert!(!c.folder.join("sync-token.dat").exists());

        let lines = c.lines.lock().unwrap();
        assert!(lines.iter().any(|line| line
            == "maintenance scheduled: reset (factory) Settings,Satellite,Internet,Shortcuts,Recordings,Guide,Caches"));
        assert!(!lines.iter().any(|line| line.starts_with("maintenance failed")), "{lines:?}");
    }

    #[test]
    fn pending_work_is_done_once_and_cancelled() {
        let c = copies();
        let m = &c.maintenance;
        fs::write(m.folder().join("pending-maintenance.json"), "{not json").unwrap();
        m.run_pending();
        assert!(!m.folder().join("pending-maintenance.json").exists());
        assert_eq!(rows(&m.dtv_path, "satellite"), 1);
        assert!(c.lines.lock().unwrap()[0].starts_with("maintenance: the pending work could not be read"));

        m.schedule(&PendingMaintenance::reset(vec![DataPart::Satellite])).unwrap();
        fs::write(m.folder().join("pending-restore.zip"), "x").unwrap();
        m.cancel_pending();
        m.run_pending();
        assert_eq!(rows(&m.dtv_path, "satellite"), 1);
        assert!(!m.folder().join("pending-restore.zip").exists());
    }

    #[test]
    fn a_failed_restore_changes_nothing() {
        let c = copies();
        let m = &c.maintenance;
        let bad = c.folder.join("bad.zip");
        let mut writer = ZipWriter::new(File::create(&bad).unwrap());
        writer.start_file("dtv.db", SimpleFileOptions::default()).unwrap();
        writer.write_all(b"not a database at all").unwrap();
        writer.finish().unwrap();

        assert!(m.read_backup(&bad).is_none());
        m.schedule(&PendingMaintenance::restore(vec![DataPart::Satellite], bad.clone())).unwrap();
        m.run_pending();
        assert_eq!(rows(&m.dtv_path, "satellite"), 1);
        assert!(bad.exists(), "the backup stays when it could not be restored");
        assert!(c.lines.lock().unwrap().iter().any(|line| line.starts_with("maintenance failed")));
        assert!(m.read_backup(&c.folder.join("missing.zip")).is_none());
    }

    #[test]
    fn json_as_the_other_application_writes_it() {
        let work = PendingMaintenance::restore(vec![DataPart::Satellite], PathBuf::from("C:/x/pending-restore.zip"));
        let json = serde_json::to_string(&work).unwrap();
        assert_eq!(
            json,
            r#"{"Kind":"restore","Parts":["Satellite"],"Factory":false,"Backup":"C:/x/pending-restore.zip"}"#
        );
        let read: PendingMaintenance = serde_json::from_str(r#"{"Kind":"reset","Parts":["internet",4]}"#).unwrap();
        assert_eq!(read.parts, vec![DataPart::Internet, DataPart::Recordings]);
        assert!(!read.factory && read.backup.is_none());

        let manifest: BackupManifest = serde_json::from_str(
            r#"{"Format":1,"Created":"2026-12-10T14:05:09.1234567+03:00","Version":"1.5.13.0","Parts":["Settings","Guide"]}"#,
        )
        .unwrap();
        assert_eq!(manifest.parts, vec![DataPart::Settings, DataPart::Guide]);
        assert_eq!(manifest.created.offset().local_minus_utc(), 3 * 3600);
        let again: BackupManifest = serde_json::from_str(&serde_json::to_string(&manifest).unwrap()).unwrap();
        assert_eq!(again, manifest);
    }

    #[test]
    fn every_part_is_described_once() {
        for part in DataPart::ALL {
            assert_eq!(info(part).part, part);
        }
        assert_eq!(parts().len(), DataPart::ALL.len());
        let settings = info(DataPart::Settings).dtv_keys.as_ref().unwrap();
        assert!(settings.contains(&"language") && settings.contains(&"vout_mode"));
    }
}
