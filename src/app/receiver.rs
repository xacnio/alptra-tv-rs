//! The satellite receiver: started as the window opens, its news applied, its status read every two
//! seconds, the card server given to it, and what it reads of the guide stored.

use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use alptra_engine::catalog::writer::CatalogWriter;
use alptra_engine::catalog::epg_store::EpgRecord;
use alptra_engine::catalog::ChannelCatalog;
use alptra_engine::daemon::client::terminate_running_daemons;
use alptra_engine::daemon::scan::ca_system_name;
use alptra_engine::daemon::{CamState, DaemonEvent, DaemonOptions, NativeLocation, TunerDaemonClient, TunerStatus};
use alptra_engine::iptv::store::IptvStore;
use futures::StreamExt;
use gpui::{AsyncApp, Context, WeakEntity};

use super::camd;
use super::rows::{self, ListSource};
use super::tv::{self, blocking, Severity};
use super::AlptraApp;
use crate::i18n::{cam, f, t, t_owned};

/// Continuity gaps beyond which a missing service is a broken-up carrier rather than the wrong one.
const WEAK_CARRIER_GAPS: i64 = 100;
/// How long a lost signal is waited out before the channel goes over the internet.
const SIGNAL_LOSS_BACKUP: Duration = Duration::from_secs(5);

/// Where the daemon and its firmware are, as the C# window finds them.
pub fn native_location() -> NativeLocation {
    let given = crate::args::get().value("--native-dir").map(PathBuf::from);
    NativeLocation::locate(given.as_deref(), None)
}

/// A start that failed because a daemon left from before still holds the device.
fn may_be_held(error: &str) -> bool {
    let text = error.to_lowercase();
    ["timed out", "timeout", "daemon exited", "another process", "being used", "in use", "busy", "could not be opened"]
        .iter()
        .any(|needle| text.contains(needle))
}

/// A start's failure as the viewer reads it: the daemon gives up with code 2 when no receiver answers.
fn failure_text(failure: &str) -> String {
    if failure.contains("exited with code 2") {
        t("No USB satellite receiver is plugged into this computer.").to_owned()
    } else {
        failure.to_owned()
    }
}

/// The signal and quality rings: none without a reading.
pub fn gauges(status: Option<&TunerStatus>) -> (Option<f32>, Option<f32>) {
    let Some(status) = status else { return (None, None) };
    let signal = if !status.locked { 0.0 } else if status.fec_locked { 100.0 } else { 70.0 };
    let quality = if !status.locked || status.snr_x100 <= -1000 {
        0.0
    } else {
        ((status.snr_x100 - 200) / 10).clamp(0, 100) as f32
    };
    (Some(signal), Some(quality))
}

pub fn signal_line(status: &TunerStatus) -> String {
    if status.locked { format!("SNR {:.1} dB", status.snr_db()) } else { t("no lock").to_owned() }
}

/// How long the receiver's program waits with nothing to do before it closes.
const RECEIVER_IDLE_FOR: Duration = Duration::from_secs(30);
const RECEIVER_IDLE_SHOWN_FOR: Duration = Duration::from_secs(120);

