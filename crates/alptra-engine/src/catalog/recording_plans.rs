//! The native recording plans (`recording_plan`), read and written its way so both programs keep them.
//! One tuner: plans whose padded windows overlap conflict. A plan is cancelled by marking it done before it starts.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use anyhow::Result;
use chrono::{DateTime, Duration, NaiveDateTime, Utc};
use rusqlite::{params, Connection, OptionalExtension, Row};

use super::db::{self, int, text};
use super::models::{Channel, EpgEntry};
use super::reader::{setting_int, setting_text};
use super::recording_names as names;
pub use super::recording_names::RecordingFolders;

/// A plan's state as the native application writes it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PlanState {
    Waiting = 0,
    Running = 1,
    Done = 2,
    Failed = 3,
}

impl PlanState {
    /// Values the native application never writes count as done: history, not runnable.
    pub fn from_i32(value: i32) -> Self {
        match value {
            0 => Self::Waiting,
            1 => Self::Running,
            3 => Self::Failed,
            _ => Self::Done,
        }
    }
}

/// One row of `recording_plan`. Start and end are the padded window actually
/// recorded; the event start names the programme, and is what the guide looks a plan up by.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RecordingPlan {
    pub id: i64,
    pub service_id: u16,
    pub satellite_id: i32,
    pub transponder: i32,
    pub channel_number: i32,
    pub event_start_utc: DateTime<Utc>,
    pub start_utc: DateTime<Utc>,
    pub end_utc: DateTime<Utc>,
    pub channel_name: String,
    pub title: String,
    pub state: PlanState,
    pub file_path: String,
}

impl RecordingPlan {
    /// Size on disk now, or None when the file is not there.
    pub fn file_bytes(&self) -> Option<u64> {
        if self.file_path.is_empty() {
            return None;
        }
        std::fs::metadata(&self.file_path).ok().filter(|m| m.is_file()).map(|m| m.len())
    }
}

const COLUMNS: &str = "id, service_id, satellite, transponder, channel_number, event_start_utc, \
    start_utc, end_utc, CAST(channel_name AS BLOB), CAST(title AS BLOB), state, CAST(file_path AS BLOB)";

pub struct RecordingPlans {
    connection: Connection,
    database: PathBuf,
}

