//! Receiver sharing in the window.
//!
//! As a server, the window's own player is one viewer among the network's: it asks the arbiter before tuning
//! and gets "in use by" like anyone else. Remote viewers read the engine's loopback outputs: the main service
//! from the mirror port, an extra slot from its own port.
//!
//! As a client, a channel the local receiver cannot open is asked of the paired servers in order; the stream
//! is written to the player's loopback ports, so the player works as with a local receiver.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

use alptra_engine::catalog::epg_store::EpgRecord;
use alptra_engine::catalog::{Channel, NowNext, Satellite, Transponder};
use alptra_engine::daemon::{loopback, CamState, ChannelPids, TunerDaemonClient, TunerStatus};
use alptra_engine::share::share_backend::{
    ShareBackend, ShareDatagramHandler, ShareGuideEntry, ShareProgramme, ShareStatus, ShareStreamSource,
};
use alptra_engine::share::share_client::{LoopbackStreamWriter, ShareFailure};
use alptra_engine::share::share_identity::{ShareIdentity, DEFAULT_KEY_NAME};
use alptra_engine::share::share_receivers::{ShareReceivers, WantedChannel};
use alptra_engine::share::share_server::{ShareServer, ShareServerOptions};
use alptra_engine::share::share_stores::{ShareChannel, ShareCloseAction};
use alptra_engine::share::share_tune::{ShareSatellite, TuneTarget};
use alptra_engine::share::tuner_arbiter::{ArbiterService, TunerAction, TunerActionKind};
use futures::channel::mpsc::{unbounded, UnboundedSender};
use futures::StreamExt;
use gpui::{AsyncApp, Context, WeakEntity};
use sha2::{Digest, Sha256};

use super::receiver::{apply_camd, ensure_receiver};
use super::rows::Row;
use super::settings::sharing::{share_client_store, share_device_name, share_server_store};
use super::tv::{self, blocking, Severity};
use super::AlptraApp;
use crate::i18n::{f, t};

/// The engine's first loopback port: the player's; the mirror is the next, extra slots two apart from it.
/// ALPTRA_TV_UDP_BASE moves it, for a second copy on the same PC (loopback unicast reaches one socket only).
pub fn udp_base() -> u16 {
    static BASE: std::sync::OnceLock<u16> = std::sync::OnceLock::new();
    *BASE.get_or_init(|| std::env::var("ALPTRA_TV_UDP_BASE").ok().and_then(|v| v.parse().ok()).unwrap_or(5560))
}

/// How long the server waits for the window to carry its commands out.
const APPLY_WITHIN: Duration = Duration::from_secs(30);

/// How often the connections to the paired servers are kept up while the window is in front.
const WARM_EVERY: Duration = Duration::from_secs(10);

/// The server while sharing runs, for the settings page.
static RUNNING: Mutex<Option<Arc<ShareServer>>> = Mutex::new(None);

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

/// The sharing server, while it runs.
pub(in crate::app) fn running_server() -> Option<Arc<ShareServer>> {
    lock(&RUNNING).clone()
}

/// What the server tells the open Add a device dialog.
pub(in crate::app) enum ServerPairing {
    Request(Arc<alptra_engine::share::share_server::PairingPrompt>),
    Paired(String),
}

/// Where pairing news goes while the dialog is open; with none, a request is refused.
static PAIRING: Mutex<Option<UnboundedSender<ServerPairing>>> = Mutex::new(None);

fn pairing_news(news: ServerPairing) {
    let refused = match lock(&PAIRING).as_ref() {
        Some(sink) => sink.unbounded_send(news).err().map(|e| e.into_inner()),
        None => Some(news),
    };
    if let Some(ServerPairing::Request(prompt)) = refused {
        prompt.deny();
    }
}

/// The dialog listens to pairing requests until `stop_listening_for_pairing`.
pub(in crate::app) fn listen_for_pairing() -> futures::channel::mpsc::UnboundedReceiver<ServerPairing> {
    let (sink, heard) = futures::channel::mpsc::unbounded();
    *lock(&PAIRING) = Some(sink);
    heard
}

pub(in crate::app) fn stop_listening_for_pairing() {
    *lock(&PAIRING) = None;
}

/// `<satellite>:<frequency MHz>:<pol>:<symbol rate>`: the carrier as the arbiter compares them.
pub fn carrier(channel: &Channel) -> String {
    let t = &channel.transponder;
    format!("{}:{}:{}:{}", t.satellite_id, t.frequency_mhz, t.polarisation.to_ascii_uppercase(), t.symbol_rate_ksps)
}

/// The list as the server offers it, with its version: the first 16 hex digits of the SHA-256 of its lines.
pub fn share_list(rows: &[Row], satellites: &HashMap<i32, Satellite>) -> (String, Vec<ShareChannel>, HashMap<String, Channel>) {
    let mut list = Vec::new();
    let mut channels = HashMap::new();
    for row in rows {
        let Some(channel) = row.satellite.as_ref() else { continue };
        if row.iptv.is_some() || channels.contains_key(&row.key) {
            continue;
        }
        channels.insert(row.key.clone(), channel.clone());
        // orbital + sid name the service the same way on every device.
        let mut shared =
            ShareChannel::new(&row.key, row.number, &row.name, channel.is_radio(), channel.scrambled, &carrier(channel), "");
        shared.orbital = satellites.get(&channel.satellite_id).map(|s| s.orbital_tenths);
        shared.sid = Some(i32::from(channel.service_id));
        list.push(shared);
    }
    let mut text = String::new();
    for channel in &list {
        text.push_str(&serde_json::Value::Object(channel.to_json()).to_string());
        text.push('\n');
    }
    let version = format!("{:x}", Sha256::digest(text.as_bytes()))[..16].to_owned();
    (version, list, channels)
}

