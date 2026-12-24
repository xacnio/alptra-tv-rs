//! Alptra TV's engine for the Android and iOS apps (UniFFI).
//! Calls block: make them from a background thread.

use std::path::PathBuf;
use std::sync::OnceLock;

uniffi::setup_scaffolding!();

#[derive(Debug, thiserror::Error, uniffi::Error)]
pub enum AlptraError {
    #[error("{reason}")]
    Failed { reason: String },
}

impl From<anyhow::Error> for AlptraError {
    fn from(error: anyhow::Error) -> Self {
        AlptraError::Failed { reason: format!("{error:#}") }
    }
}

pub type Result<T> = std::result::Result<T, AlptraError>;

struct Folders {
    data: PathBuf,
    cache: PathBuf,
}

static FOLDERS: OnceLock<Folders> = OnceLock::new();

/// Once per process, before anything else. `data_dir` keeps the lists and keys (out of backups that
/// move to other devices), `cache_dir` what can be rebuilt.
#[uniffi::export]
pub fn start(data_dir: String, cache_dir: String) {
    #[cfg(target_os = "android")]
    android_logger::init_once(
        android_logger::Config::default().with_max_level(log::LevelFilter::Info).with_tag("alptra-engine"),
    );
    let data = PathBuf::from(data_dir);
    let cache = PathBuf::from(cache_dir);
    let _ = std::fs::create_dir_all(&data);
    let _ = std::fs::create_dir_all(&cache);
    // The engine's temporary files: the system's own folder isn't writable for apps.
    std::env::set_var("TMPDIR", &cache);
    alptra_engine::data_folder::set_root(data.clone());
    let _ = FOLDERS.set(Folders { data, cache });
}

fn folders() -> &'static Folders {
    FOLDERS.get().expect("alptra-mobile: start() was not called")
}

/// The engine's version, the same as the desktop app it ships with.
#[uniffi::export]
pub fn engine_version() -> String {
    env!("CARGO_PKG_VERSION").to_owned()
}

/// The folder `start` was given for the lists.
#[uniffi::export]
pub fn data_folder() -> String {
    folders().data.display().to_string()
}

/// The folder `start` was given for what can be rebuilt.
#[uniffi::export]
pub fn cache_folder() -> String {
    folders().cache.display().to_string()
}

/// The receiver the system handed over.
#[uniffi::export]
pub fn usb_receiver_attached(vendor_id: u16, product_id: u16, name: String) {
    alptra_engine::daemon::receiver::set_system_device(Some((vendor_id, product_id, name)));
}

/// The receiver was unplugged or its permission taken back.
#[uniffi::export]
pub fn usb_receiver_detached() {
    alptra_engine::daemon::receiver::set_system_device(None);
}
