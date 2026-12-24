//! Sync: one file of this computer's own in the user's Drive, every other device's read and merged,
//! ours written only when its records changed. Scheduling: it always runs off the window's
//! thread, and failures go to the status, never to the caller.

use std::fmt;
use std::fs;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, TryLockError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use anyhow::Result;
use chrono::{DateTime, Utc};

use super::drive_client::{self, DriveClient, DriveError};
use super::google_oauth::{self, random_bytes, GoogleOAuth, SyncAuthError, SyncTokenVault};
use super::iptv_sync_adapter::SyncApplied;
use super::settings_sync_adapter;
use super::sync_engine::{self, SyncOutcome};
use super::sync_format::{self, hex, AppVersion, Records, SyncDevice};
use super::sync_round::{self, SyncDrive, SyncRoundResult, SyncState};
use crate::catalog::changes::{self, CatalogChange, ListenerGuard};
use crate::catalog::db as catalog_db;
use crate::iptv::refresher::{self, Cancelled};
use crate::iptv::store::{self, IptvStore, StoreListenerGuard};
use crate::iptv::youtube_channels;

/// How long after a change the sync waits for quiet, so a burst of them goes as one.
pub const CHANGE_DELAY: Duration = Duration::from_secs(10);

/// How long after a film or an episode was stopped, paused, finished or closed.
pub const VOD_DELAY: Duration = Duration::from_secs(3);

/// Coming to the front syncs when the last sync is older than this.
pub const FOREGROUND_STALE: Duration = Duration::from_secs(60);

/// Idle polling in the front.
pub const INTERVAL: Duration = Duration::from_secs(2 * 60);

/// Idle polling in the front while another device's file changed in the last `BUSY_WINDOW`.
pub const BUSY_INTERVAL: Duration = Duration::from_secs(60);

pub const BUSY_WINDOW: Duration = Duration::from_secs(10 * 60);

/// Idle polling in the front after `QUIET_AFTER` with no change anywhere; also in the tray or minimised.
pub const QUIET_INTERVAL: Duration = Duration::from_secs(5 * 60);

pub const QUIET_AFTER: Duration = Duration::from_secs(60 * 60);

/// After a failure the next try waits 1, 2, 4 ... minutes, up to this.
pub const MAX_BACKOFF: Duration = Duration::from_secs(15 * 60);

const DEVICE_ID_KEY: &str = "sync_device_id";

/// What the settings page shows of sync.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SyncStatus {
    pub configured: bool,
    pub signed_in: bool,
    pub email: String,
    pub last_sync: Option<DateTime<Utc>>,
    pub last_error: String,
    pub running: bool,
}

/// Where the first sync after signing in (`SyncService::import`) is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SyncImportStage {
    Connecting,
    ReadingDevices,
    Applying,
    ReadingPlaylists,
}

/// `done` of `total` devices or playlists, where the stage counts them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SyncImportProgress {
    pub stage: SyncImportStage,
    pub done: usize,
    pub total: usize,
}

impl SyncImportProgress {
    fn at(stage: SyncImportStage) -> Self {
        Self { stage, done: 0, total: 0 }
    }
}

/// What the first sync brought, for the summary at its end.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SyncImportSummary {
    pub devices: usize,
    pub playlists: usize,
    pub channels: usize,
    pub settings: usize,
    pub continue_watching: usize,
    pub dish: bool,
    pub playlists_read: usize,
    pub playlists_failed: usize,
}

/// The first sync after signing in failed; the message is the status's.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SyncImportError(pub String);

impl fmt::Display for SyncImportError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for SyncImportError {}

pub type SyncLog = Arc<dyn Fn(&str) + Send + Sync>;
type ProgressSink = Arc<dyn Fn(SyncImportProgress) + Send + Sync>;
type StatusListener = Arc<dyn Fn() + Send + Sync>;
type AppliedListener = Arc<dyn Fn(&SyncApplied) + Send + Sync>;

/// Where a service keeps its files and whom it says it is.
#[derive(Clone, Debug, Default)]
pub struct SyncServiceOptions {
    pub device_name: String,
    pub app_version: String,
    /// Where `sync-last.json` and `sync-state.json` are kept; beside the internet channels' database for none.
    pub folder: Option<PathBuf>,
    /// The channel database; the data folder's for none.
    pub catalog_path: Option<PathBuf>,
    /// The internet channels' database; the data folder's for none.
    pub database_path: Option<PathBuf>,
    /// The name the default profile is made under where it is missing.
    pub default_profile_name: String,
}