/// Starts the receiver unless it runs; a start already under way is waited for.
pub(super) async fn ensure_receiver(this: &WeakEntity<AlptraApp>, cx: &mut AsyncApp) -> bool {
    loop {
        let Ok((running, owned, starting)) = this.update(cx, |app, _| {
            (
                app.tv.daemon.as_ref().is_some_and(|d| d.is_running()),
                app.tv.ownership.is_some(),
                app.tv.receiver_starting,
            )
        }) else {
            return false;
        };
        if running {
            return true;
        }
        if !owned {
            return false;
        }
        if !starting {
            break;
        }
        cx.background_executor().timer(Duration::from_millis(100)).await;
    }

    let _ = this.update(cx, |app, cx| {
        app.tv.receiver_starting = true;
        app.set_receiver_state(true, "Starting receiver...", cx);
    });
    let location = native_location();
    let mut options = DaemonOptions::new(location.daemon_executable(), location.working_directory.clone());
    options.udp_port = super::share::udp_base();
    let mut failure = String::new();
    for attempt in 1..=2 {
        let start = options.clone();
        let started = blocking(move || TunerDaemonClient::start(start).map_err(|e| format!("{e:#}"))).await;
        match started {
            Some(Ok((client, events))) => {
                let installed = this.update(cx, |app, cx| {
                    app.tv.daemon = Some(Arc::new(client));
                    app.share_daemon_changed();
                    app.tv.receiver_starting = false;
                    app.tv.carrier_let = false;
                    app.tv.receiver_rested = false;
                    app.pump_daemon_events(events, cx);
                    app.start_status_tick(cx);
                });
                if installed.is_err() {
                    return false;
                }
                apply_camd(this, cx, true).await;
                let _ = this.update(cx, |app, cx| app.set_receiver_state(false, "Receiver ready", cx));
                return true;
            }
            Some(Err(e)) => failure = e,
            None => failure = "the receiver could not be started".into(),
        }
        log::warn!("daemon start attempt {attempt} failed: {failure}");
        if this.upgrade().is_none() {
            return false;
        }
        if attempt == 1 && may_be_held(&failure) {
            let stopped = blocking(terminate_running_daemons).await.unwrap_or(0);
            log::info!("daemon recovery: stopped {stopped} process(es), retrying");
            let _ = this.update(cx, |app, cx| app.set_receiver_state(true, "Restarting receiver...", cx));
            cx.background_executor().timer(Duration::from_millis(750)).await;
            continue;
        }
        break;
    }
    let _ = this.update(cx, |app, cx| {
        app.tv.receiver_starting = false;
        // Only a satellite channel on screen waits for the receiver; an internet channel plays on untouched.
        if app.tv.current.is_some() && !app.tv.current_is_iptv() {
            app.show_message(t("Receiver unavailable"), &failure_text(&failure), cx);
        }
        app.set_receiver_state(false, "Receiver unavailable", cx);
    });
    false
}

/// The card server from the file, given to the receiver when what the file says has changed.
pub(super) async fn apply_camd(this: &WeakEntity<AlptraApp>, cx: &mut AsyncApp, fresh: bool) {
    let Ok((daemon, read, stamp_before, current)) = this.update(cx, |app, _| {
        (app.tv.daemon.clone(), app.tv.camd_read, app.tv.camd_stamp, app.tv.camd.clone())
    }) else {
        return;
    };
    let Some(daemon) = daemon.filter(|d| d.is_running()) else { return };
    let checked = blocking(move || {
        let stamp = camd::stamp();
        if !fresh && read && stamp == stamp_before {
            return None;
        }
        let config = stamp.and_then(|_| camd::read());
        if !fresh && config == current {
            return Some((stamp, config, None));
        }
        let sent = match &config {
            None if current.is_some() => Some(daemon.disable_camd().map(|_| "card server off".to_owned())),
            None => None,
            Some(c) => Some(
                daemon
                    .set_camd(&c.protocol, &c.host, c.port, &c.user, &c.password, &c.des_key)
                    .map(|_| format!("card server from file: {c:?}")),
            ),
        };
        Some((stamp, config, sent))
    })
    .await
    .flatten();
    let Some((stamp, config, sent)) = checked else { return };
    let _ = this.update(cx, |app, _| {
        app.tv.camd_read = true;
        app.tv.camd_stamp = stamp;
        match sent {
            Some(Ok(line)) => {
                log::info!("{line}");
                app.tv.camd = config;
            }
            Some(Err(e)) => log::warn!("applying the card server failed: {e}"),
            None => app.tv.camd = config,
        }
    });
}