/// What the stream quality reads as, 0..100, from the SNR in hundredths of a dB.
pub fn quality_of(locked: bool, snr_x100: i32) -> i32 {
    if !locked || snr_x100 <= -1000 { 0 } else { ((snr_x100 - 200) / 10).clamp(0, 100) }
}

fn cam_word(state: CamState) -> &'static str {
    match state {
        CamState::Off => "",
        CamState::Decrypting => "decrypting",
        CamState::Connected => "connected",
        CamState::Connecting => "connecting",
        CamState::Rejected => "rejected",
        CamState::Error => "error",
    }
}

/// Today's `HH:mm`, as Unix seconds in UTC.
fn today_utc(hhmm: &str) -> Option<i64> {
    let time = chrono::NaiveTime::parse_from_str(hhmm.trim(), "%H:%M")
        .or_else(|_| chrono::NaiveTime::parse_from_str(hhmm.trim(), "%H:%M:%S"))
        .ok()?;
    Some(chrono::Utc::now().date_naive().and_time(time).and_utc().timestamp())
}

fn programme(entry: Option<&alptra_engine::catalog::EpgEntry>) -> Option<ShareProgramme> {
    entry.map(|e| ShareProgramme { title: e.title.clone(), start: e.start_utc.timestamp(), end: e.end_utc().timestamp() })
}

pub fn let_go_text(devices: usize) -> String {
    if devices == 1 { t("One device let go").to_owned() } else { f("{0} devices let go", &[&devices]) }
}

/// What the window asks of itself on the server's behalf.
enum Request {
    Apply(Vec<TunerAction>, std::sync::mpsc::Sender<bool>),
    SlotMoved(i32),
    Changed,
    NetworkEnded(String),
    NetworkLost,
    NetworkStatus(ShareStatus),
    /// Programmes of the carrier's guide from the server in use.
    NetworkGuide(Vec<ShareGuideEntry>),
}

struct ShareList {
    version: String,
    list: Arc<Vec<ShareChannel>>,
    channels: HashMap<String, Channel>,
}

/// What the server's threads read without the window.
struct Shared {
    list: Mutex<Arc<ShareList>>,
    daemon: Mutex<Option<Arc<TunerDaemonClient>>>,
    guide: Mutex<Arc<HashMap<u16, NowNext>>>,
    satellites: Mutex<Arc<Vec<ShareSatellite>>>,
    /// A search holds the receiver: nothing is lent meanwhile.
    exclusive: AtomicBool,
    closing: AtomicBool,
    server: Mutex<Weak<ShareServer>>,
    requests: UnboundedSender<Request>,
}

struct Backend(Arc<Shared>);

impl ShareBackend for Backend {
    fn device_name(&self) -> String {
        share_device_name()
    }

    fn local_exclusive(&self) -> bool {
        self.0.exclusive.load(Ordering::SeqCst)
    }

    fn channels(&self) -> (String, Arc<Vec<ShareChannel>>) {
        let list = lock(&self.0.list).clone();
        (list.version.clone(), list.list.clone())
    }

    fn apply(&self, actions: &[TunerAction]) -> bool {
        if self.0.closing.load(Ordering::SeqCst) {
            return false;
        }
        let (done, answer) = std::sync::mpsc::channel();
        if self.0.requests.unbounded_send(Request::Apply(actions.to_vec(), done)).is_err() {
            return false;
        }
        answer.recv_timeout(APPLY_WITHIN).unwrap_or(false)
    }

    fn status(&self, key: &str) -> Option<ShareStatus> {
        let daemon = lock(&self.0.daemon).clone().filter(|d| d.is_running())?;
        let status = daemon.status(Duration::from_secs(1)).ok()?;
        let quality = quality_of(status.locked, status.snr_x100);
        let (mut now, mut next) = (None, None);
        if let Some(channel) = lock(&self.0.list).channels.get(key) {
            if let Some(guide) = lock(&self.0.guide).get(&channel.service_id) {
                now = programme(guide.now.as_ref());
                next = programme(guide.next.as_ref());
            }
        }
        // For the carrier's main service the carrier itself is fresher than the stored guide.
        let main = lock(&self.0.server)
            .upgrade()
            .and_then(|server| server.viewers().iter().find(|v| v.slot == 0).map(|v| v.service.key.clone()))
            .is_some_and(|main| main == key);
        if main && now.is_none() && !status.now_title.is_empty() {
            if let Some(start) = today_utc(&status.now_start) {
                let end = today_utc(&status.now_end).filter(|end| *end > start).unwrap_or(start + 3600);
                now = Some(ShareProgramme { title: status.now_title.clone(), start, end });
            }
        }
        if main && next.is_none() && !status.next_title.is_empty() {
            if let Some(start) = today_utc(&status.next_start) {
                next = Some(ShareProgramme { title: status.next_title.clone(), start, end: start + 3600 });
            }
        }
        Some(ShareStatus {
            locked: status.locked,
            snr: status.snr_db(),
            quality,
            now,
            next,
            cam: cam_word(status.cam_state).to_owned(),
            symbol_rate: status.symbol_rate_hz,
        })
    }

    fn local_slot_moved(&self, slot: i32) {
        let _ = self.0.requests.unbounded_send(Request::SlotMoved(slot));
    }

    fn satellites(&self) -> Vec<ShareSatellite> {
        lock(&self.0.satellites).as_ref().clone()
    }
}

impl ShareStreamSource for Backend {
    fn subscribe(&self, wire_slot: i32, handler: ShareDatagramHandler) -> anyhow::Result<Box<dyn Send>> {
        // The main service from its mirror, beside the player; an extra slot from its own port.
        let port = if wire_slot == 0 { udp_base() + 1 } else { udp_base() + 2 * wire_slot as u16 };
        Ok(Box::new(loopback::subscribe(port, move |datagram| handler(datagram))?))
    }
}