#[derive(Default)]
struct Schedule {
    started: bool,
    disposed: bool,
    // Due times in milliseconds of the service's own clock; 0 is none.
    soon_due: i64,
    change_due: i64,
    vod_due: i64,
    poll_due: i64,
    retry_at: i64,
    failures: u32,
    background: bool,
    // For the polling rate, in Unix milliseconds.
    last_peer_change_ms: i64,
    last_any_change_ms: i64,
}

#[derive(Clone, Copy)]
enum Slot {
    Soon,
    Change,
    Vod,
}

/// The state with a generation, raised whenever it is replaced, so a sync that ran meanwhile does not write
/// its copy over the new one.
#[derive(Default)]
struct StateSlot {
    generation: u64,
    state: SyncState,
}

struct Listeners {
    _synced: StoreListenerGuard,
    _setting: StoreListenerGuard,
    _catalogue: ListenerGuard,
}

struct Inner {
    auth: Arc<GoogleOAuth>,
    drive: DriveClient,
    log: SyncLog,
    device_name: String,
    app_version: String,
    last_path: PathBuf,
    state_path: PathBuf,
    catalog_path: PathBuf,
    database_path: Option<PathBuf>,
    default_profile_name: Mutex<String>,
    clock: Instant,
    gate: Mutex<()>,
    schedule: Mutex<Schedule>,
    wake: Condvar,
    state: Mutex<StateSlot>,
    pending: AtomicBool,
    running: AtomicBool,
    // Asked for while one ran: one more right after it (see `run`).
    again: AtomicBool,
    last_local_change_ms: AtomicI64,
    // The playlists the last sync applied, being read; the last round; and, while the first sync after signing in
    // runs, where it is told.
    reads: Mutex<Option<JoinHandle<(usize, usize)>>>,
    last_round: Mutex<Option<SyncRoundResult>>,
    import_progress: Mutex<Option<ProgressSink>>,
    status_listeners: Mutex<Vec<StatusListener>>,
    applied_listeners: Mutex<Vec<AppliedListener>>,
    listeners: Mutex<Option<Listeners>>,
}

pub struct SyncService {
    inner: Arc<Inner>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

fn now_ms() -> i64 {
    Utc::now().timestamp_millis()
}

fn millis(duration: Duration) -> i64 {
    duration.as_millis() as i64
}

impl SyncService {
    pub fn new(vault: Box<dyn SyncTokenVault>, options: SyncServiceOptions, log: SyncLog) -> Self {
        let http = drive_client::http_agent(&options.app_version);
        let auth = Arc::new(GoogleOAuth::new(http.clone(), vault));
        let drive = DriveClient::new(http, auth.clone());

        // Beside the internet channels' database: what was synced last is this database's.
        let folder = options.folder.clone().unwrap_or_else(|| {
            let database = options.database_path.clone().unwrap_or_else(IptvStore::default_path);
            database.parent().map(Path::to_path_buf).unwrap_or_default()
        });
        let state_path = folder.join("sync-state.json");
        let state = SyncState::read(&state_path);
        let inner = Inner {
            auth,
            drive,
            log,
            device_name: options.device_name,
            app_version: options.app_version,
            last_path: folder.join("sync-last.json"),
            state_path,
            catalog_path: options.catalog_path.unwrap_or_else(catalog_db::default_path),
            database_path: options.database_path,
            default_profile_name: Mutex::new(if options.default_profile_name.is_empty() {
                "Default".to_owned()
            } else {
                options.default_profile_name
            }),
            clock: Instant::now(),
            gate: Mutex::new(()),
            schedule: Mutex::new(Schedule::default()),
            wake: Condvar::new(),
            state: Mutex::new(StateSlot { generation: 0, state }),
            pending: AtomicBool::new(false),
            running: AtomicBool::new(false),
            again: AtomicBool::new(false),
            last_local_change_ms: AtomicI64::new(0),
            reads: Mutex::new(None),
            last_round: Mutex::new(None),
            import_progress: Mutex::new(None),
            status_listeners: Mutex::new(Vec::new()),
            applied_listeners: Mutex::new(Vec::new()),
            listeners: Mutex::new(None),
        };
        Self { inner: Arc::new(inner) }
    }

    pub fn set_default_profile_name(&self, name: &str) {
        *lock(&self.inner.default_profile_name) = name.to_owned();
    }

    /// Called when the status changes, on a worker thread.
    pub fn on_status_changed(&self, listener: impl Fn() + Send + Sync + 'static) {
        lock(&self.inner.status_listeners).push(Arc::new(listener));
    }

    /// Called when a sync wrote something another device changed into the database, on a worker thread.
    pub fn on_applied(&self, listener: impl Fn(&SyncApplied) + Send + Sync + 'static) {
        lock(&self.inner.applied_listeners).push(Arc::new(listener));
    }