impl AlptraApp {
    /// The receiver started as the window opens, before anybody chooses a channel.
    pub(super) fn warm_up_receiver(&mut self, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            let clock = std::time::Instant::now();
            let ready = ensure_receiver(&this, cx).await;
            log::info!("receiver warm up {} in {} ms", if ready { "done" } else { "failed" }, clock.elapsed().as_millis());
            if ready {
                let _ = this.update(cx, |app, cx| app.schedule_list_refresh(cx));
            }
        })
        .detach();
    }

    pub(super) fn set_receiver_state(&mut self, busy: bool, text: &str, cx: &mut Context<Self>) {
        self.tv.receiver_text = text.to_owned();
        self.tv.receiver_busy = busy;
        cx.notify();
    }

    fn pump_daemon_events(
        &mut self,
        events: std::sync::mpsc::Receiver<DaemonEvent>,
        cx: &mut Context<Self>,
    ) {
        let (tx, mut rx) = futures::channel::mpsc::unbounded();
        crate::app::tv::detach("daemon-events", move || {
            for event in events {
                if tx.unbounded_send(event).is_err() {
                    return;
                }
            }
        });
        cx.spawn(async move |this, cx| {
            while let Some(event) = rx.next().await {
                if this.update(cx, |app, cx| app.apply_daemon_event(event, cx)).is_err() {
                    return;
                }
            }
        })
        .detach();
    }

    fn apply_daemon_event(&mut self, event: DaemonEvent, cx: &mut Context<Self>) {
        let iptv = self.tv.current_is_iptv();
        match event {
            DaemonEvent::Stage { .. } | DaemonEvent::Signal { .. } | DaemonEvent::Ca { .. } | DaemonEvent::Camd { .. }
                if iptv => {}
            DaemonEvent::Stage { percent, text } => {
                self.tv.stage_text = t_owned(&text);
                self.tv.stage_percent = percent;
                if percent >= 100 {
                    self.tv.stream_ready = true;
                }
                if self.tv.current.is_none() {
                    self.set_receiver_state(percent < 100, &text, cx);
                }
                log::info!("stage {percent}% {text}");
            }
            DaemonEvent::Signal { has_stream: false } => {
                self.watch_signal_loss(cx);
                if !self.tv.opening {
                    self.tv.stage_text = t("Signal lost").into();
                }
                self.tv.status_text = t("No signal").into();
                self.show_state(cx);
            }
            DaemonEvent::Signal { has_stream: true } => {
                self.tv.stream_ready = true;
                let was_lost = self.tv.status_text == t("No signal");
                self.tv.status_text.clear();
                if was_lost && !self.tv.opening {
                    self.end_state(cx);
                }
            }
            DaemonEvent::Teletext { service_id, pid } => {
                if self.tv.current.as_ref().is_some_and(|c| !iptv && c.service_id() == service_id) {
                    self.tv.live_teletext = pid > 0 && pid < 0x1FFF;
                    if self.tv.live_teletext {
                        self.teletext.live_pid = pid;
                        self.update_teletext_reader(cx);
                    }
                }
            }
            DaemonEvent::EpgEntry { service_id, event_id, start_unix, duration_secs, title, description } => {
                let start = chrono::DateTime::from_timestamp(start_unix, 0).unwrap_or_default();
                let record = EpgRecord {
                    service_id,
                    event_id,
                    start_utc: start,
                    duration: chrono::Duration::seconds(duration_secs),
                    title,
                    description,
                };
                self.offer_programme(record, cx);
            }
            DaemonEvent::Ca { service_id, scrambled: true, ca_system_id, ca_pid } => {
                self.tv.status_text = match ca_system_name(ca_system_id) {
                    Some(system) => f("Scrambled, {0}", &[&system]),
                    None => f("Scrambled, CA 0x{0:x4}", &[&ca_system_id]),
                };
                self.learn_scrambled(service_id, ca_system_id, ca_pid);
                self.update_scrambled_access(true, cx);
            }
            DaemonEvent::Ca { .. } => {}
            DaemonEvent::DeviceLost { text } => {
                if !iptv {
                    self.show_message(t("Receiver lost"), &text, cx);
                }
                self.set_receiver_state(true, &text, cx);
                if let Some(cut) = self.tv.current.clone() {
                    self.go_over_internet(&cut, t("Receiver lost"), false, cx);
                }
            }
            DaemonEvent::ServiceMissing { service_id, continuity_gaps } => {
                let Some(missing) = self.tv.current.clone().filter(|c| !iptv && c.service_id() == service_id) else {
                    return;
                };
                let weak = continuity_gaps >= WEAK_CARRIER_GAPS;
                log::info!(
                    "tuner: nothing of service {service_id} could be read ({continuity_gaps} continuity gaps: {})",
                    if weak { "the carrier is too broken up" } else { "it is not on this carrier" }
                );
                let why = if weak { t("Signal too weak") } else { t("Not on this carrier") };
                if !self.go_over_internet(&missing, why, false, cx) {
                    let detail = if weak {
                        t("The signal is not good enough to read this channel. Check the dish, the cable and the weather; the other channels on the same transponder will be no better.")
                    } else {
                        t("This channel is not on the carrier the list gives for it. The channel list may be out of date: search the satellite again, or update the operator list.")
                    };
                    self.show_message(&missing.name.clone(), detail, cx);
                }
            }
            DaemonEvent::Loss { continuity_gaps, send_failures, overflow_packets } => log::info!(
                "tuner loss: {continuity_gaps} continuity gaps, {send_failures} sends failed, {overflow_packets} packets overrun"
            ),
            DaemonEvent::Log(line) => {
                if !line.trim().is_empty() {
                    log::info!("tuner: {}", line.trim_end());
                }
            }
            DaemonEvent::Camd { state, message } => {
                self.tv.status_text = cam(&message);
                self.tv.cam_state = CamState::from_i32(state);
                self.update_scrambled_access(false, cx);
            }
        }
        cx.notify();
    }

    /// A lost signal in a combined list: after a while, the internet source takes over.
    fn watch_signal_loss(&mut self, cx: &mut Context<Self>) {
        let Some(row) = self.tv.current.clone() else { return };
        if !self.tv.source.combined() || row.is_iptv() || self.tv.use_backup || self.tv.status_text == t("No signal") {
            return;
        }
        let generation = self.tv.generation();
        tv::after(cx, SIGNAL_LOSS_BACKUP, move |app, cx| {
            if app.tv.generation() == generation && app.tv.status_text == t("No signal") {
                app.go_over_internet(&row, t("No signal"), false, cx);
            }
        });
    }

    /// The channel on screen found scrambled: marked so in the list and in the catalog.
    fn learn_scrambled(&mut self, service_id: u16, ca_system_id: u16, ca_pid: u16) {
        let Some(current) = self.tv.current.as_ref() else { return };
        let Some(channel) = current.satellite.as_ref() else { return };
        if self.tv.current_is_iptv() || channel.service_id != service_id || channel.scrambled {
            return;
        }
        let satellite_id = channel.satellite_id;
        let key = current.key.clone();
        let name = current.name.clone();
        if let Some(c) = self.tv.current.as_mut().and_then(|r| r.satellite.as_mut()) {
            c.scrambled = true;
        }
        let lists = Rc::make_mut(&mut self.tv.lists);
        for list in [&mut lists.satellite, &mut lists.mixed, &mut lists.custom] {
            for row in list.iter_mut().filter(|r| r.key == key) {
                if let Some(c) = row.satellite.as_mut() {
                    c.scrambled = true;
                }
            }
        }
        self.apply_filter();
        self.tv.write(
            move || {
                CatalogWriter::open(None)?.mark_scrambled(satellite_id, service_id, ca_system_id, ca_pid)?;
                log::info!(
                    "{name} is scrambled by {}; remembered",
                    ca_system_name(ca_system_id).map_or_else(|| format!("0x{ca_system_id:04X}"), str::to_owned)
                );
                Ok(())
            },
            "scrambled mark",
        );
    }

    /// A programme for the guide. Written a second after the first of a run, not after a pause: the carrier
    /// repeats the guide endlessly, so waiting for a pause left the list without programmes.
    pub(super) fn offer_programme(&mut self, record: EpgRecord, cx: &mut Context<Self>) {
        self.tv.epg_pending.push(record);
        if !self.tv.epg_flush_queued {
            self.tv.epg_flush_queued = true;
            tv::after(cx, Duration::from_secs(1), |app, cx| {
                app.tv.epg_flush_queued = false;
                app.flush_programmes(cx);
            });
        }
    }

    /// What the receiver read of the guide, written to the catalog a second after the first of it.
    fn flush_programmes(&mut self, cx: &mut Context<Self>) {
        if self.tv.epg_pending.is_empty() {
            return;
        }
        let batch = std::mem::take(&mut self.tv.epg_pending);
        self.share_guide(&batch);
        tv::work(
            cx,
            move || {
                let clock = std::time::Instant::now();
                let written = alptra_engine::catalog::epg_store::EpgStore::open(None).and_then(|mut s| s.save(&batch));
                match &written {
                    Ok(n) => log::info!(
                        "guide: {n} programmes from the carrier, written in {} ms",
                        clock.elapsed().as_millis()
                    ),
                    Err(e) => log::warn!("the guide could not be stored: {e}"),
                }
                written.unwrap_or(0)
            },
            |app, written, cx| {
                if written > 0 {
                    app.refresh_guide(cx);
                }
            },
        );
    }

    /// The programme on air for every row, read again from both stores.
    pub(super) fn refresh_guide(&mut self, cx: &mut Context<Self>) {
        let iptv = self.tv.source != ListSource::Satellite;
        tv::work(
            cx,
            move || {
                let now = chrono::Utc::now();
                let satellite = ChannelCatalog::open(None).ok().and_then(|c| c.now_next(now).ok());
                let internet = if iptv { IptvStore::open(None).ok().and_then(|s| s.now_next(now).ok()) } else { None };
                (satellite, internet)
            },
            |app, (satellite, internet), cx| {
                let lists = Rc::make_mut(&mut app.tv.lists);
                if let Some(guide) = satellite {
                    lists.satellite_guide = guide;
                }
                if let Some(guide) = internet {
                    lists.iptv_guide = guide;
                }
                if let Some(row) = app.tv.current.clone() {
                    app.fill_banner_guide(&row, cx);
                }
                cx.notify();
            },
        );
    }

    /// Every second: the internet gauges; every second tick the receiver's status; the guide every minute.
    pub(super) fn start_status_tick(&mut self, cx: &mut Context<Self>) {
        if self.tv.status_ticking {
            return;
        }
        self.tv.status_ticking = true;
        cx.spawn(async move |this, cx| {
            let mut tick: u64 = 0;
            loop {
                cx.background_executor().timer(Duration::from_secs(1)).await;
                tick += 1;
                let Ok(ask) = this.update(cx, |app, cx| app.second_tick(tick, cx)) else { return };
                let Some(daemon) = ask else { continue };
                let read = blocking(move || daemon.status(Duration::from_secs(2)).ok()).await.flatten();
                if this.update(cx, |app, cx| app.status_read(read, cx)).is_err() {
                    return;
                }
            }
        })
        .detach();
    }

    /// The second's work; the receiver to ask for its status, when it is time and there is one to ask.
    fn second_tick(&mut self, tick: u64, cx: &mut Context<Self>) -> Option<Arc<TunerDaemonClient>> {
        self.close_receiver_when_idle();
        if let Some(playing) = &self.tv.player {
            let stats = playing.player.stats();
            self.tv.buffered_ms = (stats.video_buffered.max(stats.audio_buffered) * 1000.0) as u64;
            (self.tv.video_kbps, self.tv.audio_kbps) = (stats.video_kbps, stats.audio_kbps);
        } else {
            (self.tv.video_kbps, self.tv.audio_kbps) = (0, 0);
        }
        self.tv.received_kbps = self.tv.live.as_ref().map_or(0.0, |live| live.received_kbps());
        if self.tv.current_is_iptv() {
            if tick.is_multiple_of(2) {
                if let Some(row) = self.tv.current.clone() {
                    self.fill_banner_guide(&row, cx);
                }
            }
            // The rate and the buffer are not seen under the films page; it is not built again for them.
            if !self.vod.open {
                cx.notify();
            }
            return None;
        }
        if !tick.is_multiple_of(2) {
            return None;
        }
        self.tv.guide_ticks += 1;
        if self.tv.guide_ticks >= 30 {
            self.tv.guide_ticks = 0;
            self.refresh_guide(cx);
        }
        if self.tv.source == ListSource::Iptv && self.tv.current.is_none() {
            return None;
        }
        self.tv.daemon.clone().filter(|d| d.is_running())
    }

    fn status_read(&mut self, status: Option<TunerStatus>, cx: &mut Context<Self>) {
        let Some(status) = status else { return };
        if self.tv.current_is_iptv() {
            return;
        }
        self.tv.cam_state = status.cam_state;
        let offset = self.tv.settings.clock_offset_minutes;
        // A chosen tile's details are not the carrier's to overwrite.
        let tile = self.multiview.banner_row().is_some();
        if !tile && !status.now_title.trim().is_empty() {
            self.tv.banner.now = format!(
                "{}-{}  {}",
                rows::broadcast_local(&status.now_start, offset),
                rows::broadcast_local(&status.now_end, offset),
                status.now_title
            );
        } else if let Some(row) = self.tv.current.clone().filter(|_| !tile) {
            self.fill_banner_guide(&row, cx);
        }
        if !tile && !status.next_title.trim().is_empty() {
            self.tv.banner.next =
                format!("{}  {}  {}", t("Next"), rows::broadcast_local(&status.next_start, offset), status.next_title);
        }
        self.tv.tuner_status = Some(status);
        cx.notify();
    }

    /// Nothing wants the dish while an internet channel plays: the carrier is let go, the daemon kept.
    pub(super) fn release_carrier(&mut self, why: &str) {
        if self.tv.carrier_let {
            return;
        }
        if self.share_service_running() {
            // The server lets the carrier go once no client watches it either.
            log::info!("tuner: this PC's player lets the receiver go ({why})");
            self.release_local_viewer();
            return;
        }
        let Some(daemon) = self.tv.daemon.clone().filter(|d| d.is_running()) else { return };
        // A recording holds the carrier.
        if self.recording_running() {
            return;
        }
        self.tv.carrier_let = true;
        // Nothing of the dish is watched: the memory held for going back over it is given up, and its port.
        self.stop_timeshift();
        log::info!("tuner: letting the carrier go, the daemon stays up ({why})");
        crate::app::tv::detach("worker", move || {
            if let Err(e) = daemon.stop() {
                log::warn!("tuner: the carrier could not be let go: {e}");
            }
        });
    }

    /// Whether the receiver's program is idle: no satellite channel on screen or in a tile, no network viewer or
    /// paired device connected, no current or upcoming recording, no search or list read, and no setup or settings
    /// page that may tune it. A connected device's next ask waited seconds for the program to start, and gave up.
    fn receiver_unused(&self) -> bool {
        let watching_here = !self.in_background
            && (self.share_local_viewer()
                || self.multiview.on
                || self.tv.current.as_ref().is_some_and(|row| row.satellite.is_some()) && !self.tv.current_is_iptv());
        !watching_here
            && self.tv.daemon.is_some()
            && !self.tv.receiver_starting
            && self.setup.is_none()
            && (self.in_background || self.settings_view().is_none())
            && !self.share_has_viewers()
            && !self.share_has_clients()
            && !self.recording_running()
            && !self.recording_due()
            && !self.search_running()
            && !self.list_refresh_busy()
    }

    /// Closes the receiver's program once it has had nothing to do for a while. A satellite channel, a device
    /// asking for one, a recording or the window coming back starts it again.
    fn close_receiver_when_idle(&mut self) {
        if !self.receiver_unused() {
            self.tv.receiver_idle_since = None;
            return;
        }
        let since = *self.tv.receiver_idle_since.get_or_insert_with(std::time::Instant::now);
        // With the window up a satellite channel may be chosen again soon: it waits longer.
        let wait = if self.in_background { RECEIVER_IDLE_FOR } else { RECEIVER_IDLE_SHOWN_FOR };
        if since.elapsed() < wait {
            return;
        }
        self.tv.receiver_idle_since = None;
        let Some(daemon) = self.tv.daemon.take() else { return };
        log::info!("tuner: nobody uses the receiver; its program closes until it is wanted");
        self.stop_timeshift();
        self.tv.carrier_let = true;
        self.tv.receiver_rested = true;
        self.tv.tuner_status = None;
        self.share_daemon_changed();
        crate::app::tv::detach("worker", move || daemon.shutdown());
    }

    /// Starts the receiver's program again when it was closed for being unused, for what is about to need it:
    /// the settings (a search), tiles, a list read.
    pub(super) fn wake_receiver(&mut self, cx: &mut Context<Self>) {
        if self.tv.daemon.is_some() || self.tv.receiver_starting || self.tv.ownership.is_none() || !self.tv.receiver_rested {
            return;
        }
        log::info!("tuner: the receiver's program is wanted again");
        cx.spawn(async move |this, cx| {
            ensure_receiver(&this, cx).await;
        })
        .detach();
    }

    /// A satellite name with its orbital position, "Türksat 4A  42.0°E".
    pub(super) fn satellite_name(&mut self, id: i32) -> String {
        if let Some(known) = self.tv.satellite_names.get(&id) {
            return known.clone();
        }
        let name = self.tv.lists.satellites.get(&id).map_or_else(String::new, |satellite| {
            let degrees = satellite.orbital_degrees();
            let orbit = format!("{:.1}°{}", degrees.abs(), if degrees < 0.0 { "W" } else { "E" });
            if satellite.name.is_empty() { orbit } else { format!("{}  {orbit}", satellite.name) }
        });
        self.tv.satellite_names.insert(id, name.clone());
        name
    }

    /// Something the viewer should know, over the window for a while.
    pub(super) fn notify_user(&mut self, text: String, severity: Severity, stay: bool, cx: &mut Context<Self>) {
        self.notify_with_action(text, severity, stay, None, cx);
    }

    /// A note with a button on it.
    pub(super) fn notify_with_action(
        &mut self,
        text: String,
        severity: Severity,
        stay: bool,
        action: Option<(String, super::tv::NoticeAction)>,
        cx: &mut Context<Self>,
    ) {
        self.tv.notice_serial += 1;
        let serial = self.tv.notice_serial;
        self.tv.notice = Some(super::tv::Notice { text, severity, stay, serial, action });
        // Notes are in the bar: where it comes and goes over the picture, it comes up with them.
        if self.shape.bare() || self.tv.was_fullscreen {
            self.show_controls(None, cx);
        }
        if !stay {
            tv::after(cx, Duration::from_secs(6), move |app, cx| {
                if app.tv.notice.as_ref().is_some_and(|n| n.serial == serial) {
                    app.tv.notice = None;
                    cx.notify();
                }
            });
        }
        cx.notify();
    }

    pub(super) fn clear_staying_notice(&mut self) {
        if self.tv.notice.as_ref().is_some_and(|n| n.stay) {
            self.tv.notice = None;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn status(locked: bool, fec: bool, snr: i32) -> TunerStatus {
        TunerStatus { locked, fec_locked: fec, snr_x100: snr, ..Default::default() }
    }

    #[test]
    fn rings_from_the_status() {
        assert_eq!(gauges(None), (None, None));
        assert_eq!(gauges(Some(&status(false, false, 900))), (Some(0.0), Some(0.0)));
        assert_eq!(gauges(Some(&status(true, false, 1200))), (Some(70.0), Some(100.0)));
        assert_eq!(gauges(Some(&status(true, true, 700))), (Some(100.0), Some(50.0)));
        assert_eq!(gauges(Some(&status(true, true, -1000))), (Some(100.0), Some(0.0)));
    }

    #[test]
    fn a_held_device_is_recognised() {
        assert!(may_be_held("The daemon exited before its pipe appeared"));
        assert!(may_be_held("device is BUSY"));
        assert!(!may_be_held("firmware missing"));
    }
}
