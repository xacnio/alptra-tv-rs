//! Sync without the network: local changes found by comparing the databases with `last`,
//! merged with `last` and every other device's file, and what won written back into the databases: the internet
//! channels' one, and the catalogue at `catalog_path` (none where there is none).

use std::path::Path;

use anyhow::Result;
use serde_json::Value;

use super::dish_sync_adapter;
use super::iptv_sync_adapter::{self, SyncApplied};
use super::sync_format::{self, canonical_object, AppVersion, Records, SyncRecord};
use crate::iptv::store::IptvStore;

/// A sync's result: the merged state to write and keep as `last`, and what it changed here.
#[derive(Clone, Debug)]
pub struct SyncOutcome {
    pub merged: Records,
    pub applied: SyncApplied,
    pub local_changes: usize,
}

/// Kinds applied only since a version. Older versions carried other devices' records of the kind in `last` without
/// applying them, so the first sync after upgrading must take the remote value instead of sending the stale local
/// one out as a newer change.
const KINDS_SINCE: [(&str, AppVersion); 1] = [("ytchan", AppVersion::new(1, 5, 12))];

/// Whether a key's kind was only carried, never applied, by the version that wrote `last`.
pub fn carried_unapplied(key: &str, last_written_by: Option<&AppVersion>) -> bool {
    let kind = key.split_once('/').map_or(key, |(kind, _)| kind);
    let Some(written_by) = last_written_by else {
        return false;
    };
    KINDS_SINCE.iter().any(|(name, since)| *name == kind && written_by < since)
}

/// `last_written_by` is the app version that wrote `last`; none for this one (or none at all).
pub fn run(
    store: &IptvStore,
    catalog_path: Option<&Path>,
    last: &Records,
    remotes: &[Records],
    device_id: &str,
    now_ms: i64,
    last_written_by: Option<&AppVersion>,
) -> Result<SyncOutcome> {
    let mut now = iptv_sync_adapter::snapshot(store, catalog_path, last)?;

    // A value is laid over the one last synced rather than replacing it, so fields another device wrote that this
    // one does not know survive.
    for (key, value) in now.iter_mut() {
        if let Some(held) = last.get(key).and_then(|held| held.value.as_ref()) {
            let mut laid = held.clone();
            for (name, field) in value.iter() {
                laid.insert(name.clone(), field.clone());
            }
            *value = laid;
        }
    }

    // Clocks: a local change is stamped after everything this device has seen, in last and in every
    // file read, so a clock that is behind still wins with a change made after the others', and a record stamped
    // by a clock far ahead is overtaken by the next change.
    let change_ms = change_clock(now_ms, std::iter::once(last).chain(remotes));

    let mut changes = Records::new();
    for (key, value) in &now {
        let held = last.get(key).filter(|held| !held.deleted());
        if held.is_some_and(|held| canonical_object(held.value.as_ref()) == canonical_object(Some(value))) {
            continue;
        }

        // Another device's record an older version only carried: this computer's value was never synced, so it is
        // no change; theirs is applied below.
        if held.is_some() && carried_unapplied(key, last_written_by) {
            continue;
        }

        changes.insert(
            key.clone(),
            SyncRecord::new(key.clone(), change_time(key, value, change_ms), device_id, Some(value.clone())),
        );
    }

    for (key, held) in last {
        // The satellite list is never deleted by a device not having one: the others keep theirs.
        if !held.deleted() && !now.contains_key(key) && key != dish_sync_adapter::KEY {
            changes.insert(key.clone(), SyncRecord::new(key.clone(), change_ms, device_id, None));
        }
    }

    // The local changes first: on a full tie with last, the change stands.
    let merged = sync_format::merge(std::iter::once(&changes).chain(std::iter::once(last)).chain(remotes));
    let applied = iptv_sync_adapter::apply(store, catalog_path, &merged, &now)?;
    Ok(SyncOutcome { merged, applied, local_changes: changes.len() })
}

/// `max(device now, greatest t seen + 1)`: the time a local change is stamped with.
pub fn change_clock<'a>(now_ms: i64, seen: impl IntoIterator<Item = &'a Records>) -> i64 {
    let greatest = seen.into_iter().flat_map(|set| set.values()).map(|record| record.time).max();
    match greatest {
        None => now_ms,
        Some(greatest) => now_ms.max(greatest.wrapping_add(1)),
    }
}

/// A change's time is the sync's (after the clock rule above), but a VOD record's is its own "updated": an older
/// place never overwrites a newer one.
fn change_time(key: &str, value: &serde_json::Map<String, Value>, now_ms: i64) -> i64 {
    if !key.starts_with("vod/") {
        return now_ms;
    }
    match value.get("updated").and_then(Value::as_f64) {
        Some(ms) if ms > 0.0 => ms as i64,
        _ => now_ms,
    }
}