    pub fn status(&self) -> SyncStatus {
        let configured = google_oauth::is_configured();
        let slot = lock(&self.inner.state);
        SyncStatus {
            configured,
            signed_in: configured && self.inner.auth.is_signed_in(),
            email: slot.state.email.clone(),
            last_sync: (slot.state.last_sync_ms > 0)
                .then(|| DateTime::from_timestamp_millis(slot.state.last_sync_ms))
                .flatten(),
            last_error: slot.state.last_error.clone(),
            running: self.inner.running.load(Ordering::SeqCst),
        }
    }

    /// Syncs now, then as the schedule has it.
    pub fn start(&self) {
        {
            let mut schedule = lock(&self.inner.schedule);
            if schedule.started {
                return;
            }
            schedule.started = true;
        }

        let weak = Arc::downgrade(&self.inner);
        let on_change = {
            let weak = weak.clone();
            move || {
                if let Some(inner) = weak.upgrade() {
                    inner.notify_local_change();
                }
            }
        };
        let synced = store::on_synced_data_changed(on_change.clone());
        // Only the settings both applications share ask for a sync; the volume, say, does not.
        let setting = {
            let weak = weak.clone();
            store::on_setting_written(move |key| {
                if settings_sync_adapter::is_shared(key, false) {
                    if let Some(inner) = weak.upgrade() {
                        inner.notify_local_change();
                    }
                }
            })
        };
        let catalogue = changes::listen(move |change| {
            let shared = match change {
                CatalogChange::SettingWritten(key) => settings_sync_adapter::is_shared(key, true),
                CatalogChange::ChannelListChanged => true,
            };
            if shared {
                on_change();
            }
        });
        *lock(&self.inner.listeners) = Some(Listeners { _synced: synced, _setting: setting, _catalogue: catalogue });

        let inner = self.inner.clone();
        thread::Builder::new()
            .name("sync schedule".into())
            .spawn(move || timer_loop(inner))
            .expect("the sync schedule thread starts");
        self.inner.due(Slot::Soon, Duration::ZERO, false);
    }

    /// Something synced was changed here: a sync follows after `CHANGE_DELAY` of quiet.
    pub fn notify_local_change(&self) {
        self.inner.notify_local_change();
    }

    /// A film or an episode was stopped, paused, finished or closed (a `vod/` record): a sync after `VOD_DELAY`.
    pub fn notify_vod_change(&self) {
        self.inner.pending.store(true, Ordering::SeqCst);
        self.inner.last_local_change_ms.store(now_ms(), Ordering::SeqCst);
        self.inner.due(Slot::Vod, VOD_DELAY, false);
    }

    /// The window came to the front (true: a sync when the last is more than `FOREGROUND_STALE` old) or went to the
    /// tray or was minimised (false: a sync now when changes are unsent; then every `QUIET_INTERVAL`).
    pub fn set_foreground(&self, foreground: bool) {
        let inner = &self.inner;
        let (changed, started) = {
            let mut schedule = lock(&inner.schedule);
            let changed = schedule.background == foreground;
            schedule.background = !foreground;
            (changed, schedule.started)
        };
        if !started {
            return;
        }

        if foreground {
            let since = now_ms() - lock(&inner.state).state.last_sync_ms;
            if since > millis(FOREGROUND_STALE) {
                inner.due(Slot::Soon, Duration::ZERO, false);
            } else if changed {
                inner.schedule_poll();
            }
            return;
        }

        if inner.pending.load(Ordering::SeqCst) {
            inner.due(Slot::Soon, Duration::ZERO, false);
        } else if changed {
            inner.schedule_poll();
        }
    }

    /// The sync as the program closes, when anything changed since the last: waited for at most `bound`, so a slow
    /// network never holds the window up. One running is waited for first.
    pub fn flush_on_exit(&self, bound: Duration) {
        let inner = &self.inner;
        let busy = inner.pending.load(Ordering::SeqCst) || inner.running.load(Ordering::SeqCst);
        if !busy || !inner.can_sync() {
            return;
        }

        let cancel = Arc::new(AtomicBool::new(false));
        let (done, finished) = mpsc::channel();
        let worker = inner.clone();
        let flag = cancel.clone();
        thread::spawn(move || {
            let _ = done.send(worker.run(true, true, &flag));
        });
        match finished.recv_timeout(bound) {
            Ok(Err(error)) => (inner.log)(&format!("sync on exit: {error}")),
            Ok(Ok(())) => {}
            // Not done in time: left to finish, or stop at its next step, on its own.
            Err(_) => {}
        }
        cancel.store(true, Ordering::SeqCst);
    }

