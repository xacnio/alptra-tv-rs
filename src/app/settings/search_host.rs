//! Window side of a channel search or operator list read: lending a receiver to the page (this PC's, a SAT>IP
//! server's or a paired device's) and taking it back, and reloading the lists the page wrote.

use std::sync::Arc;

use alptra_engine::catalog::Satellite;
use alptra_engine::daemon::SearchTuner;
use alptra_engine::share::sat_ip_tuner::SatIpSearchTuner;
use alptra_engine::share::share_tuner::ShareSearchTuner;
use gpui::Context;

use crate::app::rows::Row;
use crate::app::settings::sharing::share_client_store;
use crate::app::AlptraApp;
use crate::i18n::t;

/// What was playing before a search took the receiver.
#[derive(Default)]
pub struct SearchHold {
    pub running: bool,
    pub before: Option<Row>,
}

impl AlptraApp {
    /// A search holds the receiver.
    pub(in crate::app) fn search_running(&self) -> bool {
        self.settings_host.search.running
    }

    /// Lends a receiver to a search: the one plugged in here, else a SAT>IP server with the satellite, else a
    /// paired device's. Returns the reason as text when there is none.
    pub(in crate::app) fn begin_search(
        &mut self,
        satellite: &Satellite,
        cx: &mut Context<Self>,
    ) -> Result<Arc<dyn SearchTuner>, String> {
        if self.tv.daemon.as_ref().is_some_and(|d| d.is_running()) {
            return self.begin_local_search(cx);
        }
        let log: alptra_engine::share::Log = Arc::new(|line: &str| log::info!("{line}"));
        let store = self.sat_ip_store();
        let sat_ip = SatIpSearchTuner::new(store.clone(), Some(log.clone()));
        let paired = share_client_store();
        let servers = paired.enabled();
        let tuner: Arc<dyn SearchTuner> = if sat_ip.reaches(satellite) {
            log::info!("search: through the SAT>IP servers");
            Arc::new(sat_ip)
        } else if !servers.is_empty() {
            log::info!("search: through the paired devices' receivers");
            Arc::new(ShareSearchTuner::new(servers, paired.client_id(), Some(log)))
        } else if store.has_servers() {
            return Err(t("No SAT>IP server has an input for this satellite.").to_owned());
        } else {
            return Err(t("The receiver is not running yet.").to_owned());
        };
        if self.tkgs_check_in_progress() {
            return Err(t("TKGS is being checked now.").to_owned());
        }
        if self.recording {
            return Err(t("A recording is running. A search would cut it short.").to_owned());
        }
        self.settings_host.search.running = true;
        self.settings_host.search.before = self.tv.current.clone();
        // What plays through a SAT>IP server or a paired device lets its tuner go.
        if self.sat_ip.watching || self.current_via_network() {
            self.tv.next_generation();
            self.drop_player();
            self.stop_sat_ip();
            self.stop_network_watching();
            self.tv.picture_ready = false;
        }
        cx.notify();
        Ok(tuner)
    }

    /// Lends the receiver plugged in here only; for the automatic list check.
    pub(in crate::app) fn begin_local_search(&mut self, cx: &mut Context<Self>) -> Result<Arc<dyn SearchTuner>, String> {
        let Some(daemon) = self.tv.daemon.clone().filter(|d| d.is_running()) else {
            return Err(t("The receiver is not running yet.").to_owned());
        };
        if self.tkgs_check_in_progress() {
            return Err(t("TKGS is being checked now.").to_owned());
        }
        if self.recording {
            return Err(t("A recording is running. A search would cut it short.").to_owned());
        }
        // The search retunes the dish, so it is live from here on.
        self.tv.carrier_let = false;
        self.settings_host.search.running = true;
        self.settings_host.search.before = self.tv.current.clone();
        self.set_receiver_exclusive(true);
        self.take_receiver_from_clients("a search", cx);
        // The stream under the player is about to switch carriers; an internet channel keeps playing.
        if self.tv.current.as_ref().is_some_and(|row| !row.is_iptv()) {
            self.tv.next_generation();
            self.drop_player();
            self.tv.picture_ready = false;
        }
        cx.notify();
        log::info!(
            "search: the receiver was given up{}",
            self.tv.current.as_ref().map(|c| format!(", was on {}", c.name)).unwrap_or_default()
        );
        Ok(daemon as Arc<dyn SearchTuner>)
    }

    /// Takes the receiver back and returns to what was playing.
    pub(in crate::app) fn end_search(&mut self, cx: &mut Context<Self>) {
        log::info!("search: the receiver comes back");
        self.settings_host.search.running = false;
        self.set_receiver_exclusive(false);
        let before = self.settings_host.search.before.take();
        match before {
            Some(row) if !row.is_iptv() => self.open_channel(row, "search over", cx),
            _ => {
                if self.tv.current.as_ref().is_none_or(|c| c.is_iptv()) {
                    self.release_carrier("the receiver search ended without a satellite channel");
                }
            }
        }
        cx.notify();
    }

    /// Reloads the list a search or the operator list wrote.
    pub(in crate::app) fn channels_changed(&mut self, cx: &mut Context<Self>) {
        let keep = self.tv.current.as_ref().map(|c| c.key.clone());
        self.reload_lists(keep, cx);
        self.notify_sync_of_channel_list();
    }
}
