//! Writes what the receiver reads off the carrier into the native application's
//! guide, `epg_event`, so the channel list and guide have it at the next start too.

use std::path::Path;

use anyhow::Result;
use chrono::{DateTime, Duration, Utc};
use rusqlite::{params, Connection};

use super::db;

/// One programme as the receiver reads it off the carrier.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EpgRecord {
    pub service_id: u16,
    pub event_id: u16,
    pub start_utc: DateTime<Utc>,
    pub duration: Duration,
    pub title: String,
    pub description: String,
}

/// How long a finished programme is kept, as the native application keeps it.
const KEEP_HOURS: i64 = 6;

pub struct EpgStore {
    connection: Connection,
}

impl EpgStore {
    /// Opens the database and drops programmes that ended more than six hours ago.
    pub fn open(path: Option<&Path>) -> Result<Self> {
        let store = Self { connection: db::open(path, true)? };
        store.forget(Utc::now() - Duration::hours(KEEP_HOURS))?;
        Ok(store)
    }

    /// Adds programmes, replacing a stored one with the same service and start (the table key) or one it overlaps.
    /// Entries with no title or no length are skipped, as natively.
    pub fn save(&mut self, programmes: &[EpgRecord]) -> Result<usize> {
        if programmes.is_empty() {
            return Ok(0);
        }
        let transaction = self.connection.transaction()?;
        let mut written = 0;
        {
            let mut overlapped = transaction.prepare(
                "DELETE FROM epg_event
                 WHERE service_id = ?1 AND start_utc <> ?2 AND start_utc < ?3 AND start_utc + duration > ?2",
            )?;
            let mut insert = transaction.prepare(
                "INSERT INTO epg_event (service_id, start_utc, duration, event_id, title, text)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)
                 ON CONFLICT(service_id, start_utc) DO UPDATE SET
                     duration = excluded.duration,
                     event_id = excluded.event_id,
                     title = excluded.title,
                     text = excluded.text",
            )?;
            for programme in programmes {
                if programme.title.is_empty() || programme.duration <= Duration::zero() {
                    continue;
                }
                let start = programme.start_utc.timestamp();
                overlapped.execute(params![
                    programme.service_id as i32,
                    start,
                    start + programme.duration.num_seconds()
                ])?;
                written += insert.execute(params![
                    programme.service_id as i32,
                    programme.start_utc.timestamp(),
                    programme.duration.num_seconds(),
                    programme.event_id as i32,
                    programme.title,
                    programme.description
                ])?;
            }
        }
        transaction.commit()?;
        Ok(written)
    }

    /// Drops programmes that ended before `before`.
    fn forget(&self, before: DateTime<Utc>) -> rusqlite::Result<usize> {
        self.connection.execute("DELETE FROM epg_event WHERE start_utc + duration < ?1", [before.timestamp()])
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::catalog::setup::SCHEMA;

    fn record(service_id: u16, start: DateTime<Utc>, minutes: i64, title: &str) -> EpgRecord {
        EpgRecord {
            service_id,
            event_id: 7,
            start_utc: start,
            duration: Duration::minutes(minutes),
            title: title.into(),
            description: "Ç".into(),
        }
    }

    #[test]
    fn saves_upserts_and_prunes() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("dtv.db");
        let c = Connection::open(&path).unwrap();
        c.execute_batch(SCHEMA).unwrap();
        let now = Utc::now();
        // Ended seven hours ago: dropped on open. Ended five hours ago: kept.
        let old = now - Duration::hours(8);
        let recent = now - Duration::hours(6);
        c.execute(
            "INSERT INTO epg_event (service_id, start_utc, duration, title) VALUES (1, ?1, 3600, 'old')",
            [old.timestamp()],
        )
        .unwrap();
        c.execute(
            "INSERT INTO epg_event (service_id, start_utc, duration, title) VALUES (2, ?1, 3600, 'recent')",
            [recent.timestamp()],
        )
        .unwrap();

        let mut store = EpgStore::open(Some(&path)).unwrap();
        let titles = |c: &Connection| -> Vec<String> {
            c.prepare("SELECT title FROM epg_event ORDER BY service_id, start_utc")
                .unwrap()
                .query_map([], |r| r.get(0))
                .unwrap()
                .map(|r| r.unwrap())
                .collect()
        };
        assert_eq!(titles(&c), vec!["recent"]);

        assert_eq!(store.save(&[]).unwrap(), 0);
        let written = store
            .save(&[record(3, now, 30, "A"), record(3, now, 45, "A2"), record(3, now, 0, "B"), record(4, now, 10, "")])
            .unwrap();
        assert_eq!(written, 2);
        assert_eq!(titles(&c), vec!["recent", "A2"]);
        let (duration, text): (i64, String) = c
            .query_row("SELECT duration, text FROM epg_event WHERE service_id = 3", [], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap();
        assert_eq!((duration, text.as_str()), (45 * 60, "Ç"));
    }

    #[test]
    fn a_programme_drops_the_ones_it_overlaps() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("dtv.db");
        Connection::open(&path).unwrap().execute_batch(SCHEMA).unwrap();
        let mut store = EpgStore::open(Some(&path)).unwrap();
        let at = Utc::now() + Duration::hours(1);
        let minutes = |m: i64| at + Duration::minutes(m);
        store.save(&[record(5, minutes(0), 60, "Film"), record(5, minutes(60), 30, "News"), record(6, minutes(0), 60, "Other")]).unwrap();
        // Moved two minutes on, and a block over the next one: both replace what they cover.
        store.save(&[record(5, minutes(2), 58, "Film moved")]).unwrap();
        store.save(&[record(5, minutes(55), 40, "Late block")]).unwrap();
        let rows: Vec<(u16, String)> = store
            .connection
            .prepare("SELECT service_id, title FROM epg_event ORDER BY service_id, start_utc")
            .unwrap()
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap()
            .map(|r| r.unwrap())
            .collect();
        assert_eq!(rows, vec![(5, "Late block".to_owned()), (6, "Other".to_owned())]);
    }
}