    /// A sync now, whatever the schedule and a failure's wait. Asked for while one runs, it runs right after it.
    /// Blocks until done; call it off the window's thread.
    pub fn sync_now(&self, cancel: &AtomicBool) -> Result<()> {
        self.inner.run(false, false, cancel)
    }

    /// Signs in to Google, forgetting what was synced before; the first sync is then `import`.
    pub fn sign_in_only(
        &self,
        done_page: &str,
        open_browser: &dyn Fn(&str) -> Result<()>,
        cancel: &AtomicBool,
    ) -> Result<()> {
        self.inner.auth.sign_in(done_page, open_browser, cancel)?;
        self.inner.replace_state();
        self.inner.save_state();
        self.inner.raise_status();
        Ok(())
    }

    /// The first sync after signing in, told step by step: connecting, the other devices read, everything applied,
    /// the playlists that came read. Waits for a sync already running; fails with `SyncImportError` for the caller
    /// to offer a retry.
    pub fn import(
        &self,
        progress: impl Fn(SyncImportProgress) + Send + Sync + 'static,
        cancel: &AtomicBool,
    ) -> Result<SyncImportSummary> {
        let inner = &self.inner;
        if !inner.can_sync() {
            return Err(SyncImportError("Not signed in.".into()).into());
        }

        let round = {
            let _gate = inner.lock_gate(cancel)?;
            *lock(&inner.import_progress) = Some(Arc::new(progress));
            *lock(&inner.reads) = None;
            let succeeded = inner.once(cancel);
            *lock(&inner.import_progress) = None;
            match lock(&inner.last_round).clone() {
                Some(round) if succeeded => round,
                _ => return Err(SyncImportError(lock(&inner.state).state.last_error.clone()).into()),
            }
        };

        let reads = lock(&inner.reads).take();
        let (read, failed) = match reads {
            Some(handle) => {
                while !handle.is_finished() {
                    if cancel.load(Ordering::SeqCst) {
                        return Err(Cancelled.into());
                    }
                    thread::sleep(Duration::from_millis(50));
                }
                handle.join().unwrap_or((0, 0))
            }
            None => (0, 0),
        };
        let live = |kind: fn(&str) -> bool| {
            round.records.iter().filter(|record| !record.deleted() && kind(&record.key)).count()
        };
        Ok(SyncImportSummary {
            devices: round.peers,
            playlists: live(|key| key.starts_with("source/")),
            channels: live(|key| ["fav/", "chan/", "group/", "manual/"].iter().any(|prefix| key.starts_with(prefix))),
            settings: live(|key| key.starts_with("setting/")),
            continue_watching: live(|key| key.starts_with("vod/")),
            dish: live(|key| key == "dish") > 0,
            playlists_read: read,
            playlists_failed: failed,
        })
    }

    pub fn sign_in(
        &self,
        done_page: &str,
        open_browser: &dyn Fn(&str) -> Result<()>,
        cancel: &AtomicBool,
    ) -> Result<()> {
        self.sign_in_only(done_page, open_browser, cancel)?;
        self.sync_now(cancel)
    }

    /// Forgets the sign-in and what was synced here; nothing in Drive is touched.
    pub fn sign_out(&self) {
        self.inner.auth.sign_out();
        self.inner.forget_local_state();
        self.inner.raise_status();
    }

    /// Deletes this device's own file from Drive, then signs out: signed in, the next sync would only write it again.
    pub fn delete_own_data(&self, cancel: &AtomicBool) -> Result<()> {
        {
            let _gate = self.inner.lock_gate(cancel)?;
            let own_name = sync_format::file_name(&self.inner.device_id()?);
            for file in self.inner.drive.list(cancel)? {
                if file.name == own_name {
                    self.inner.drive.delete(&file.id, cancel)?;
                }
            }
        }
        self.sign_out();
        Ok(())
    }
}

impl Drop for SyncService {
    fn drop(&mut self) {
        lock(&self.inner.listeners).take();
        lock(&self.inner.schedule).disposed = true;
        self.inner.wake.notify_all();
    }
}

fn timer_loop(inner: Arc<Inner>) {
    let mut schedule = lock(&inner.schedule);
    loop {
        if schedule.disposed {
            return;
        }
        let next = next_due(&schedule);
        if !schedule.started || next == 0 {
            schedule = inner.wake.wait(schedule).unwrap_or_else(|e| e.into_inner());
            continue;
        }
        let tick = inner.tick();
        if tick < next {
            let wait = Duration::from_millis((next - tick) as u64);
            schedule = inner.wake.wait_timeout(schedule, wait).unwrap_or_else(|e| e.into_inner()).0;
            continue;
        }

        let due = tick >= schedule.retry_at
            && [schedule.soon_due, schedule.change_due, schedule.vod_due, schedule.poll_due]
                .iter()
                .any(|&due| due > 0 && due <= tick);
        if !due {
            continue;
        }

        // One sync takes the database as it is, every change made so far with it; a change made after sets its
        // own time again.
        schedule.soon_due = 0;
        schedule.change_due = 0;
        schedule.vod_due = 0;
        schedule.poll_due = 0;
        drop(schedule);
        let worker = inner.clone();
        thread::spawn(move || {
            let _ = worker.run(false, false, &AtomicBool::new(false));
        });
        schedule = lock(&inner.schedule);
    }
}

/// The earliest due time, but never before a failure's wait is over; 0 for none.
fn next_due(schedule: &Schedule) -> i64 {
    let next = [schedule.soon_due, schedule.change_due, schedule.vod_due, schedule.poll_due]
        .into_iter()
        .filter(|&due| due > 0)
        .min()
        .unwrap_or(0);
    if next == 0 {
        0
    } else {
        next.max(schedule.retry_at)
    }
}

impl Inner {
    fn tick(&self) -> i64 {
        self.clock.elapsed().as_millis() as i64 + 1
    }

