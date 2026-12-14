//! Everything below the interface: the receiver, the channel lists, internet channels, sync and sharing.

pub mod catalog;
pub mod data_folder;
pub mod iptv;
pub mod lists;
pub mod share;
pub mod sync;
pub mod text;

pub mod daemon;
#[cfg(windows)]
#[path = "win.rs"]
pub mod os;
#[cfg(unix)]
#[path = "unix.rs"]
pub mod os;
#[cfg(unix)]
mod user_seal;