/// The window's side of sharing.
#[derive(Default)]
pub struct ShareHold {
    shared: Option<Arc<Shared>>,
    server: Option<Arc<ShareServer>>,
    problem: Option<String>,
    /// The PC's own player is one of the server's viewers now.
    local_viewer: bool,
    /// The wire slot (1..9) the PC's own player reads while a client owns the carrier; -1 for the main port.
    local_extra_slot: i32,
    // --- the client ---
    receivers: Option<Arc<ShareReceivers>>,
    /// The row (by key) whose channel comes over the network now.
    net_watching_for: Option<String>,
    net_status: Option<ShareStatus>,
    /// The programmes the server's status gave, by service and start: each written once.
    guide_kept: std::collections::HashSet<(u16, i64)>,
    warming: bool,
}

impl AlptraApp {
    /// Started with the session: the server if sharing is on, and the paired servers kept connected.
    pub(super) fn start_tuner_share(&mut self, cx: &mut Context<Self>) {
        if self.share.shared.is_some() {
            return;
        }
        let (requests, mut incoming) = unbounded::<Request>();
        let empty = ShareList { version: String::new(), list: Arc::new(Vec::new()), channels: HashMap::new() };
        self.share.shared = Some(Arc::new(Shared {
            list: Mutex::new(Arc::new(empty)),
            daemon: Mutex::new(self.tv.daemon.clone()),
            guide: Mutex::new(Arc::new(HashMap::new())),
            satellites: Mutex::new(Arc::new(Vec::new())),
            exclusive: AtomicBool::new(false),
            closing: AtomicBool::new(false),
            server: Mutex::new(Weak::new()),
            requests,
        }));
        self.share.local_extra_slot = -1;
        cx.spawn(async move |this, cx| {
            while let Some(request) = incoming.next().await {
                match request {
                    Request::Apply(actions, done) => {
                        let applied = apply_share_actions(&this, cx, actions).await;
                        let _ = done.send(applied);
                    }
                    other => {
                        if this.update(cx, |app, cx| app.share_request(other, cx)).is_err() {
                            return;
                        }
                    }
                }
            }
        })
        .detach();
        self.apply_sharing(cx);
        self.start_network_receivers(cx);
    }

    fn share_request(&mut self, request: Request, cx: &mut Context<Self>) {
        match request {
            Request::Apply(..) => {}
            Request::SlotMoved(slot) => self.local_slot_moved(slot, cx),
            Request::Changed => self.update_tray(),
            Request::NetworkEnded(code) => self.network_ended(&code, cx),
            Request::NetworkLost => self.network_lost(cx),
            Request::NetworkStatus(status) => {
                self.keep_network_guide(&status, cx);
                self.share.net_status = Some(status);
            }
            Request::NetworkGuide(entries) => {
                for entry in entries {
                    self.offer_programme(
                        EpgRecord {
                            service_id: entry.sid,
                            event_id: 0,
                            start_utc: chrono::DateTime::from_timestamp(entry.start, 0).unwrap_or_default(),
                            duration: chrono::Duration::seconds(entry.duration),
                            title: entry.title,
                            description: entry.text,
                        },
                        cx,
                    );
                }
            }
        }
    }

    /// Sharing was turned on or off: the server starts or stops.
    pub(in crate::app) fn sharing_server_changed(&mut self, cx: &mut Context<Self>) {
        self.apply_sharing(cx);
    }

    /// The "Share on" networks changed: the listener starts again with them.
    pub(in crate::app) fn sharing_networks_changed(&mut self, cx: &mut Context<Self>) {
        if self.share.server.is_none() {
            return;
        }
        self.stop_sharing(cx);
        self.apply_sharing(cx);
    }

    /// Why the server is not running although sharing is on; none when it runs or is off.
    #[allow(dead_code)] // for the sharing page
    pub(in crate::app) fn sharing_problem(&self) -> Option<&str> {
        self.share.problem.as_deref()
    }

    fn apply_sharing(&mut self, cx: &mut Context<Self>) {
        if self.quit_requested {
            return;
        }
        let uses_satellite = self.usage.satellite();
        tv::work(cx, move || uses_satellite && share_server_store().sharing_on(), |app, want, cx| {
            if want && app.share.server.is_none() {
                app.start_sharing(cx);
            } else if !want && app.share.server.is_some() {
                app.stop_sharing(cx);
            } else if !want {
                app.share.problem = None;
            }
            app.update_tray();
        });
    }

    fn start_sharing(&mut self, cx: &mut Context<Self>) {
        let Some(shared) = self.share.shared.clone() else { return };
        self.share.problem = None;
        self.refresh_share_list();
        let backend = Arc::new(Backend(shared.clone()));
        let log: alptra_engine::share::Log = Arc::new(|line: &str| log::info!("{line}"));
        tv::work(
            cx,
            move || -> anyhow::Result<Arc<ShareServer>> {
                let store = share_server_store();
                let certificate = alptra_engine::data_folder::root().join("share").join("server.cer");
                let identity = ShareIdentity::open_or_create(store.server_id(), &certificate, DEFAULT_KEY_NAME, Some(log.clone()))?;
                let server =
                    Arc::new(ShareServer::new(ShareServerOptions::default(), identity, store, backend.clone(), backend, Some(log))?);
                server.start()?;
                Ok(server)
            },
            move |app, started, cx| match started {
                Ok(server) => {
                    // Turned off, or closing, while it started.
                    if app.quit_requested || app.share.server.is_some() {
                        let stop = server.clone();
                        crate::app::tv::detach("worker", move || stop.stop());
                        return;
                    }
                    let requests = shared.requests.clone();
                    server.on_changed(move |_| {
                        let _ = requests.unbounded_send(Request::Changed);
                    });
                    server.on_pairing_requested(|prompt| pairing_news(ServerPairing::Request(prompt.clone())));
                    server.on_paired(|name| pairing_news(ServerPairing::Paired(name.to_owned())));
                    *lock(&shared.server) = Arc::downgrade(&server);
                    *lock(&RUNNING) = Some(server.clone());
                    log::info!("share: sharing on as {}, port {}", share_device_name(), server.port());
                    app.share.server = Some(server);
                    app.sharing = true;
                    app.update_tray();
                    // A satellite channel already on: the PC is its first viewer.
                    if let Some(row) = app.tv.current.clone().filter(|row| !row.is_iptv() && !app.tv.carrier_let) {
                        if app.tv.daemon.as_ref().is_some_and(|d| d.is_running()) {
                            app.register_local_viewer(&row, cx);
                        }
                    }
                }
                Err(e) => {
                    app.share.problem = Some(f("Sharing could not start: {0}", &[&e]));
                    log::info!("share: could not start: {e:#}");
                }
            },
        );
    }

