//! What sync needs to hear of the catalogue: a setting written, or the channel list changed.
//! Raised on whichever thread made the change; sync finds what changed by comparing.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use rusqlite::Connection;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CatalogChange {
    SettingWritten(String),
    ChannelListChanged,
}

type Listener = Arc<dyn Fn(&CatalogChange) + Send + Sync>;

static LISTENERS: Mutex<Vec<(u64, Listener)>> = Mutex::new(Vec::new());
static NEXT: AtomicU64 = AtomicU64::new(1);

pub struct ListenerGuard(u64);

impl Drop for ListenerGuard {
    fn drop(&mut self) {
        if let Ok(mut listeners) = LISTENERS.lock() {
            listeners.retain(|(id, _)| *id != self.0);
        }
    }
}

pub fn listen(listener: impl Fn(&CatalogChange) + Send + Sync + 'static) -> ListenerGuard {
    let id = NEXT.fetch_add(1, Ordering::Relaxed);
    LISTENERS.lock().unwrap_or_else(|e| e.into_inner()).push((id, Arc::new(listener)));
    ListenerGuard(id)
}

fn raise(change: CatalogChange) {
    let listeners: Vec<Listener> =
        LISTENERS.lock().map(|l| l.iter().map(|(_, f)| f.clone()).collect()).unwrap_or_default();
    for listener in listeners {
        listener(&change);
    }
}

pub(crate) fn setting_written(key: &str) {
    raise(CatalogChange::SettingWritten(key.to_owned()));
}

/// As a writer closes: rows changed beyond the settings it wrote are the list's.
pub(crate) fn closing(connection: &Connection, setting_rows: i64) {
    if super::db::total_changes(connection) > setting_rows {
        raise(CatalogChange::ChannelListChanged);
    }
}