    fn can_sync(&self) -> bool {
        google_oauth::is_configured() && self.auth.is_signed_in()
    }

    fn notify_local_change(&self) {
        self.pending.store(true, Ordering::SeqCst);
        self.last_local_change_ms.store(now_ms(), Ordering::SeqCst);
        self.due(Slot::Change, CHANGE_DELAY, true);
    }

    // --- the schedule ---

    /// Sets one of the due times to `delay` from now. A change's is put off again by every change (`restart`: the
    /// sync comes after quiet); any other keeps an earlier time it has.
    fn due(&self, slot: Slot, delay: Duration, restart: bool) {
        let mut schedule = lock(&self.schedule);
        let at = self.tick() + millis(delay);
        let due = match slot {
            Slot::Soon => &mut schedule.soon_due,
            Slot::Change => &mut schedule.change_due,
            Slot::Vod => &mut schedule.vod_due,
        };
        if restart || *due == 0 || at < *due {
            *due = at;
        }
        self.wake.notify_all();
    }

    fn schedule_poll(&self) {
        let mut schedule = lock(&self.schedule);
        let interval = self.poll_interval(&schedule, now_ms());
        schedule.poll_due = (self.tick() + millis(interval)).max(schedule.retry_at);
        self.wake.notify_all();
    }

    /// How long idle polling waits now.
    fn poll_interval(&self, schedule: &Schedule, now_ms: i64) -> Duration {
        if schedule.background {
            return QUIET_INTERVAL;
        }
        if schedule.last_peer_change_ms > 0 && now_ms - schedule.last_peer_change_ms < millis(BUSY_WINDOW) {
            return BUSY_INTERVAL;
        }
        let last_change = schedule.last_any_change_ms.max(self.last_local_change_ms.load(Ordering::SeqCst));
        if now_ms - last_change > millis(QUIET_AFTER) {
            QUIET_INTERVAL
        } else {
            INTERVAL
        }
    }

    // --- running ---

    /// The gate, waited for until `cancel`.
    fn lock_gate(&self, cancel: &AtomicBool) -> Result<MutexGuard<'_, ()>> {
        loop {
            match self.gate.try_lock() {
                Ok(guard) => return Ok(guard),
                Err(TryLockError::Poisoned(poisoned)) => return Ok(poisoned.into_inner()),
                Err(TryLockError::WouldBlock) => {
                    if cancel.load(Ordering::SeqCst) {
                        return Err(Cancelled.into());
                    }
                    thread::sleep(Duration::from_millis(20));
                }
            }
        }
    }

    /// One sync at a time. Asked for while one runs, one more runs right after it, however often it was asked: the
    /// flag is raised before trying the gate and lowered by whoever holds it as it starts, so none is lost. `wait`
    /// waits for a running one instead of leaving it to repeat.
    fn run(self: &Arc<Self>, mut wait: bool, mut only_if_pending: bool, cancel: &AtomicBool) -> Result<()> {
        loop {
            if !self.can_sync() {
                return Ok(());
            }

            self.again.store(true, Ordering::SeqCst);
            let gate = if wait {
                self.lock_gate(cancel)?
            } else {
                match self.gate.try_lock() {
                    Ok(guard) => guard,
                    Err(TryLockError::Poisoned(poisoned)) => poisoned.into_inner(),
                    Err(TryLockError::WouldBlock) => return Ok(()),
                }
            };

            self.again.store(false, Ordering::SeqCst);
            let succeeded =
                if !only_if_pending || self.pending.load(Ordering::SeqCst) { self.once(cancel) } else { true };
            drop(gate);

            if !succeeded || cancel.load(Ordering::SeqCst) || !self.again.load(Ordering::SeqCst) {
                return Ok(());
            }
            wait = false;
            only_if_pending = false;
        }
    }