    fn stop_sharing(&mut self, cx: &mut Context<Self>) {
        let Some(server) = self.share.server.take() else { return };
        *lock(&RUNNING) = None;
        self.sharing = false;
        self.share.local_viewer = false;
        crate::app::tv::detach("worker", move || server.stop());
        if self.share.local_extra_slot >= 0 {
            // The PC's own player was on an extra slot of a client's carrier; it is the main one's again.
            self.share.local_extra_slot = -1;
            if let Some(row) = self.tv.current.clone().filter(|row| !row.is_iptv()) {
                if !self.in_background {
                    self.open_channel(row, "satellite", cx);
                }
            }
        }
        self.update_tray();
    }

    fn service_of(row: &Row) -> Option<ArbiterService> {
        let channel = row.satellite.as_ref()?;
        Some(ArbiterService::new(&row.key, &carrier(channel), channel.scrambled))
    }

    fn register_local_viewer(&mut self, row: &Row, cx: &mut Context<Self>) {
        let (Some(server), Some(service)) = (self.share.server.clone(), Self::service_of(row)) else { return };
        tv::work(
            cx,
            move || server.request_local(&service, &share_device_name()),
            |app, decision, _| {
                app.share.local_viewer = decision.outcome == alptra_engine::share::tuner_arbiter::WatchOutcome::Watching;
            },
        );
    }

    /// The PC's own player stops using the receiver: the carrier is handed down if others watch it.
    pub(super) fn release_local_viewer(&mut self) {
        self.share.local_extra_slot = -1;
        if !self.share.local_viewer {
            return;
        }
        self.share.local_viewer = false;
        if let Some(server) = self.share.server.clone() {
            crate::app::tv::detach("worker", move || server.release_local());
        }
    }

    /// This PC's player is one of the server's viewers.
    pub(super) fn share_local_viewer(&self) -> bool {
        self.share.local_viewer
    }

    pub(super) fn share_service_running(&self) -> bool {
        self.share.server.is_some()
    }

    /// The service the window's own player asks the server for; none while not sharing.
    pub(super) fn share_service_for(&self, row: &Row) -> Option<(Arc<ShareServer>, ArbiterService)> {
        Some((self.share.server.clone()?, Self::service_of(row)?))
    }

    /// The server's answer for the window's own channel: who was let go, the slot, and whether to tune.
    /// True when the receiver needs no tuning (the carrier is already there).
    pub(super) fn local_decision(
        &mut self,
        decision: alptra_engine::share::tuner_arbiter::ArbiterDecision,
        generation: u64,
        cx: &mut Context<Self>,
    ) -> bool {
        if !decision.taken.is_empty() {
            log::info!("switch {generation}: {} network device(s) let go", decision.taken.len());
            self.notify_user(let_go_text(decision.taken.len()), Severity::Informational, false, cx);
        }
        self.share.local_viewer = true;
        let before = self.share.local_extra_slot;
        self.share.local_extra_slot = if decision.slot > 0 { decision.slot } else { -1 };
        let tunes_itself =
            decision.actions.iter().any(|a| matches!(a.kind, TunerActionKind::TuneMain | TunerActionKind::SetMain));
        if tunes_itself {
            return false;
        }
        let moved = if before != self.share.local_extra_slot { " (moved)" } else { "" };
        log::info!("switch {generation}: shared receiver, slot {}{moved}", decision.slot);
        self.tv.carrier_let = false;
        self.tv.stream_ready = true;
        true
    }

    /// The network receiver in use now, and those connected.
    pub(in crate::app) fn share_receiver_states(&self) -> (Option<String>, Vec<String>) {
        let Some(receivers) = &self.share.receivers else { return (None, Vec::new()) };
        let connected = share_client_store().servers().into_iter().map(|s| s.id).filter(|id| receivers.is_connected(id)).collect();
        (receivers.active_server_id(), connected)
    }

    /// Whether any paired server is enabled.
    pub(in crate::app) fn share_sessions_named(&self) -> Vec<(String, Option<String>, i64)> {
        let Some(server) = &self.share.server else { return Vec::new() };
        server
            .sessions()
            .into_iter()
            .map(|session| {
                let watching = session.watching.map(|key| {
                    self.tv.all().iter().find(|row| row.key == key).map_or(key, |row| row.name.clone())
                });
                (session.client_id, watching, session.dropped_frames)
            })
            .collect()
    }

    pub(in crate::app) fn share_has_viewers(&self) -> bool {
        self.share.server.as_ref().is_some_and(|s| s.has_remote_viewers())
    }

    /// What the receiver read of the guide, to the devices watching: they have no receiver reading it.
    pub(super) fn share_guide(&self, batch: &[EpgRecord]) {
        let Some(server) = self.share.server.as_ref().filter(|s| s.has_remote_viewers()) else { return };
        let entries: Vec<ShareGuideEntry> = batch
            .iter()
            .filter(|r| !r.title.is_empty() && r.duration.num_seconds() > 0)
            .map(|r| ShareGuideEntry {
                sid: r.service_id,
                start: r.start_utc.timestamp(),
                duration: r.duration.num_seconds(),
                title: r.title.clone(),
                text: r.description.clone(),
            })
            .collect();
        server.send_guide(&entries);
    }