impl RecordingPlans {
    pub fn open(path: Option<&Path>) -> Result<Self> {
        let database = path.map(Path::to_path_buf).unwrap_or_else(db::default_path);
        let connection = db::open(Some(&database), true)?;
        // The native statements, so a database either program made first suits both.
        connection.execute_batch(
            "CREATE TABLE IF NOT EXISTS recording_plan (
              id INTEGER PRIMARY KEY AUTOINCREMENT,
              service_id INTEGER NOT NULL, satellite INTEGER NOT NULL,
              transponder INTEGER NOT NULL, channel_number INTEGER NOT NULL,
              event_start_utc INTEGER NOT NULL DEFAULT 0,
              start_utc INTEGER NOT NULL, end_utc INTEGER NOT NULL,
              channel_name TEXT NOT NULL, title TEXT NOT NULL DEFAULT '',
              state INTEGER NOT NULL DEFAULT 0,
              file_path TEXT NOT NULL DEFAULT '');
             CREATE INDEX IF NOT EXISTS recording_plan_due ON recording_plan(state,start_utc);",
        )?;
        // Older tables lack the column; this fails once it exists, as in the native app.
        let _ = connection.execute("ALTER TABLE recording_plan ADD COLUMN file_path TEXT NOT NULL DEFAULT ''", []);
        Ok(Self { connection, database })
    }

    // --- settings the native application keeps for recording ---

    pub fn pre_minutes(&self) -> i32 {
        setting_int(&self.connection, "recording_pre_minutes", 2).clamp(0, 120)
    }

    pub fn post_minutes(&self) -> i32 {
        setting_int(&self.connection, "recording_post_minutes", 5).clamp(0, 120)
    }

    /// The chosen folder, or the one beside the database.
    pub fn directory(&self) -> PathBuf {
        match self.text_setting(names::DIRECTORY_KEY) {
            folder if !folder.is_empty() => PathBuf::from(folder),
            _ => default_directory(Some(&self.database)),
        }
    }

    /// This application's own: how a recording's file is named. The native one always uses its own.
    pub fn name_format(&self) -> String {
        match self.text_setting(names::FORMAT_KEY) {
            format if !format.is_empty() => format,
            _ => names::DEFAULT_FORMAT.to_owned(),
        }
    }

    /// This application's own: the folders under the recordings folder a file goes in.
    pub fn folders(&self) -> RecordingFolders {
        RecordingFolders::from_i32(setting_int(&self.connection, names::FOLDERS_KEY, 0).clamp(0, 3))
    }

    /// The file a recording starting now is written to.
    pub fn path_for(&self, channel: &str, number: i32, title: &str, local_start: NaiveDateTime) -> PathBuf {
        names::build(&self.directory(), self.folders(), &self.name_format(), channel, number, title, local_start)
    }

    /// A plan's file, by the chosen folder, folders under it and name.
    pub fn file_path(&self, plan: &RecordingPlan, local_start: NaiveDateTime) -> PathBuf {
        self.path_for(&plan.channel_name, plan.channel_number, &plan.title, local_start)
    }

    // --- plans ---

    /// A programme, padded by the given minutes either side.
    pub fn schedule(&self, channel: &Channel, programme: &EpgEntry, pre_minutes: i32, post_minutes: i32) -> Result<i64> {
        let start = programme.start_utc - Duration::minutes(pre_minutes.into());
        let end = programme.end_utc() + Duration::minutes(post_minutes.into());
        self.insert_plan(channel, programme.start_utc, start, end, &programme.title)
    }

    /// A window chosen by hand rather than from the guide: recorded exactly as given.
    /// Its start stands for the programme's, which the guide and a cancel look a plan up by.
    pub fn schedule_window(
        &self,
        channel: &Channel,
        start_utc: DateTime<Utc>,
        end_utc: DateTime<Utc>,
        title: &str,
    ) -> Result<i64> {
        self.insert_plan(channel, start_utc, start_utc, end_utc, title)
    }

    fn insert_plan(
        &self,
        channel: &Channel,
        event: DateTime<Utc>,
        start: DateTime<Utc>,
        end: DateTime<Utc>,
        title: &str,
    ) -> Result<i64> {
        self.connection.execute(
            "INSERT INTO recording_plan(service_id, satellite, transponder, channel_number,
                event_start_utc, start_utc, end_utc, channel_name, title, state)
             VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, 0)",
            params![
                channel.service_id as i32,
                channel.satellite_id,
                channel.transponder.position,
                channel.number,
                event.timestamp(),
                start.timestamp(),
                end.timestamp(),
                channel.name,
                title
            ],
        )?;
        Ok(self.connection.last_insert_rowid())
    }

    /// What already holds the padded window (by title, or channel), or None. Half-open overlap against active
    /// plans, the running one included; the plan being made is not its own conflict.
    pub fn conflict(
        &self,
        start: DateTime<Utc>,
        end: DateTime<Utc>,
        except_service: u16,
        except_event_start: DateTime<Utc>,
    ) -> Result<Option<String>> {
        if end <= start {
            return Ok(None);
        }
        Ok(self
            .connection
            .query_row(
                "SELECT CAST(channel_name AS BLOB), CAST(title AS BLOB) FROM recording_plan
                 WHERE state < 2 AND start_utc < ?1 AND end_utc > ?2
                   AND NOT (service_id = ?3 AND event_start_utc = ?4)
                 ORDER BY start_utc LIMIT 1",
                params![end.timestamp(), start.timestamp(), except_service as i32, except_event_start.timestamp()],
                |r| {
                    let title = text(r, 1)?;
                    if title.is_empty() { text(r, 0) } else { Ok(title) }
                },
            )
            .optional()?)
    }

    /// A programme's plan, if it has one neither cancelled nor finished; running first.
    pub fn state_of(&self, service_id: u16, event_start: DateTime<Utc>) -> Result<Option<PlanState>> {
        Ok(self
            .connection
            .query_row(
                "SELECT state FROM recording_plan
                 WHERE service_id = ?1 AND event_start_utc = ?2 AND state < 2
                 ORDER BY state DESC LIMIT 1",
                params![service_id as i32, event_start.timestamp()],
                |r| int(r, 0),
            )
            .optional()?
            .map(PlanState::from_i32))
    }

    /// The programme starts, in Unix seconds, that a channel has plans for.
    pub fn scheduled_events(&self, service_id: u16) -> Result<HashSet<i64>> {
        Ok(self
            .connection
            .prepare("SELECT event_start_utc FROM recording_plan WHERE service_id = ?1 AND state < 2")?
            .query_map([service_id as i32], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?)
    }

    /// Cancels a programme's waiting plan; one already running is not touched.
    pub fn cancel(&self, service_id: u16, event_start: DateTime<Utc>) -> Result<bool> {
        Ok(self.connection.execute(
            "UPDATE recording_plan SET state = 2 WHERE service_id = ?1 AND event_start_utc = ?2 AND state = 0",
            params![service_id as i32, event_start.timestamp()],
        )? > 0)
    }

    pub fn cancel_id(&self, id: i64) -> Result<bool> {
        Ok(self.connection.execute("UPDATE recording_plan SET state = 2 WHERE id = ?1 AND state = 0", [id])? > 0)
    }

    /// The first waiting plan whose padded start is not after the given moment.
    pub fn load_due(&self, before: DateTime<Utc>) -> Result<Option<RecordingPlan>> {
        Ok(self
            .connection
            .query_row(
                &format!(
                    "SELECT {COLUMNS} FROM recording_plan WHERE state = 0 AND start_utc <= ?1 ORDER BY start_utc, id LIMIT 1"
                ),
                [before.timestamp()],
                plan_row,
            )
            .optional()?)
    }

    pub fn set_state(&self, id: i64, state: PlanState) -> Result<()> {
        self.connection.execute("UPDATE recording_plan SET state = ?1 WHERE id = ?2", params![state as i32, id])?;
        Ok(())
    }

    /// Kept with the plan, so a finished recording can still be found and opened.
    pub fn set_file(&self, id: i64, path: &str) -> Result<()> {
        self.connection.execute("UPDATE recording_plan SET file_path = ?1 WHERE id = ?2", params![path, id])?;
        Ok(())
    }

    /// Plans still running at start-up were cut short: they become failed history, as natively.
    pub fn fail_running(&self) -> Result<usize> {
        Ok(self.connection.execute("UPDATE recording_plan SET state = 3 WHERE state = 1", [])?)
    }

    /// Plans neither cancelled nor finished, soonest first.
    pub fn plans(&self) -> Result<Vec<RecordingPlan>> {
        self.query(&format!("SELECT {COLUMNS} FROM recording_plan WHERE state < 2 ORDER BY start_utc, id"), params![])
    }

    /// What has run, newest first: finished and failed alike.
    pub fn history(&self, limit: i32) -> Result<Vec<RecordingPlan>> {
        self.query(
            &format!(
                "SELECT {COLUMNS} FROM recording_plan WHERE state >= 2 AND file_path <> '' OR state = 3 \
                 ORDER BY start_utc DESC, id DESC LIMIT ?1"
            ),
            [limit],
        )
    }

    /// Forgets a recording that has run; the file is the caller's to delete.
    pub fn delete(&self, id: i64) -> Result<bool> {
        Ok(self.connection.execute("DELETE FROM recording_plan WHERE id = ?1 AND state >= 2", [id])? > 0)
    }

    /// A recording made by hand has no plan, so its row is written when it ends,
    /// where its real times are known, as the native one does.
    pub fn add_history(
        &self,
        channel: &Channel,
        start: DateTime<Utc>,
        end: DateTime<Utc>,
        title: &str,
        state: PlanState,
        path: &str,
    ) -> Result<()> {
        self.connection.execute(
            "INSERT INTO recording_plan(service_id, satellite, transponder, channel_number,
                event_start_utc, start_utc, end_utc, channel_name, title, state, file_path)
             VALUES(?1, ?2, ?3, ?4, ?5, ?5, ?6, ?7, ?8, ?9, ?10)",
            params![
                channel.service_id as i32,
                channel.satellite_id,
                channel.transponder.position,
                channel.number,
                start.timestamp(),
                end.timestamp(),
                channel.name,
                title,
                state as i32,
                path
            ],
        )?;
        Ok(())
    }

    fn query(&self, sql: &str, parameters: impl rusqlite::Params) -> Result<Vec<RecordingPlan>> {
        Ok(self.connection.prepare(sql)?.query_map(parameters, plan_row)?.collect::<rusqlite::Result<_>>()?)
    }

    fn text_setting(&self, key: &str) -> String {
        setting_text(&self.connection, key).map(|v| v.trim().to_owned()).unwrap_or_default()
    }
}

