//! Google Drive sync of the settings, the satellite list and the internet channels, in the file
//! format the other applications read and write.

pub mod dish_sync_adapter;
pub mod drive_client;
pub mod google_oauth;
pub mod iptv_sync_adapter;
pub mod settings_sync_adapter;
pub mod sync_engine;
pub mod sync_format;
pub mod sync_round;
pub mod sync_service;
pub mod token_store;

#[cfg(test)]
mod tests;