    /// A sync, and the schedule after it: the next poll, or the wait after a failure. True when it got through.
    fn once(self: &Arc<Self>, cancel: &AtomicBool) -> bool {
        self.running.store(true, Ordering::SeqCst);
        self.pending.store(false, Ordering::SeqCst);
        self.raise_status();

        let (generation, mut working) = {
            let slot = lock(&self.state);
            (slot.generation, slot.state.clone())
        };
        let result = self.sync_core(&mut working, cancel);
        let succeeded = result.is_ok();
        {
            let mut slot = lock(&self.state);
            if slot.generation == generation {
                slot.state = working;
            }
            match &result {
                Ok(()) => slot.state.last_error.clear(),
                Err(error) => {
                    slot.state.last_error = if error.is::<Cancelled>() || cancel.load(Ordering::SeqCst) {
                        "The sync took too long.".to_owned()
                    } else {
                        error.to_string()
                    };
                }
            }
        }
        if let Err(error) = &result {
            self.pending.store(true, Ordering::SeqCst);
            (self.log)(&format!("sync failed: {error:#}"));
            if error.downcast_ref::<SyncAuthError>().is_some_and(|auth| auth.signed_out) {
                self.forget_local_state();
            }
        }
        self.running.store(false, Ordering::SeqCst);
        self.save_state();
        self.raise_status();

        {
            let mut schedule = lock(&self.schedule);
            if succeeded {
                schedule.failures = 0;
                schedule.retry_at = 0;
            } else {
                schedule.failures += 1;
                let minutes = (MAX_BACKOFF.as_secs() as i64 / 60).min(1i64 << (schedule.failures - 1).min(10));
                schedule.retry_at = self.tick() + minutes * 60_000;
                (self.log)(&format!("sync: next try in {minutes} min"));
            }
        }

        self.schedule_poll();
        succeeded
    }

    fn sync_core(self: &Arc<Self>, state: &mut SyncState, cancel: &AtomicBool) -> Result<()> {
        let device_id = self.device_id()?;
        let device = SyncDevice {
            id: device_id.clone(),
            name: self.device_name.clone(),
            platform: "windows".into(),
            app: self.app_version.clone(),
        };
        let now = now_ms();
        let mut outcome: Option<SyncOutcome> = None;

        // 1-2 and 4 are the round's; 3 is here.
        let progress = lock(&self.import_progress).clone();
        if let Some(progress) = &progress {
            progress(SyncImportProgress::at(SyncImportStage::Connecting));
        }
        let reading = progress.clone().map(|progress| {
            move |done: usize, total: usize| {
                progress(SyncImportProgress { stage: SyncImportStage::ReadingDevices, done, total })
            }
        });
        let round = sync_round::run(
            &self.drive,
            state,
            &device,
            |remotes: Vec<Records>| {
                if let Some(progress) = &progress {
                    progress(SyncImportProgress::at(SyncImportStage::Applying));
                }
                let (last, last_written_by) = self.read_last();
                let result = {
                    let store = IptvStore::open(self.database_path.as_deref())?;
                    store.ensure_default_profile(&lock(&self.default_profile_name))?;
                    sync_engine::run(
                        &store,
                        Some(&self.catalog_path),
                        &last,
                        &remotes,
                        &device_id,
                        now,
                        last_written_by.as_ref(),
                    )?
                };

                // The database is the merged state now, whether or not the upload gets through: kept as last at
                // once, so nothing applied is later taken for a change of this device's own.
                let records = sync_format::writable(result.merged.values(), now);
                write_file(&self.last_path, &sync_format::file_json(&device, &records, now))?;
                if result.applied.any() {
                    self.on_applied(&result.applied);
                }
                let merged = result.merged.clone();
                outcome = Some(result);
                Ok(merged)
            },
            now,
            cancel,
            reading.as_ref().map(|reading| reading as &dyn Fn(usize, usize)),
        )?;
        *lock(&self.last_round) = Some(round.clone());

        let outcome = outcome.expect("the round merges");
        (self.log)(&format!(
            "sync: {} files, {} downloaded, {} local changes, {} records, {}{}",
            round.files,
            round.downloaded,
            outcome.local_changes,
            round.records.len(),
            if round.uploaded { "uploaded" } else { "nothing to upload" },
            if outcome.applied.any() { ", applied changes from other devices" } else { "" },
        ));

        {
            let mut schedule = lock(&self.schedule);
            schedule.last_peer_change_ms = schedule.last_peer_change_ms.max(round.latest_peer_change_ms);
            schedule.last_any_change_ms = schedule.last_any_change_ms.max(round.latest_change_ms);
        }

        state.last_sync_ms = now;
        if state.email.is_empty() {
            match self.drive.account_email(cancel) {
                Ok(email) => state.email = email,
                // Only for showing; sync does not need it.
                Err(error) if error.is::<DriveError>() || error.is::<ureq::Error>() || error.is::<std::io::Error>() => {
                }
                Err(error) => return Err(error),
            }
        }
        Ok(())
    }