/// Where recordings go when no folder is chosen: beside the database, as natively.
pub fn default_directory(database_path: Option<&Path>) -> PathBuf {
    let database = database_path.map(Path::to_path_buf).unwrap_or_else(db::default_path);
    database.parent().unwrap_or(Path::new(".")).join("recordings")
}

fn seconds(row: &Row, index: usize) -> rusqlite::Result<DateTime<Utc>> {
    Ok(DateTime::from_timestamp(row.get(index)?, 0).unwrap_or_default())
}

/// Native rows mix UTF-8 and Latin-5, so text is read as bytes and decoded like the rest.
fn plan_row(r: &Row) -> rusqlite::Result<RecordingPlan> {
    Ok(RecordingPlan {
        id: r.get(0)?,
        service_id: int(r, 1)? as u16,
        satellite_id: int(r, 2)?,
        transponder: int(r, 3)?,
        channel_number: int(r, 4)?,
        event_start_utc: seconds(r, 5)?,
        start_utc: seconds(r, 6)?,
        end_utc: seconds(r, 7)?,
        channel_name: text(r, 8)?,
        title: text(r, 9)?,
        state: PlanState::from_i32(int(r, 10)?),
        file_path: text(r, 11)?,
    })
}

#[cfg(test)]
mod tests {
    use chrono::{NaiveDate, TimeZone};

