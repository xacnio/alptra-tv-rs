//! Satellite channels through the configured SAT>IP servers: first when preferred, else when neither the local
//! nor a paired receiver could open the channel. The stream goes to its own loopback port for the player.

use std::collections::HashSet;
use std::sync::Arc;
use std::time::Duration;

use alptra_engine::share::sat_ip::SatIpTune;
use alptra_engine::share::sat_ip_receivers::{sat_ip_store_file, SatIpReceivers, SatIpStore};
use alptra_engine::share::share_client::LoopbackStreamWriter;
use gpui::{AsyncApp, Context, WeakEntity};

use super::rows::Row;
use super::tv::{self, blocking};
use super::AlptraApp;

/// The port the player reads a SAT>IP stream from.
pub const SAT_IP_PORT: u16 = 15660;
const HEALTH_EVERY: Duration = Duration::from_secs(2);

#[derive(Default)]
pub struct SatIpHold {
    receivers: Option<Arc<SatIpReceivers>>,
    store: Option<Arc<SatIpStore>>,
    pub watching: bool,
    /// Servers that let this channel down, left out of its next tries.
    excluded: HashSet<String>,
    channel: Option<String>,
    serial: u64,
}

impl SatIpHold {
    fn store(&mut self) -> Arc<SatIpStore> {
        self.store
            .get_or_insert_with(|| {
                let store = SatIpStore::new(sat_ip_store_file());
                if let Err(e) = store.load() {
                    log::info!("SAT>IP settings could not be read: {e:#}");
                }
                Arc::new(store)
            })
            .clone()
    }
}

impl AlptraApp {
    /// The SAT>IP servers in the settings changed: read again at the next channel.
    pub(in crate::app) fn sat_ip_servers_changed(&mut self) {
        self.sat_ip.store = None;
        self.sat_ip.receivers = None;
    }

    pub(in crate::app) fn sat_ip_store(&mut self) -> Arc<SatIpStore> {
        self.sat_ip.store()
    }

    pub(super) fn sat_ip_preferred(&mut self) -> bool {
        let store = self.sat_ip.store();
        store.has_servers() && store.preferred()
    }

    /// A new channel: the servers left out for the last one may try this one.
    pub(super) fn sat_ip_switch(&mut self, row: &Row) {
        if self.sat_ip.channel.as_deref() != Some(row.key.as_str()) {
            self.sat_ip.excluded.clear();
        }
        self.sat_ip.channel = Some(row.key.clone());
    }

    /// The SAT>IP stream let go; nothing more comes on its port.
    pub(super) fn stop_sat_ip(&mut self) {
        if !self.sat_ip.watching {
            return;
        }
        self.sat_ip.watching = false;
        self.sat_ip.serial += 1;
        self.stop_timeshift();
        if let Some(receivers) = self.sat_ip.receivers.clone() {
            tv::detach("worker", move || receivers.stop());
        }
    }

    /// While a SAT>IP stream plays, a server that stops sending is left out and the channel opened again.
    fn watch_sat_ip_health(&mut self, cx: &mut Context<Self>) {
        let serial = self.sat_ip.serial;
        tv::after(cx, HEALTH_EVERY, move |app, cx| {
            if !app.sat_ip.watching || app.sat_ip.serial != serial {
                return;
            }
            let healthy = app.sat_ip.receivers.as_ref().is_some_and(|r| r.healthy());
            if healthy {
                return app.watch_sat_ip_health(cx);
            }
            let Some(row) = app.tv.current.clone() else { return };
            if app.recording_running() {
                return app.watch_sat_ip_health(cx);
            }
            if let Some(id) = app.sat_ip.receivers.as_ref().and_then(|r| r.active_id()) {
                log::info!("SAT>IP: {id} stopped sending; trying the next");
                app.sat_ip.excluded.insert(id);
            }
            app.stop_sat_ip();
            app.open_channel(row, "satellite", cx);
        });
    }
}

/// Opens the channel on screen through the SAT>IP servers; true when one sends it.
pub(super) async fn try_sat_ip(this: &WeakEntity<AlptraApp>, cx: &mut AsyncApp, row: &Row, generation: u64) -> bool {
    let asked = this.update(cx, |app, _| {
        let store = app.sat_ip.store();
        if !store.has_servers() || row.network.is_some() || row.iptv.is_some() {
            return None;
        }
        let channel = row.satellite.as_ref()?;
        let satellite = app.tv.lists.satellites.get(&channel.satellite_id)?;
        if app.sat_ip.receivers.is_none() {
            let writer = match LoopbackStreamWriter::new(&[SAT_IP_PORT, SAT_IP_PORT + 1]) {
                Ok(writer) => Arc::new(writer),
                Err(e) => {
                    log::info!("SAT>IP: the loopback writer could not open: {e}");
                    return None;
                }
            };
            let log: alptra_engine::share::Log = Arc::new(|line: &str| log::info!("{line}"));
            let sink: alptra_engine::share::sat_ip::SatIpSink = Arc::new(move |bytes: &[u8]| writer.write(bytes));
            app.sat_ip.receivers = Some(Arc::new(SatIpReceivers::new(store, sink, Some(log))));
        }
        let transponder = &channel.transponder;
        let tune = SatIpTune::new(
            transponder.frequency_mhz as i32,
            transponder.symbol_rate_ksps as i32,
            transponder.polarisation,
            1,
        );
        Some((
            app.sat_ip.receivers.clone()?,
            satellite.orbital_tenths,
            tune,
            i32::from(channel.service_id),
            i32::from(channel.pmt_pid),
            app.sat_ip.excluded.clone(),
        ))
    });
    let Ok(Some((receivers, orbital, tune, service, pmt, excluded))) = asked else { return false };
    let opening = receivers.clone();
    let opened = blocking(move || opening.open(orbital, &tune, service, pmt, Some(&excluded), None)).await;
    let opened = matches!(opened, Some(Ok(true)));
    let Ok(current) = this.update(cx, |app, _| app.tv.generation() == generation) else { return false };
    if !opened || !current {
        return false;
    }
    let _ = this.update(cx, |app, cx| {
        // The stream just opened stays: only the paired servers' and the receiver's are let go.
        app.sat_ip.watching = false;
        app.stop_network_watching();
        app.release_local_viewer();
        app.sat_ip.watching = true;
        app.sat_ip.serial += 1;
        app.tv.stream_ready = true;
        let name = receivers.active_name().unwrap_or_else(|| "SAT>IP".into());
        log::info!("switch {generation}: SAT>IP {name} sends it");
        app.set_receiver_state(false, &format!("SAT>IP: {name}"), cx);
        app.watch_sat_ip_health(cx);
    });
    true
}