    /// A paired device is connected: it may ask for a channel at any moment.
    pub(in crate::app) fn share_has_clients(&self) -> bool {
        self.share.server.as_ref().is_some_and(|s| s.has_clients())
    }

    /// A search, the operator's list or the multi-channel window takes the receiver from the network's clients.
    pub(in crate::app) fn take_receiver_from_clients(&mut self, why: &'static str, cx: &mut Context<Self>) {
        let Some(server) = self.share.server.clone().filter(|s| s.has_remote_viewers()) else { return };
        tv::work(cx, move || server.take_all(), move |app, taken, cx| {
            if taken > 0 {
                log::info!("share: {why} took the receiver; {taken} device(s) let go");
                app.notify_user(let_go_text(taken), Severity::Informational, false, cx);
            }
        });
    }

    /// A search holds the receiver: nothing is lent meanwhile.
    pub(in crate::app) fn set_receiver_exclusive(&mut self, exclusive: bool) {
        if let Some(shared) = &self.share.shared {
            shared.exclusive.store(exclusive, Ordering::SeqCst);
        }
    }

    fn local_slot_moved(&mut self, slot: i32, cx: &mut Context<Self>) {
        if self.quit_requested {
            return;
        }
        self.share.local_extra_slot = if slot > 0 { slot } else { -1 };
        log::info!("share: this PC's player moves to slot {slot}");
        if let Some(row) = self.tv.current.clone().filter(|row| !row.is_iptv()) {
            if !self.in_background {
                self.open_channel(row, "satellite", cx);
            }
        }
    }

    /// Where the window's player reads a satellite channel: the main port, or its extra slot's.
    pub(super) fn local_stream_port(&self) -> u16 {
        if self.sat_ip.watching {
            return super::sat_ip_play::SAT_IP_PORT;
        }
        if self.share.local_extra_slot > 0 { udp_base() + 2 * self.share.local_extra_slot as u16 } else { udp_base() }
    }

    /// The list as the server offers it, and what its threads read beside it; after the lists are read again.
    pub(super) fn refresh_share_list(&mut self) {
        let Some(shared) = &self.share.shared else { return };
        let (version, list, channels) = share_list(&self.tv.lists.satellite, &self.tv.lists.satellites);
        *lock(&shared.list) = Arc::new(ShareList { version, list: Arc::new(list), channels });
        *lock(&shared.guide) = Arc::new(self.tv.lists.satellite_guide.clone());
        *lock(&shared.daemon) = self.tv.daemon.clone();
        let satellites = self
            .tv
            .lists
            .satellites
            .values()
            .map(|s| ShareSatellite { id: s.id, orbital: s.orbital_tenths, name: s.name.clone() })
            .collect();
        *lock(&shared.satellites) = Arc::new(satellites);
    }

    /// The receiver started or went: the server's status reads the new one.
    pub(super) fn share_daemon_changed(&mut self) {
        if let Some(shared) = &self.share.shared {
            *lock(&shared.daemon) = self.tv.daemon.clone();
        }
    }

    /// The tray's words while sharing: idle, in use by someone, or how many watch.
    pub(super) fn sharing_tip(&self) -> Option<String> {
        let server = self.share.server.as_ref()?;
        let viewers = server.viewers();
        Some(match viewers.len() {
            0 => t("Alptra TV — satellite receiver server: idle").to_owned(),
            1 => f("Alptra TV — in use by {0}", &[&viewers[0].name]),
            n => f("Alptra TV — {0} viewers", &[&n]),
        })
    }

    /// The window's X while sharing: what the setting says, or none when it asks.
    pub(super) fn sharing_close_action(&self) -> Option<ShareCloseAction> {
        self.share.server.as_ref()?;
        match share_server_store().close_action() {
            ShareCloseAction::Ask => None,
            action => Some(action),
        }
    }

    // --- the client: network receivers ---

    fn has_network_receivers() -> bool {
        !share_client_store().enabled().is_empty()
    }

    fn start_network_receivers(&mut self, cx: &mut Context<Self>) {
        if self.share.warming {
            return;
        }
        self.share.warming = true;
        cx.spawn(async move |this, cx| loop {
            let Ok(receivers) = this.update(cx, |app, cx| app.network_receivers_now(cx)) else { return };
            if let Some(receivers) = receivers {
                blocking(move || receivers.warm()).await;
            }
            cx.background_executor().timer(WARM_EVERY).await;
        })
        .detach();
    }

    /// The paired servers, made when first wanted; none while there are none or the window is away.
    fn network_receivers_now(&mut self, _: &mut Context<Self>) -> Option<Arc<ShareReceivers>> {
        if self.quit_requested || self.in_background {
            return None;
        }
        if let Some(receivers) = &self.share.receivers {
            return Some(receivers.clone());
        }
        if !Self::has_network_receivers() {
            return None;
        }
        let shared = self.share.shared.clone()?;
        let writer = match LoopbackStreamWriter::new(&[udp_base(), udp_base() + 1]) {
            Ok(writer) => Arc::new(writer),
            Err(e) => {
                log::info!("share: the loopback writer could not open: {e}");
                return None;
            }
        };
        let log: alptra_engine::share::Log = Arc::new(|line: &str| log::info!("{line}"));
        let sink = writer.clone();
        let receivers = ShareReceivers::new(share_client_store(), Arc::new(move |packets: &[u8]| sink.write(packets)), Some(log));
        let requests = shared.requests.clone();
        receivers.on_status(move |status| {
            let _ = requests.unbounded_send(Request::NetworkStatus(status.clone()));
        });
        let requests = shared.requests.clone();
        receivers.on_guide(move |entries| {
            let _ = requests.unbounded_send(Request::NetworkGuide(entries.clone()));
        });
        let requests = shared.requests.clone();
        receivers.on_ended(move |code| {
            let _ = requests.unbounded_send(Request::NetworkEnded(code.to_owned()));
        });
        let requests = shared.requests.clone();
        receivers.on_lost(move |_| {
            let _ = requests.unbounded_send(Request::NetworkLost);
        });
        self.share.receivers = Some(receivers.clone());
        Some(receivers)
    }