    /// Playlists another device added or changed are read here too, as one added here would be; so is a YouTube
    /// playlist channel it added, whose schedule and guide come from reading it.
    fn on_applied(self: &Arc<Self>, applied: &SyncApplied) {
        let listeners: Vec<AppliedListener> = lock(&self.applied_listeners).clone();
        for listener in &listeners {
            listener(applied);
        }
        if applied.sources_to_read.is_empty() && applied.playlists_to_read.is_empty() {
            return;
        }

        let progress = lock(&self.import_progress).clone();
        let inner = self.clone();
        let applied = applied.clone();
        let handle = thread::spawn(move || {
            let (mut read, mut failed) = (0, 0);
            let never = AtomicBool::new(false);
            let total = applied.sources_to_read.len();
            for (done, &id) in applied.sources_to_read.iter().enumerate() {
                if let Some(progress) = &progress {
                    progress(SyncImportProgress { stage: SyncImportStage::ReadingPlaylists, done: done + 1, total });
                }
                match refresher::refresh(id, None, inner.database_path.as_deref(), &never) {
                    Ok(result) => {
                        let error = result.error.clone().unwrap_or_default();
                        (inner.log)(&format!("sync: source {id} read, {} channels, error '{error}'", result.channels));
                        if error.is_empty() {
                            read += 1;
                        } else {
                            failed += 1;
                        }
                    }
                    Err(error) => {
                        (inner.log)(&format!("sync: source {id} not read: {error}"));
                        failed += 1;
                    }
                }
            }

            for playlist in &applied.playlists_to_read {
                match youtube_channels::refresh(playlist, inner.database_path.as_deref(), &never) {
                    Ok(_) => (inner.log)(&format!("sync: youtube playlist {playlist} read")),
                    Err(error) => (inner.log)(&format!("sync: youtube playlist {playlist} not read: {error}")),
                }
            }

            if !applied.playlists_to_read.is_empty() {
                let lists = SyncApplied { lists_changed: true, ..SyncApplied::default() };
                let listeners: Vec<AppliedListener> = lock(&inner.applied_listeners).clone();
                for listener in &listeners {
                    listener(&lists);
                }
            }
            (read, failed)
        });
        *lock(&self.reads) = Some(handle);
    }

    fn replace_state(&self) {
        let mut slot = lock(&self.state);
        slot.generation += 1;
        slot.state = SyncState::default();
    }

    fn forget_local_state(&self) {
        self.replace_state();
        let _ = fs::remove_file(&self.last_path);
        let _ = fs::remove_file(&self.state_path);
    }

    /// This install's id: made once, and kept with the database.
    fn device_id(&self) -> Result<String> {
        let store = IptvStore::open(self.database_path.as_deref())?;
        let mut id = store.get_text(DEVICE_ID_KEY, "")?;
        if id.is_empty() {
            id = new_guid()?;
            store.set_text(DEVICE_ID_KEY, &id)?;
        }
        Ok(id)
    }

    /// `last`, and the app version that wrote it: one that says none is taken for the oldest (it carried, never
    /// applied, every kind added since).
    fn read_last(&self) -> (Records, Option<AppVersion>) {
        if !self.last_path.exists() {
            return (Records::new(), None);
        }
        match fs::read(&self.last_path) {
            Ok(bytes) => {
                let text = String::from_utf8_lossy(&bytes);
                let text = text.trim_start_matches('\u{feff}');
                (sync_format::parse_file(text), Some(sync_format::written_by(text).unwrap_or(AppVersion::OLDEST)))
            }
            Err(error) => {
                (self.log)(&format!("sync: last state unreadable: {error}"));
                (Records::new(), None)
            }
        }
    }

    fn save_state(&self) {
        let text = lock(&self.state).state.to_json();
        if let Err(error) = write_file(&self.state_path, &text) {
            (self.log)(&format!("sync: state not saved: {error}"));
        }
    }

