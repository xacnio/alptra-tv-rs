//! The guide: written a source at a time, read as now and next or as one channel's schedule.

use std::collections::HashMap;

use anyhow::Result;
use chrono::{DateTime, TimeDelta, Utc};
use rusqlite::{named_params, Connection, Row, Statement, Transaction, TransactionBehavior};

use super::super::models::{IptvNowNext, IptvProgramme};
use super::{from_unix, text, IptvStore};

/// Replaces a source's guide. The old one stays in place until [`GuideWriter::commit`]: a guide that
/// fails half way through leaves the last good one, not half of a new one. Dropped uncommitted, it rolls back.
pub struct GuideWriter<'a> {
    // Statements go before the transaction they belong to.
    insert: Statement<'a>,
    matcher: Statement<'a>,
    transaction: Transaction<'a>,
    source_id: i64,
    count: usize,
}

impl<'a> GuideWriter<'a> {
    fn new(connection: &'a Connection, source_id: i64) -> Result<Self> {
        let transaction = Transaction::new_unchecked(connection, TransactionBehavior::Immediate)?;
        transaction.execute("DELETE FROM programme WHERE source_id = $id", named_params! {"$id": source_id})?;
        let insert = connection.prepare(
            "INSERT OR REPLACE INTO programme (source_id, epg_key, start_utc, stop_utc, title, description)
             VALUES ($source, $key, $start, $stop, $title, $description)",
        )?;
        let matcher = connection.prepare("UPDATE channel SET epg_key = $key WHERE id = $channel")?;
        Ok(Self { insert, matcher, transaction, source_id, count: 0 })
    }

    pub fn count(&self) -> usize {
        self.count
    }

    pub fn add(&mut self, epg_key: &str, programme: &IptvProgramme) -> Result<()> {
        self.insert.execute(named_params! {
            "$source": self.source_id,
            "$key": epg_key,
            "$start": programme.start_utc.timestamp(),
            "$stop": programme.end_utc.timestamp(),
            "$title": programme.title,
            "$description": programme.description,
        })?;
        self.count += 1;
        Ok(())
    }

    pub fn match_channel(&mut self, channel_id: i64, epg_key: &str) -> Result<()> {
        self.matcher.execute(named_params! {"$key": epg_key, "$channel": channel_id})?;
        Ok(())
    }

    pub fn commit(self) -> Result<()> {
        let Self { insert, matcher, transaction, .. } = self;
        drop(insert);
        drop(matcher);
        transaction.commit()?;
        Ok(())
    }
}

impl IptvStore {
    pub fn begin_guide(&self, source_id: i64) -> Result<GuideWriter<'_>> {
        GuideWriter::new(&self.connection, source_id)
    }

    /// What is on now and next, by source and guide key.
    pub fn now_next(&self, moment: DateTime<Utc>) -> Result<HashMap<(i64, String), IptvNowNext>> {
        let mut statement = self.connection.prepare(
            "SELECT source_id, epg_key, start_utc, stop_utc, title, description
             FROM programme
             WHERE start_utc <= $to AND stop_utc > $moment
             ORDER BY source_id, epg_key, start_utc",
        )?;
        let mut rows = statement.query(named_params! {
            "$moment": moment.timestamp(),
            "$to": (moment + TimeDelta::hours(12)).timestamp(),
        })?;
        let mut found: HashMap<(i64, String), IptvNowNext> = HashMap::new();
        while let Some(row) = rows.next()? {
            let key = (row.get::<_, i64>(0)?, text(row, 1)?);
            let programme = programme(row, 2)?;
            let current = found.get(&key);
            if programme.covers(moment) {
                let next = current.and_then(|c| c.next.clone());
                found.insert(key, IptvNowNext { now: Some(programme), next });
            } else if programme.start_utc > moment && current.is_none_or(|c| c.next.is_none()) {
                let now = current.and_then(|c| c.now.clone());
                found.insert(key, IptvNowNext { now, next: Some(programme) });
            }
        }
        Ok(found)
    }

    /// One channel's guide from a moment on, in order.
    pub fn schedule(&self, source_id: i64, epg_key: &str, from: DateTime<Utc>) -> Result<Vec<IptvProgramme>> {
        if epg_key.is_empty() {
            return Ok(Vec::new());
        }
        let mut statement = self.connection.prepare(
            "SELECT start_utc, stop_utc, title, description
             FROM programme
             WHERE source_id = $source AND epg_key = $key AND stop_utc > $from
             ORDER BY start_utc",
        )?;
        let rows = statement
            .query_map(named_params! {"$source": source_id, "$key": epg_key, "$from": from.timestamp()}, |row| {
                programme(row, 0)
            })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Writes a manual channel's guide under `key`, for every manual source that has a channel playing it,
    /// in place of what was there.
    pub(super) fn replace_manual_guide(&self, key: &str, programmes: &[IptvProgramme]) -> Result<usize> {
        let transaction = self.begin()?;
        let sources: Vec<i64> = {
            let mut read = transaction.prepare(
                "SELECT DISTINCT c.source_id FROM channel c JOIN source s ON s.id = c.source_id
                 WHERE c.epg_key = $key AND s.kind = $kind",
            )?;
            let rows = read.query_map(
                named_params! {"$key": key, "$kind": super::super::IptvSourceKind::Manual as i32},
                |row| row.get(0),
            )?;
            rows.collect::<rusqlite::Result<_>>()?
        };

        let mut count = 0;
        for source_id in sources {
            transaction.execute(
                "DELETE FROM programme WHERE source_id = $source AND epg_key = $key",
                named_params! {"$source": source_id, "$key": key},
            )?;
            let mut insert = transaction.prepare(
                "INSERT OR REPLACE INTO programme (source_id, epg_key, start_utc, stop_utc, title, description)
                 VALUES ($source, $key, $start, $stop, $title, $description)",
            )?;
            for programme in programmes {
                insert.execute(named_params! {
                    "$source": source_id,
                    "$key": key,
                    "$start": programme.start_utc.timestamp(),
                    "$stop": programme.end_utc.timestamp(),
                    "$title": programme.title,
                    "$description": programme.description,
                })?;
                count += 1;
            }
        }
        transaction.commit()?;
        Ok(count)
    }
}

fn programme(row: &Row, at: usize) -> rusqlite::Result<IptvProgramme> {
    Ok(IptvProgramme {
        start_utc: from_unix(row.get(at)?),
        end_utc: from_unix(row.get(at + 1)?),
        title: text(row, at + 2)?,
        description: text(row, at + 3)?,
    })
}