    /// The paired servers, their order or their on/off changed in the settings.
    pub(in crate::app) fn sharing_receivers_changed(&mut self, cx: &mut Context<Self>) {
        if let Some(receivers) = self.share.receivers.clone() {
            // Servers turned off or forgotten lose their connection; the one in use too.
            tv::work(
                cx,
                move || {
                    let on: Vec<String> = share_client_store().enabled().into_iter().map(|s| s.id).collect();
                    let active = receivers.active_server_id().filter(|active| !on.contains(active));
                    if let Some(active) = &active {
                        receivers.close(active);
                    }
                    active.is_some()
                },
                |app, closed, _| {
                    if closed {
                        app.stop_network_watching();
                    }
                },
            );
        }
        let _ = self.network_receivers_now(cx);
    }

    /// A channel as the servers are asked for it: by orbital + sid.
    fn wanted_for(&self, row: &Row) -> Option<WantedChannel> {
        if let Some(wanted) = &row.network {
            return Some(wanted.clone());
        }
        let channel = row.satellite.as_ref()?;
        let orbital = self.tv.lists.satellites.get(&channel.satellite_id).map(|s| s.orbital_tenths);
        let carrier = &channel.transponder;
        let tune = orbital.map(|orbital| TuneTarget {
            orbital,
            frequency_mhz: carrier.frequency_mhz,
            symbol_rate_ksps: carrier.symbol_rate_ksps,
            polarisation: carrier.polarisation.to_ascii_uppercase(),
            sid: channel.service_id,
            pmt: if channel.pmt_pid < 0x1FFF { channel.pmt_pid } else { 0 },
            scrambled: channel.scrambled,
        });
        Some(WantedChannel { list_server_id: None, key: None, orbital, sid: Some(i32::from(channel.service_id)), tune })
    }

    /// The now and next the server sends while a channel comes over the network, kept in the guide as the
    /// receiver's own reading is: with no receiver here nothing else reads the carrier's guide.
    fn keep_network_guide(&mut self, status: &ShareStatus, cx: &mut Context<Self>) {
        let Some(row) = self.tv.current.as_ref().filter(|r| self.share.net_watching_for.as_ref() == Some(&r.key)) else {
            return;
        };
        let service_id = row.service_id();
        if service_id == 0 {
            return;
        }
        for programme in [&status.now, &status.next].into_iter().flatten() {
            if programme.end <= programme.start || programme.title.is_empty() {
                continue;
            }
            if self.share.guide_kept.len() > 4096 {
                self.share.guide_kept.clear();
            }
            if !self.share.guide_kept.insert((service_id, programme.start)) {
                continue;
            }
            self.offer_programme(
                EpgRecord {
                    service_id,
                    event_id: 0,
                    start_utc: chrono::DateTime::from_timestamp(programme.start, 0).unwrap_or_default(),
                    duration: chrono::Duration::seconds(programme.end - programme.start),
                    title: programme.title.clone(),
                    description: String::new(),
                },
                cx,
            );
        }
    }

    /// Whether a network receiver is there to try when this PC's own cannot open a channel. Made now when it is
    /// not yet: a channel opened before the first warm-up went to "no receiver" without asking the servers.
    pub(super) fn may_watch_over_network(&mut self, cx: &mut Context<Self>) -> bool {
        self.network_receivers_now(cx).is_some()
    }

    /// The channel on screen comes over the network.
    pub(super) fn current_via_network(&self) -> bool {
        self.share.net_watching_for.is_some() && self.tv.current.as_ref().map(|r| &r.key) == self.share.net_watching_for.as_ref()
    }

    /// The signal to show: this PC's receiver, or the network receiver's for a channel it sends.
    pub(super) fn signal_status(&self) -> Option<TunerStatus> {
        if let Some(status) = &self.tv.tuner_status {
            return Some(status.clone());
        }
        let status = self.share.net_status.as_ref().filter(|_| self.current_via_network())?;
        let snr_x100 = (status.snr * 100.0).round() as i32;
        Some(TunerStatus { locked: status.locked, fec_locked: status.locked, snr_x100, ..TunerStatus::default() })
    }

    /// A network channel is no longer wanted: another channel, the internet list, the window away.
    pub(super) fn stop_network_watching(&mut self) {
        self.stop_sat_ip();
        if self.share.net_watching_for.take().is_none() {
            return;
        }
        self.share.net_status = None;
        if let Some(receivers) = self.share.receivers.clone() {
            crate::app::tv::detach("worker", move || receivers.stop());
        }
    }

    fn network_ended(&mut self, code: &str, cx: &mut Context<Self>) {
        if self.quit_requested || self.share.net_watching_for.is_none() {
            return;
        }
        let on_screen = self.tv.current.as_ref().map(|r| &r.key) == self.share.net_watching_for.as_ref();
        self.share.net_watching_for = None;
        let text = match code {
            "removed" => t("This device was removed from the network receiver."),
            "server_stopped" => t("The network receiver stopped sharing."),
            _ => t("The network receiver lost the signal."),
        };
        log::info!("share: the network receiver ended the stream ({code}: {text}); choosing again without it");
        self.reopen_elsewhere(on_screen, cx);
    }

    fn network_lost(&mut self, cx: &mut Context<Self>) {
        if self.quit_requested || self.share.net_watching_for.is_none() {
            return;
        }
        let on_screen = self.tv.current.as_ref().map(|r| &r.key) == self.share.net_watching_for.as_ref();
        self.share.net_watching_for = None;
        log::info!("share: the connection to the network receiver in use was lost; choosing again without it");
        self.reopen_elsewhere(on_screen, cx);
    }

