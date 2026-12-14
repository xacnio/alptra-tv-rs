//! What sync hears of the store: a change to anything synced, or a setting written.
//! Global, since every part of the program opens a store of its own; raised on the writer's thread.

use std::cell::Cell;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

type SyncedListener = Arc<dyn Fn() + Send + Sync>;
type SettingListener = Arc<dyn Fn(&str) + Send + Sync>;

static SYNCED: Mutex<Vec<(u64, SyncedListener)>> = Mutex::new(Vec::new());
static SETTING: Mutex<Vec<(u64, SettingListener)>> = Mutex::new(Vec::new());
static NEXT: AtomicU64 = AtomicU64::new(1);

thread_local! {
    static QUIET: Cell<bool> = const { Cell::new(false) };
}

/// Stops listening when dropped.
pub struct StoreListenerGuard(u64);

impl Drop for StoreListenerGuard {
    fn drop(&mut self) {
        if let Ok(mut listeners) = SYNCED.lock() {
            listeners.retain(|(id, _)| *id != self.0);
        }
        if let Ok(mut listeners) = SETTING.lock() {
            listeners.retain(|(id, _)| *id != self.0);
        }
    }
}

/// After a change to sources, favourites, hidden groups and channels, names, profiles or progress.
pub fn on_synced_data_changed(listener: impl Fn() + Send + Sync + 'static) -> StoreListenerGuard {
    let id = NEXT.fetch_add(1, Ordering::Relaxed);
    SYNCED.lock().unwrap_or_else(|e| e.into_inner()).push((id, Arc::new(listener)));
    StoreListenerGuard(id)
}

/// After a setting was written, with its key, so sync can tell the ones it carries.
pub fn on_setting_written(listener: impl Fn(&str) + Send + Sync + 'static) -> StoreListenerGuard {
    let id = NEXT.fetch_add(1, Ordering::Relaxed);
    SETTING.lock().unwrap_or_else(|e| e.into_inner()).push((id, Arc::new(listener)));
    StoreListenerGuard(id)
}

/// Set by sync on its own thread while it writes what it received, so that is not taken for the user's change.
pub fn set_quiet_synced_changes(quiet: bool) {
    QUIET.with(|cell| cell.set(quiet));
}

pub fn quiet_synced_changes() -> bool {
    QUIET.with(Cell::get)
}

pub(super) fn synced_change() {
    if quiet_synced_changes() {
        return;
    }
    let listeners: Vec<SyncedListener> =
        SYNCED.lock().map(|l| l.iter().map(|(_, f)| f.clone()).collect()).unwrap_or_default();
    for listener in listeners {
        listener();
    }
}

pub(super) fn setting_written(key: &str) {
    if quiet_synced_changes() {
        return;
    }
    let listeners: Vec<SettingListener> =
        SETTING.lock().map(|l| l.iter().map(|(_, f)| f.clone()).collect()).unwrap_or_default();
    for listener in listeners {
        listener(key);
    }
}