    fn raise_status(&self) {
        let listeners: Vec<StatusListener> = lock(&self.status_listeners).clone();
        for listener in listeners {
            if catch_unwind(AssertUnwindSafe(|| listener())).is_err() {
                (self.log)("sync status listener: panicked");
            }
        }
    }
}

/// Written beside and then moved over, so a crash half way leaves the last good file.
fn write_file(path: &Path, text: &str) -> Result<()> {
    if let Some(folder) = path.parent().filter(|folder| !folder.as_os_str().is_empty()) {
        fs::create_dir_all(folder)?;
    }
    let mut temporary = path.as_os_str().to_owned();
    temporary.push(".part");
    fs::write(&temporary, text)?;
    fs::rename(&temporary, path)?;
    Ok(())
}

/// A random (version 4) GUID, lower case with hyphens.
fn new_guid() -> Result<String> {
    let mut bytes = random_bytes(16)?;
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    let text = hex(&bytes);
    Ok(format!("{}-{}-{}-{}-{}", &text[..8], &text[8..12], &text[12..16], &text[16..20], &text[20..]))
}

#[cfg(test)]
mod tests {
    use super::*;

    struct NoToken;

    impl SyncTokenVault for NoToken {
        fn read(&self) -> Option<String> {
            None
        }

        fn write(&self, _: Option<&str>) {}
    }

    fn service(dir: &Path) -> SyncService {
        let options = SyncServiceOptions {
            device_name: "PC".into(),
            app_version: "2.0.0".into(),
            folder: Some(dir.to_path_buf()),
            catalog_path: Some(dir.join("dtv.db")),
            database_path: Some(dir.join("iptv.db")),
            default_profile_name: "Default".into(),
        };
        SyncService::new(Box::new(NoToken), options, Arc::new(|_| {}))
    }

    #[test]
    fn guid_shape() {
        let id = new_guid().unwrap();
        assert_eq!(id.len(), 36);
        assert_eq!(&id[14..15], "4");
        assert!(matches!(&id[19..20], "8" | "9" | "a" | "b"));
        assert_ne!(id, new_guid().unwrap());
    }

    #[test]
    fn signed_out_service_does_nothing_and_keeps_its_state() {
        let dir = tempfile::tempdir().unwrap();
        let state = SyncState { email: "a@b.example".into(), last_sync_ms: 1_730_000_000_000, ..Default::default() };
        fs::write(dir.path().join("sync-state.json"), state.to_json()).unwrap();
        let service = service(dir.path());
        let status = service.status();
        assert_eq!(status.configured, google_oauth::is_configured());
        assert!(!status.signed_in);
        assert_eq!(status.email, "a@b.example");
        assert_eq!(status.last_sync.map(|time| time.timestamp_millis()), Some(1_730_000_000_000));
        service.sync_now(&AtomicBool::new(false)).unwrap();
        assert!(service.import(|_| {}, &AtomicBool::new(false)).unwrap_err().is::<SyncImportError>());
        service.start();
        service.notify_local_change();
        service.set_foreground(false);
        service.flush_on_exit(Duration::from_millis(10));
        assert!(!dir.path().join("iptv.db").exists());
        service.sign_out();
        assert!(!dir.path().join("sync-state.json").exists());
        assert_eq!(service.status().email, "");
    }

    #[test]
    fn device_id_is_made_once() {
        let dir = tempfile::tempdir().unwrap();
        let service = service(dir.path());
        let id = service.inner.device_id().unwrap();
        assert_eq!(service.inner.device_id().unwrap(), id);
    }

    #[test]
    fn polling_rate() {
        let dir = tempfile::tempdir().unwrap();
        let service = service(dir.path());
        let inner = &service.inner;
        let now = 10_000_000_000;
        let mut schedule = Schedule { last_any_change_ms: now - 1000, ..Default::default() };
        assert_eq!(inner.poll_interval(&schedule, now), INTERVAL);
        schedule.last_peer_change_ms = now - 1000;
        assert_eq!(inner.poll_interval(&schedule, now), BUSY_INTERVAL);
        schedule.last_peer_change_ms = 0;
        schedule.last_any_change_ms = now - millis(QUIET_AFTER) - 1;
        assert_eq!(inner.poll_interval(&schedule, now), QUIET_INTERVAL);
        schedule.background = true;
        schedule.last_any_change_ms = now;
        assert_eq!(inner.poll_interval(&schedule, now), QUIET_INTERVAL);
        let waiting = Schedule { change_due: 50, poll_due: 30, retry_at: 40, ..Default::default() };
        assert_eq!(next_due(&waiting), 40);
        assert_eq!(next_due(&Schedule { retry_at: 40, ..Default::default() }), 0);
    }
}