    /// The same channel opens again through the order, the server that let it go left out for this try.
    fn reopen_elsewhere(&mut self, on_screen: bool, cx: &mut Context<Self>) {
        if !on_screen || self.quit_requested || self.in_background {
            return;
        }
        if let Some(row) = self.tv.current.clone().filter(|row| !row.is_iptv()) {
            self.open_channel(row, "satellite", cx);
        }
    }

    /// As the program ends: the network's clients told, the connections closed.
    pub(super) fn share_exit_job(&mut self) -> impl FnOnce() + Send + 'static {
        if let Some(shared) = &self.share.shared {
            shared.closing.store(true, Ordering::SeqCst);
        }
        let server = self.share.server.take();
        let receivers = self.share.receivers.take();
        *lock(&RUNNING) = None;
        move || {
            if let Some(receivers) = receivers {
                receivers.dispose();
            }
            if let Some(server) = server {
                server.stop();
            }
        }
    }
}

/// Opens a channel through the network receivers; false when none could.
pub(super) async fn watch_network_channel(this: &WeakEntity<AlptraApp>, cx: &mut AsyncApp, row: &Row, generation: u64) -> bool {
    let Ok((receivers, wanted)) = this.update(cx, |app, cx| (app.network_receivers_now(cx), app.wanted_for(row))) else {
        return false;
    };
    let reply = match (receivers, wanted) {
        (Some(receivers), Some(wanted)) => blocking(move || receivers.watch(&wanted, None, None)).await,
        _ => None,
    };
    let Ok(overtaken) = this.update(cx, |app, _| app.tv.generation() != generation) else { return false };
    if overtaken {
        return false;
    }
    let reply = match reply {
        Some(reply) if reply.watching => reply,
        // None of the paired servers: the SAT>IP ones are asked before giving up.
        _ if super::sat_ip_play::try_sat_ip(this, cx, row, generation).await => return true,
        reply => {
        let _ = this.update(cx, |app, cx| {
            app.share.net_watching_for = None;
            let (busy, failure) = reply.map(|r| (r.busy_by, r.last_failure)).unwrap_or((Vec::new(), ShareFailure::Unreachable));
            let unreachable = matches!(failure, ShareFailure::Unreachable | ShareFailure::WrongServer | ShareFailure::UnknownDevice);
            let text = if !busy.is_empty() {
                f("The network receivers are in use by {0}", &[&busy.join(", ")])
            } else if unreachable {
                t("The network receivers cannot be reached.").to_owned()
            } else {
                t("The network receivers are in use").to_owned()
            };
            log::info!("switch {generation}: no network receiver could open it ({failure:?})");
            // None in use and none answering: as no receiver at all.
            let none = busy.is_empty() && unreachable;
            if !app.go_over_internet(row, &text, none, cx) {
                app.show_message(t("Receiver unavailable"), &text, cx);
            }
        });
        return false;
        }
    };
    let _ = this.update(cx, |app, cx| {
        app.share.net_watching_for = Some(row.key.clone());
        app.share.net_status = None;
        app.tv.carrier_let = false;
        app.tv.stream_ready = true;
        let name = reply.server_id.as_deref().and_then(|id| share_client_store().find(id)).map(|s| s.name).unwrap_or_default();
        log::info!("switch {generation}: {name} sends it on slot {}", reply.slot);
        app.set_receiver_state(false, &f("Network receiver: {0}", &[&name]), cx);
        // No receiver here starts the second's work: the player's rates come from it.
        app.start_status_tick(cx);
    });
    true
}

/// Carries the server's commands out with the window's receiver.
/// A service a device with its own list asked for by position, on the satellite at that position here.
fn tuned_channel(key: &str, satellites: &HashMap<i32, Satellite>) -> Option<Channel> {
    let target = TuneTarget::from_key(key)?;
    let satellite = satellites.values().find(|s| s.orbital_tenths == target.orbital)?;
    let unknown = ChannelPids::service(target.sid);
    Some(Channel {
        number: 0,
        position: -1,
        satellite_id: satellite.id,
        service_id: target.sid,
        pmt_pid: if target.pmt > 0 { target.pmt } else { unknown.pmt_pid },
        video_pid: unknown.video_pid,
        audio_pid: unknown.audio_pid,
        teletext_pid: unknown.teletext_pid,
        ca_system_id: unknown.ca_system_id,
        ca_pid: unknown.ca_pid,
        has_video: true,
        has_audio: true,
        scrambled: target.scrambled,
        favourite: false,
        categories: String::new(),
        name: String::new(),
        transponder: Transponder {
            satellite_id: satellite.id,
            position: -1,
            frequency_mhz: target.frequency_mhz,
            symbol_rate_ksps: target.symbol_rate_ksps,
            polarisation: target.polarisation,
        },
    })
}