    use super::super::models::Transponder;
    use super::*;

    fn plans() -> (tempfile::TempDir, RecordingPlans) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("dtv.db");
        Connection::open(&path).unwrap().execute_batch(super::super::setup::SCHEMA).unwrap();
        let plans = RecordingPlans::open(Some(&path)).unwrap();
        (dir, plans)
    }

    fn channel(service_id: u16, name: &str) -> Channel {
        Channel {
            number: 7,
            position: 0,
            satellite_id: 1,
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
            name: name.to_owned(),
            transponder: Transponder {
                satellite_id: 1,
                position: 3,
                frequency_mhz: 11000,
                symbol_rate_ksps: 30000,
                polarisation: 'H',
            },
        }
    }

    fn at(hour: u32, minute: u32) -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 12, 10, hour, minute, 0).unwrap()
    }

    #[test]
    fn schedules_conflicts_and_cancels() {
        let (_dir, plans) = plans();
        let news = channel(100, "Haber");
        let programme = EpgEntry {
            service_id: 100,
            start_utc: at(20, 0),
            duration: Duration::minutes(60),
            title: "Akşam".into(),
            description: String::new(),
        };
        let id = plans.schedule(&news, &programme, 2, 5).unwrap();
        let plan = &plans.plans().unwrap()[0];
        assert_eq!(plan.id, id);
        assert_eq!((plan.start_utc, plan.end_utc, plan.event_start_utc), (at(19, 58), at(21, 5), at(20, 0)));
        assert_eq!((plan.transponder, plan.channel_number, plan.title.as_str()), (3, 7, "Akşam"));

        // Half-open overlap; the plan itself is not its own conflict.
        assert_eq!(plans.conflict(at(21, 0), at(22, 0), 200, at(21, 0)).unwrap().as_deref(), Some("Akşam"));
        assert_eq!(plans.conflict(at(21, 5), at(22, 0), 200, at(21, 5)).unwrap(), None);
        assert_eq!(plans.conflict(at(20, 0), at(21, 0), 100, at(20, 0)).unwrap(), None);
        assert_eq!(plans.conflict(at(22, 0), at(21, 0), 200, at(22, 0)).unwrap(), None);

        let window = plans.schedule_window(&channel(200, "Spor"), at(22, 0), at(23, 0), "").unwrap();
        assert_eq!(plans.conflict(at(22, 30), at(23, 30), 1, at(0, 0)).unwrap().as_deref(), Some("Spor"));

        assert_eq!(plans.state_of(100, at(20, 0)).unwrap(), Some(PlanState::Waiting));
        assert!(plans.scheduled_events(100).unwrap().contains(&at(20, 0).timestamp()));
        assert_eq!(plans.load_due(at(19, 57)).unwrap(), None);
        assert_eq!(plans.load_due(at(19, 58)).unwrap().unwrap().id, id);

        plans.set_state(id, PlanState::Running).unwrap();
        assert!(!plans.cancel(100, at(20, 0)).unwrap(), "a running plan is not cancelled");
        assert_eq!(plans.state_of(100, at(20, 0)).unwrap(), Some(PlanState::Running));
        assert!(plans.cancel_id(window).unwrap());
        assert_eq!(plans.plans().unwrap().len(), 1);

        assert_eq!(plans.fail_running().unwrap(), 1);
        assert_eq!(plans.state_of(100, at(20, 0)).unwrap(), None);
    }

    #[test]
    fn history_and_files() {
        let (dir, plans) = plans();
        let news = channel(100, "Haber");
        let path = dir.path().join("a.ts");
        std::fs::write(&path, b"1234").unwrap();
        plans.add_history(&news, at(10, 0), at(11, 0), "Sabah", PlanState::Done, path.to_str().unwrap()).unwrap();
        let cancelled = plans.schedule_window(&news, at(12, 0), at(13, 0), "Öğle").unwrap();
        plans.cancel_id(cancelled).unwrap();
        let failed = plans.schedule_window(&news, at(14, 0), at(15, 0), "").unwrap();
        plans.set_state(failed, PlanState::Failed).unwrap();

        // A cancelled plan never ran and has no file: not history.
        let history = plans.history(10).unwrap();
        assert_eq!(history.iter().map(|p| p.id).collect::<Vec<_>>(), vec![failed, 1]);
        assert_eq!(history[1].file_bytes(), Some(4));
        assert_eq!(history[0].file_bytes(), None);
        assert_eq!(plans.history(1).unwrap().len(), 1);

        plans.set_file(failed, "x.ts").unwrap();
        assert_eq!(plans.history(10).unwrap()[0].file_path, "x.ts");
        assert!(plans.delete(failed).unwrap());
        let waiting = plans.schedule_window(&news, at(16, 0), at(17, 0), "").unwrap();
        assert!(!plans.delete(waiting).unwrap(), "only what has run is forgotten");
    }

    #[test]
    fn reads_latin5_text() {
        let (_dir, plans) = plans();
        plans
            .connection
            .execute(
                "INSERT INTO recording_plan(service_id, satellite, transponder, channel_number, start_utc, end_utc, channel_name, title)
                 VALUES(1, 1, 1, 1, 0, 60, CAST(X'DE6F6B' AS TEXT), '')",
                [],
            )
            .unwrap();
        assert_eq!(plans.plans().unwrap()[0].channel_name, "Şok");
    }

    #[test]
    fn names_files() {
        let (dir, plans) = plans();
        assert_eq!(plans.directory(), dir.path().join("recordings"));
        assert_eq!((plans.pre_minutes(), plans.post_minutes()), (2, 5));
        let start = NaiveDate::from_ymd_opt(2026, 3, 4).unwrap().and_hms_opt(5, 6, 7).unwrap();
        assert_eq!(
            plans.path_for("Kanal: D", 3, "Haber?", start),
            dir.path().join("recordings").join("20260304-0506-003-Haber_.ts")
        );

        for (key, value) in [
            ("recording_directory", " D:/Rec "),
            ("recording_subfolders", "3"),
            ("recording_name_format", "{channel} {d MMM yy} {H.mm.ss} {title} {Q}"),
            ("recording_post_minutes", "500"),
        ] {
            plans.connection.execute("INSERT INTO setting(key, value) VALUES(?1, ?2)", [key, value]).unwrap();
        }
        assert_eq!(plans.folders(), RecordingFolders::ChannelThenDate);
        assert_eq!(plans.post_minutes(), 120);
        assert_eq!(
            plans.path_for("Kanal: D", 3, "", start),
            Path::new("D:/Rec").join("Kanal_ D").join("2026-03-04").join("Kanal_ D 4 Mar 26 5.06.07 Kanal_ D {Q}.ts")
        );
        assert_eq!(names::safe(" . "), "kayit");
        assert_eq!(names::safe("a. "), "a");
    }
}