async fn apply_share_actions(this: &WeakEntity<AlptraApp>, cx: &mut AsyncApp, actions: Vec<TunerAction>) -> bool {
    let Ok(Some((shared, local_viewer, busy))) = this.update(cx, |app, _| {
        let shared = app.share.shared.clone()?;
        let busy = app.recording || app.search_running();
        Some((shared, app.share.local_viewer, busy))
    }) else {
        return false;
    };
    if shared.closing.load(Ordering::SeqCst) {
        return false;
    }
    let list = lock(&shared.list).clone();
    for action in actions {
        match action.kind {
            TunerActionKind::Stop => {
                // Nobody watches any more; the carrier goes unless this PC still wants it.
                let daemon = this.update(cx, |app, _| app.tv.daemon.clone()).ok().flatten().filter(|d| d.is_running());
                if let Some(daemon) = daemon.filter(|_| !local_viewer && !busy) {
                    log::info!("share: nobody watches; letting the carrier go");
                    let _ = this.update(cx, |app, _| app.tv.carrier_let = true);
                    let _ = blocking(move || daemon.stop()).await;
                }
                continue;
            }
            TunerActionKind::ClearExtra => {
                let daemon = this.update(cx, |app, _| app.tv.daemon.clone()).ok().flatten().filter(|d| d.is_running());
                if let Some(daemon) = daemon {
                    let slot = action.engine_slot.max(0) as usize;
                    let _ = blocking(move || daemon.set_extra(slot, 0, 0x1FFF, 0x1FFF, 0x1FFF)).await;
                }
                continue;
            }
            _ => {}
        }
        let Some(key) = action.service.as_ref().map(|s| s.key.clone()) else { return false };
        let channel = match list.channels.get(&key) {
            Some(channel) => Some(channel.clone()),
            None => this.update(cx, |app, _| tuned_channel(&key, &app.tv.lists.satellites)).ok().flatten(),
        };
        let Some(channel) = channel else { return false };
        if action.kind == TunerActionKind::TuneMain {
            if !ensure_receiver(this, cx).await {
                return false;
            }
            let Ok(Some(tune)) = this.update(cx, |app, _| {
                let satellite = app.tv.lists.satellites.get(&channel.satellite_id)?;
                alptra_engine::catalog::tune::resolve(satellite, &channel.transponder)
            }) else {
                return false;
            };
            apply_camd(this, cx, false).await;
            let _ = this.update(cx, |app, _| app.tv.carrier_let = false);
            let Ok(Some(daemon)) = this.update(cx, |app, _| app.tv.daemon.clone()) else { return false };
            let sent = blocking(move || {
                daemon.tune(
                    tune.lband_khz,
                    tune.symbol_rate_ksps,
                    tune.lnb_voltage,
                    tune.tone_khz,
                    tune.diseqc_port,
                    tune.diseqc_uncommitted,
                    tune.tone_burst,
                    tune.diseqc_repeat,
                )
            })
            .await;
            if !matches!(sent, Some(Ok(()))) {
                log::info!("share: the receiver did not take the tune");
                return false;
            }
        }
        let Ok(Some(daemon)) = this.update(cx, |app, _| app.tv.daemon.clone().filter(|d| d.is_running())) else {
            return false;
        };
        let sent = match action.kind {
            TunerActionKind::TuneMain | TunerActionKind::SetMain => {
                let pids = ChannelPids {
                    service_id: channel.service_id,
                    pmt_pid: channel.pmt_pid,
                    video_pid: channel.video_pid,
                    audio_pid: channel.audio_pid,
                    teletext_pid: channel.teletext_pid,
                    ca_system_id: channel.ca_system_id,
                    ca_pid: channel.ca_pid,
                };
                blocking(move || daemon.set_channel(&pids)).await
            }
            TunerActionKind::SetExtra => {
                let slot = action.engine_slot.max(0) as usize;
                blocking(move || daemon.set_extra(slot, channel.service_id, channel.pmt_pid, channel.video_pid, channel.audio_pid))
                    .await
            }
            _ => Some(Ok(())),
        };
        if !matches!(sent, Some(Ok(()))) {
            log::info!("share: the receiver did not take a command");
            return false;
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use alptra_engine::catalog::Transponder;

    fn channel(satellite_id: i32, sid: u16, name: &str) -> Channel {
        Channel {
            number: 1,
            position: 0,
            satellite_id,
            service_id: sid,
            pmt_pid: 100,
            video_pid: 101,
            audio_pid: 102,
            teletext_pid: 0x1FFF,
            ca_system_id: 0,
            ca_pid: 0x1FFF,
            has_video: true,
            has_audio: true,
            scrambled: false,
            favourite: false,
            categories: String::new(),
            name: name.into(),
            transponder: Transponder {
                satellite_id,
                position: 0,
                frequency_mhz: 11054,
                symbol_rate_ksps: 30000,
                polarisation: 'v',
            },
        }
    }

    #[test]
    fn share_carrier_text() {
        assert_eq!(carrier(&channel(3, 1, "A")), "3:11054:V:30000");
    }

    #[test]
    fn share_quality_from_snr() {
        assert_eq!(quality_of(false, 900), 0);
        assert_eq!(quality_of(true, -1000), 0);
        assert_eq!(quality_of(true, 200), 0);
        assert_eq!(quality_of(true, 950), 75);
        assert_eq!(quality_of(true, 5000), 100);
    }

    #[test]
    fn share_list_offers_satellite_rows_once() {
        let a = Row::from_satellite(channel(3, 10, "A"));
        let b = Row::from_satellite(channel(3, 11, "B"));
        let rows = vec![a.clone(), b, a];
        let (version, list, channels) = share_list(&rows, &HashMap::new());
        assert_eq!(list.len(), 2);
        assert_eq!(channels.len(), 2);
        assert_eq!(version.len(), 16);
        assert_eq!(list[0].sid, Some(10));
        assert_eq!(list[0].orbital, None);
        assert_eq!(list[0].carrier, "3:11054:V:30000");
        // The same list, the same version; a change, another.
        assert_eq!(share_list(&rows, &HashMap::new()).0, version);
        assert_ne!(share_list(&rows[..1], &HashMap::new()).0, version);
    }

    #[test]
    fn share_times_of_today() {
        let start = today_utc("20:30").unwrap();
        assert_eq!(start % 86_400, 20 * 3600 + 30 * 60);
        assert!(today_utc("").is_none());
        assert!(today_utc("25:00").is_none());
    }

    #[test]
    fn share_let_go_words() {
        let _turn = crate::i18n::TURN.lock().unwrap_or_else(|e| e.into_inner());
        crate::i18n::set_language(crate::i18n::ENGLISH);
        assert_eq!(let_go_text(1), "One device let go");
        assert_eq!(let_go_text(3), "3 devices let go");
    }
}
