//! One client of the server: its reader, its one writer, its idle watch, and the
//! messages of sections 4 and 5 it may send.

use std::collections::{HashSet, VecDeque};
use std::hash::{Hash, Hasher};
use std::net::IpAddr;
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::Result;
use serde_json::Value;

use super::prompt::{HelloDeadline, PairingPrompt};
use super::{now, Admission, Server, Tally};
use crate::share::share_backend::{guide_messages, ShareGuideEntry};
use crate::share::share_frames::{self, json, protocol_error, FrameReader, JsonObject};
use crate::share::share_networks::PeerNetwork;
use crate::share::share_protocol::{self, CONTROL_FRAME, IDLE_TIMEOUT, MAX_FRAME, PAIRING_WINDOW, PING_INTERVAL};
use crate::share::share_stores::ShareChannel;
use crate::share::share_tune::TuneTarget;
use crate::share::tls::TlsChannel;
use crate::share::tuner_arbiter::{ArbiterService, WatchOutcome, LOCAL_VIEWER};
use crate::share::{lock, Cancel, Slot};

/// Control messages queued for one client and not yet written; past it the connection closes.
const MAX_QUEUED_CONTROL: usize = 4 << 20;

/// Who the session is and what it watches.
#[derive(Clone)]
pub(crate) struct Info {
    pub client_id: Option<String>,
    /// What the connection is for ("search" or none): a device may hold one of each.
    pub role: String,
    pub name: String,
    pub watching: Option<ShareChannel>,
    pub slot: i32,
}

struct Queue {
    control: VecDeque<Vec<u8>>,
    stream: VecDeque<Arc<[u8]>>,
    control_bytes: usize,
    stream_bytes: i64,
    released: bool,
    signalled: bool,
    dropped_since_log: i64,
    last_drop_log: Instant,
}

/// Between pair and pair_nonce: what the client committed to and the nonce it was sent.
struct PendingPair {
    client_id: String,
    name: String,
    commit: Vec<u8>,
    server_nonce: [u8; 16],
}

pub(crate) struct Session {
    server: Arc<Server>,
    channel: Arc<TlsChannel>,
    address: IpAddr,
    /// What the bans count this peer by (`limit_key`).
    key: IpAddr,
    /// The local address it reached: which adapter, and so which network, it came in on.
    local: IpAddr,
    /// The adapter it arrived on, as listed (or "internet").
    via: String,
    network: PeerNetwork,
    deadline: Arc<HelloDeadline>,
    admission: Admission,
    info: Mutex<Info>,
    queue: Mutex<Queue>,
    signal: Condvar,
    closing: Cancel,
    close_after_send: AtomicBool,
    prompting: AtomicBool,
    dropped: AtomicI64,
    last_received: Mutex<Instant>,
    pairing: Mutex<Option<PendingPair>>,
    /// The guide's programmes sent since it began watching, by their hash: each goes once.
    guide_sent: Mutex<HashSet<u64>>,
}

impl Session {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        server: &Arc<Server>,
        channel: Arc<TlsChannel>,
        address: IpAddr,
        key: IpAddr,
        local: IpAddr,
        via: &str,
        deadline: Arc<HelloDeadline>,
        admission: Admission,
        network: PeerNetwork,
    ) -> Arc<Self> {
        Arc::new(Self {
            server: server.clone(),
            channel,
            address,
            key,
            local,
            via: via.into(),
            network,
            deadline,
            admission,
            info: Mutex::new(Info { client_id: None, role: String::new(), name: String::new(), watching: None, slot: -1 }),
            queue: Mutex::new(Queue {
                control: VecDeque::new(),
                stream: VecDeque::new(),
                control_bytes: 0,
                stream_bytes: 0,
                released: false,
                signalled: false,
                dropped_since_log: 0,
                last_drop_log: Instant::now(),
            }),
            signal: Condvar::new(),
            closing: Cancel::new(),
            close_after_send: AtomicBool::new(false),
            prompting: AtomicBool::new(false),
            dropped: AtomicI64::new(0),
            last_received: Mutex::new(Instant::now()),
            pairing: Mutex::new(None),
            guide_sent: Mutex::default(),
        })
    }

    pub fn info(&self) -> Info {
        lock(&self.info).clone()
    }

    pub fn name(&self) -> String {
        lock(&self.info).name.clone()
    }

    fn shown_name(&self) -> String {
        let name = self.name();
        if name.is_empty() {
            self.address.to_string()
        } else {
            name
        }
    }

    fn client_id(&self) -> Option<String> {
        lock(&self.info).client_id.clone()
    }

    pub fn set_watching(&self, watching: Option<ShareChannel>, slot: i32) {
        let mut info = lock(&self.info);
        if info.watching.as_ref().map(|c| &c.carrier) != watching.as_ref().map(|c| &c.carrier) {
            lock(&self.guide_sent).clear();
        }
        info.watching = watching;
        info.slot = slot;
    }

    /// The guide's programmes this client has not had yet, while it watches.
    pub fn send_guide(&self, entries: &[ShareGuideEntry]) {
        if lock(&self.info).watching.is_none() {
            return;
        }
        let fresh: Vec<ShareGuideEntry> = {
            let mut sent = lock(&self.guide_sent);
            if sent.len() > 50_000 {
                sent.clear();
            }
            entries
                .iter()
                .filter(|e| {
                    let mut hasher = std::collections::hash_map::DefaultHasher::new();
                    e.hash(&mut hasher);
                    sent.insert(hasher.finish())
                })
                .cloned()
                .collect()
        };
        if fresh.is_empty() {
            return;
        }
        for message in guide_messages(&fresh) {
            self.send_control(&message);
        }
    }

    pub fn set_slot(&self, slot: i32) {
        lock(&self.info).slot = slot;
    }

    /// Watching, on `slot`.
    pub fn carries(&self, slot: i32) -> bool {
        let info = lock(&self.info);
        info.watching.is_some() && info.slot == slot
    }

    pub fn address(&self) -> IpAddr {
        self.address
    }

    pub fn local(&self) -> IpAddr {
        self.local
    }

    pub fn network(&self) -> PeerNetwork {
        self.network
    }

    pub fn dropped_frames(&self) -> i64 {
        self.dropped.load(Ordering::Relaxed)
    }

    fn log(&self, message: &str) {
        self.server.log(message);
    }

    /// Ends the session now: the reader, the writer and the watch all stop.
    pub fn end(&self) {
        self.closing.cancel();
        self.channel.close();
        self.signal.notify_all();
    }

    pub fn run(self: &Arc<Self>) -> Result<()> {
        let written = Arc::new(Slot::<()>::default());
        {
            let session = self.clone();
            let written = written.clone();
            thread::spawn(move || {
                session.write_loop();
                written.set(());
            });
        }
        let watched = Arc::new(Slot::<()>::default());
        {
            let session = self.clone();
            let watched = watched.clone();
            thread::spawn(move || {
                session.watchdog();
                watched.set(());
            });
        }

        let result = self.read_loop();

        // Whatever is queued (an error, a goodbye) still goes out, briefly.
        self.close_after_send();
        written.wait(Duration::from_secs(1), || false);
        self.end();
        let until = Instant::now() + Duration::from_secs(1);
        written.wait(until.saturating_duration_since(Instant::now()), || false);
        watched.wait(until.saturating_duration_since(Instant::now()), || false);
        result
    }

    fn read_loop(self: &Arc<Self>) -> Result<()> {
        // The hello deadline (closing the connection itself) bounds how long the first messages may take.
        let mut reader = FrameReader::new(self.channel.reader());
        let mut first = true;
        while !self.closing.is_cancelled() {
            let message = {
                let Some((kind, payload)) = reader.read()? else { return Ok(()) };
                *lock(&self.last_received) = Instant::now();

                // A client sends no stream: anything that is not control is ignored once it
                // has said hello, and before that is a violation (no decrypting megabytes for nobody).
                if kind != CONTROL_FRAME {
                    if self.client_id().is_none() {
                        return Err(protocol_error("a frame that is not control before hello"));
                    }
                    continue;
                }
                share_frames::parse_control(payload)?
            };
            let kind = share_frames::kind(&message);
            if first && kind != "hello" && kind != "pair" {
                return Err(protocol_error("the first message must be hello or pair"));
            }
            first = false;
            if !self.handle(&kind, &message)? {
                return Ok(());
            }
        }
        Ok(())
    }

    /// False when the connection is to close.
    fn handle(self: &Arc<Self>, kind: &str, message: &JsonObject) -> Result<bool> {
        if lock(&self.pairing).is_some() && !matches!(kind, "pair_nonce" | "ping" | "pong") {
            // Between pair and pair_nonce nothing else is taken.
            self.log(&format!("share: pairing from {} refused: {kind} instead of its nonce", self.address));
            self.error("pair_refused");
            return Ok(false);
        }

        match kind {
            "ping" => {
                self.send_control(&json! { "t" => "pong" });
                return Ok(true);
            }
            "pong" => return Ok(true),
            "pair" => return self.begin_pair(message),
            "pair_nonce" => return self.finish_pair(message),
            "hello" => return self.hello(message),
            _ => {}
        }

        if self.client_id().is_none() {
            // A control message before hello: a violation.
            self.server.violation(self.key, self.network);
            self.error("unknown_device");
            return Ok(false);
        }

        match kind {
            "channels" => {
                let (version, list) = self.server.backend.channels();
                if share_frames::text(message, "have") == version && !version.is_empty() {
                    self.send_control(&json! { "t" => "channels", "version" => version.as_str(), "same" => true });
                } else {
                    let array: Vec<Value> = list.iter().map(|c| Value::Object(c.to_json())).collect();
                    let reply = json! { "t" => "channels", "version" => version.as_str(), "list" => array };
                    // One frame, up to 1 MiB: the one message exempt from 64 KiB.
                    match share_frames::control(&reply) {
                        Ok(frame) => self.send_frame(frame),
                        // Over even that: the first channels that fit go.
                        Err(_) => self.send_control(&truncated(&version, &list)),
                    }
                }
                Ok(true)
            }
            "watch" => {
                self.watch(&share_frames::text(message, "key"));
                Ok(true)
            }
            "watch_tune" => {
                self.watch_tune(message);
                Ok(true)
            }
            "satellites" => {
                let list: Vec<Value> = self
                    .server
                    .backend
                    .satellites()
                    .iter()
                    .map(|s| Value::Object(json! { "orbital" => s.orbital, "name" => s.name.as_str() }))
                    .collect();
                self.send_control(&json! { "t" => "satellites", "list" => list });
                Ok(true)
            }
            "stop" => {
                self.server.release_session(self);
                self.log(&format!("share: {} stopped watching", self.name()));
                Ok(true)
            }
            // Unknown kinds are ignored.
            _ => Ok(true),
        }
    }

    fn hello(self: &Arc<Self>, message: &JsonObject) -> Result<bool> {
        let server = &self.server;
        let client_id = share_frames::text(message, "client");
        let token = share_frames::text(message, "token");
        // One hello a connection: another would change who this session is while the arbiter holds the first.
        if self.client_id().is_some() {
            return Err(protocol_error("a second hello on one connection"));
        }
        if !server.store.sharing_on() {
            self.error("sharing_off");
            return Ok(false);
        }

        let known = if share_protocol::is_id(&client_id) { server.store.find(&client_id) } else { None };
        let token_length = token.encode_utf16().count();
        let Some(known) = known.filter(|k| {
            token_length > 0 && token_length <= 256 && share_protocol::token_matches(&token, &k.token_hash)
        }) else {
            server.hello_failed(self.key, self.network);
            self.log(&format!("share: {} refused: unknown device", self.address));
            self.error("unknown_device");
            return Ok(false);
        };

        // From the internet only a device marked "may connect from outside".
        if self.network == PeerNetwork::Internet && !known.allow_outside {
            server.hello_failed(self.key, self.network);
            self.log(&format!("share: {} refused from {}: not allowed to connect from outside", known.name, self.address));
            self.error("unknown_device");
            return Ok(false);
        }

        // The same device connected twice for the same thing: the older connection goes. A search has a
        // connection of its own, kept beside the device's usual one.
        let role = share_frames::text(message, "role");
        let role = if role == "search" { role } else { String::new() };
        let older = lock(&server.state)
            .sessions
            .iter()
            .find(|s| {
                let info = s.info();
                !Arc::ptr_eq(s, self) && info.client_id.as_deref() == Some(client_id.as_str()) && info.role == role
            })
            .cloned();
        if let Some(older) = older {
            let server = server.clone();
            thread::spawn(move || {
                server.release_session(&older);
                older.close_after_send();
            });
        }

        {
            let mut info = lock(&self.info);
            info.client_id = Some(client_id.clone());
            info.role = role;
            info.name = known.name.clone();
        }
        self.deadline.disarm();
        self.admission.release();
        server.store.seen(&client_id);
        self.send_control(&json! { "t" => "hello_ok", "name" => server.device_name(), "pro" => true });
        self.log(&format!("share: {} connected from {}", known.name, self.address));
        server.changed.raise(&());
        Ok(true)
    }

    /// Pairing step 1: the client's commitment. The server's nonce is sent only now,
    /// and the client's is taken only after it (pair_nonce), so neither side can try
    /// nonces until the two codes agree.
    fn begin_pair(&self, message: &JsonObject) -> Result<bool> {
        let server = &self.server;
        let client_id = share_frames::text(message, "client");
        let name = share_protocol::clean_name(&share_frames::text(message, "name"));
        if self.client_id().is_some() {
            return Err(protocol_error("pairing on a connection that said hello"));
        }

        // Pairing is never allowed from the internet.
        if self.network == PeerNetwork::Internet {
            self.log(&format!("share: pairing from {} refused: an internet peer can never pair", self.address));
            self.error("pair_refused");
            return Ok(false);
        }
        let commit = share_protocol::try_hex(&share_frames::text(message, "commit"), 32);
        let Some(commit) = commit.filter(|_| share_protocol::is_id(&client_id) && client_id != LOCAL_VIEWER) else {
            self.log(&format!("share: pairing from {} refused: no valid client id or commitment", self.address));
            self.error("pair_refused");
            return Ok(false);
        };

        if !server.pairing_open() {
            self.log(&format!("share: pairing from {} refused: no pairing window open", self.address));
            self.error("pair_refused");
            return Ok(false);
        }

        if !server.count(Tally::PairAttempts, self.key, 10, Duration::from_secs(3600)) {
            self.log(&format!("share: pairing from {} refused: 10 attempts this hour", self.address));
            self.error("pair_refused");
            return Ok(false);
        }

        let server_nonce = share_protocol::new_nonce();
        *lock(&self.pairing) = Some(PendingPair { client_id, name, commit, server_nonce });
        self.send_control(&json! { "t" => "pair_wait", "nonce" => share_protocol::hex(&server_nonce) });
        Ok(true)
    }

    /// Pairing step 2: the nonce revealed, checked against the commitment, then the prompt.
    fn finish_pair(&self, message: &JsonObject) -> Result<bool> {
        let server = &self.server;
        let Some(pending) = lock(&self.pairing).take() else {
            return Err(protocol_error("a nonce without a pairing request"));
        };
        let client_nonce = share_protocol::try_hex(&share_frames::text(message, "nonce"), 16);
        let Some(client_nonce) = client_nonce.filter(|n| share_protocol::commit_matches(n, &pending.commit)) else {
            self.log(&format!("share: pairing from {} refused: the nonce is not the one committed to", self.address));
            server.violation(self.key, self.network);
            self.error("pair_refused");
            return Ok(false);
        };

        if !server.pairing_open() {
            self.log(&format!("share: pairing from {} refused: the pairing window closed", self.address));
            self.error("pair_refused");
            return Ok(false);
        }

        let code = share_protocol::pairing_code(server.identity.fingerprint(), &client_nonce, &pending.server_nonce);
        let started = now();
        let window_end = lock(&server.pairing_until).unwrap_or(started);
        let until = (started + PAIRING_WINDOW).min(window_end);
        let left = until.saturating_duration_since(now());
        let shown_until = chrono::Utc::now() + chrono::Duration::from_std(left).unwrap_or_default();
        let prompt = PairingPrompt::new(
            &pending.name,
            code,
            shown_until,
            &self.address.to_string(),
            self.network,
            &self.via,
        );
        let another = {
            let mut state = lock(&server.state);
            let another = state.prompt.is_some();
            if !another {
                state.prompt = Some(prompt.clone());
            }
            another
        };
        if another {
            self.log(&format!("share: pairing from {} refused: another prompt is open", self.address));
            self.error("pair_refused");
            return Ok(false);
        }

        // The server's user is deciding: the hello deadline and the idle watch wait for them.
        self.deadline.pause();
        self.prompting.store(true, Ordering::SeqCst);
        self.log(&format!("share: pairing request from {} ({}, {})", pending.name, self.address, self.network));
        server.pairing_requested.raise(&prompt);
        let wait = until.saturating_duration_since(now());
        let answer = prompt.wait(wait, || self.closing.is_cancelled() || server.stop.is_cancelled());
        let allowed = answer == Some(true);

        // The prompt ends and gives its place up in one step, so a late Allow can
        // only ever reach this prompt, which no longer listens.
        prompt.end();
        {
            let mut state = lock(&server.state);
            if state.prompt.as_ref().is_some_and(|p| Arc::ptr_eq(p, &prompt)) {
                state.prompt = None;
            }
        }
        self.prompting.store(false, Ordering::SeqCst);
        self.deadline.resume();

        if !allowed {
            self.log(&format!("share: pairing with {} refused", pending.name));
            self.error("pair_refused");
            return Ok(false);
        }

        let token = share_protocol::new_token();
        server.store.add(&pending.client_id, &pending.name, &token);
        self.send_control(&json! {
            "t" => "pair_ok",
            "token" => token,
            "id" => server.store.server_id(),
            "name" => server.device_name(),
        });
        self.log(&format!("share: paired with {}", pending.name));
        *lock(&server.pairing_until) = None;
        server.paired.raise(pending.name.as_str());
        server.changed.raise(&());

        // The client may say hello on this connection, or come back on a new one.
        Ok(true)
    }

    fn watch(self: &Arc<Self>, key: &str) {
        let (_, list) = self.server.backend.channels();
        let Some(channel) = list.iter().find(|c| c.key == key).cloned() else {
            self.error("unknown_channel");
            return;
        };
        self.watch_channel(channel, false);
    }

    /// A service of the client's own list, or a whole carrier for its search, on one of this dish's satellites.
    fn watch_tune(self: &Arc<Self>, message: &JsonObject) {
        let target = TuneTarget::from_json(message);
        let satellite = target
            .as_ref()
            .and_then(|t| self.server.backend.satellites().into_iter().find(|s| s.orbital == t.orbital));
        let (Some(target), Some(satellite)) = (target, satellite) else {
            self.error("unknown_channel");
            return;
        };
        let carrier =
            format!("{}:{}:{}:{}", satellite.id, target.frequency_mhz, target.polarisation, target.symbol_rate_ksps);
        let name = format!("{} MHz {} {}", target.frequency_mhz, target.polarisation, target.sid);
        let mut channel = ShareChannel::new(&target.key(), 0, &name, false, target.scrambled, &carrier, "");
        channel.orbital = Some(target.orbital);
        channel.sid = Some(i32::from(target.sid));
        self.watch_channel(channel, target.whole());
    }

    /// `whole`: the carrier unfiltered, which nobody else may be using.
    fn watch_channel(self: &Arc<Self>, channel: ShareChannel, whole: bool) {
        let server = &self.server;
        let mut arbiter = server.arbiter();
        let name = self.name();
        let client_id = self.client_id().unwrap_or_default();
        let watching_now = lock(&self.info).watching.is_some();
        let release = |arbiter: &mut crate::share::tuner_arbiter::TunerArbiter| {
            let decision = arbiter.release(&client_id);
            self.set_watching(None, -1);
            server.apply_release(arbiter, &decision);
        };

        if server.backend.local_exclusive() {
            // Busy all the same: whatever the server holds the receiver for is not cut off either.
            if watching_now {
                release(&mut arbiter);
            }
            self.log(&format!("share: {name} refused {}: the receiver is busy on this PC", channel.name));
            self.send_control(&json! { "t" => "error", "code" => "busy", "by" => server.device_name() });
            return;
        }

        // At most so many clients watching at once (4 by default).
        let watching = lock(&server.state)
            .sessions
            .iter()
            .filter(|s| !Arc::ptr_eq(s, self) && s.info().watching.is_some())
            .count() as i32;
        if !watching_now && watching >= server.store.max_viewers() {
            let owner = arbiter.owner().map(|o| o.name.clone()).unwrap_or_else(|| server.device_name());
            self.log(&format!("share: {name} refused {}: {watching} devices watch already", channel.name));
            self.send_control(&json! { "t" => "error", "code" => "busy", "by" => owner });
            return;
        }

        if whole {
            if let Some(other) = arbiter.viewers().into_iter().find(|v| v.id != client_id) {
                if watching_now {
                    release(&mut arbiter);
                }
                self.log(&format!("share: {name} refused a whole carrier: {} watches", other.name));
                self.send_control(&json! { "t" => "error", "code" => "busy", "by" => other.name.as_str() });
                return;
            }
        }

        let service = ArbiterService::new(&channel.key, &channel.carrier, channel.scrambled);
        let decision = arbiter.request(&client_id, &name, &service);
        if decision.outcome != WatchOutcome::Watching {
            if watching_now {
                release(&mut arbiter);
            }
            let by = if decision.by.is_empty() { String::new() } else { format!(", in use by {}", decision.by) };
            self.log(&format!("share: {name} refused {}: {:?}{by}", channel.name, decision.outcome));
            self.send_control(&if decision.outcome == WatchOutcome::Busy {
                json! { "t" => "error", "code" => "busy", "by" => decision.by.as_str() }
            } else {
                json! { "t" => "error", "code" => "scrambled_busy" }
            });
            return;
        }

        if !decision.actions.is_empty() && !server.backend.apply(&decision.actions) {
            // The receiver could not be had: nothing is held for this client.
            release(&mut arbiter);
            self.log(&format!("share: {name} refused {}: no receiver to open", channel.name));
            self.error("no_receiver");
            return;
        }

        // The last service's frames still queued would follow the answer and pass for this one.
        self.drop_stream();
        self.set_watching(Some(channel.clone()), decision.slot);
        self.send_control(&json! { "t" => "watching", "key" => channel.key.as_str(), "slot" => decision.slot });
        self.log(&format!("share: {name} watches {} (slot {})", channel.name, decision.slot));
        server.after_change(&arbiter, &decision.moves);
    }

    fn error(&self, code: &str) {
        self.send_control(&json! { "t" => "error", "code" => code });
    }

    pub fn send_control(&self, message: &JsonObject) {
        match share_frames::control(message) {
            Ok(frame) => self.send_frame(frame),
            Err(e) => self.log(&format!("share: a message for {} could not be made: {e}", self.shown_name())),
        }
    }

    /// A stream frame, or none when this client is two seconds behind: whole frames are
    /// dropped, never the server's time.
    pub fn send_stream(&self, frame: &Arc<[u8]>, limit: i64) {
        let mut queue = lock(&self.queue);
        if queue.released || queue.stream_bytes + frame.len() as i64 > limit {
            let dropped = self.dropped.fetch_add(1, Ordering::Relaxed) + 1;
            queue.dropped_since_log += 1;
            if queue.last_drop_log.elapsed() > Duration::from_secs(10) {
                // Logged from here: the name is read without the info lock held by a caller.
                let since = queue.dropped_since_log;
                queue.dropped_since_log = 0;
                queue.last_drop_log = Instant::now();
                drop(queue);
                self.log(&format!("share: {} cannot keep up; {since} frames dropped ({dropped} in all)", self.name()));
            }
            return;
        }
        queue.stream.push_back(frame.clone());
        queue.stream_bytes += frame.len() as i64;
        queue.signalled = true;
        drop(queue);
        self.signal.notify_one();
    }

    fn send_frame(&self, frame: Vec<u8>) {
        let overflow = {
            let mut queue = lock(&self.queue);
            if queue.control_bytes + frame.len() > MAX_QUEUED_CONTROL {
                true
            } else {
                queue.control_bytes += frame.len();
                queue.control.push_back(frame);
                queue.signalled = true;
                false
            }
        };
        if overflow {
            // A client that asks and asks without reading would hold the server's memory: it goes.
            self.log(&format!("share: {} does not read its answers (4 MiB queued); closing", self.shown_name()));
            self.end();
            return;
        }
        self.signal.notify_one();
    }

    pub fn close_after_send(&self) {
        self.close_after_send.store(true, Ordering::SeqCst);
        lock(&self.queue).signalled = true;
        self.signal.notify_one();
    }

    /// The one writer of this client: control first, then the stream, in order.
    fn write_loop(&self) {
        let mut last_ping = Instant::now();
        while !self.closing.is_cancelled() {
            {
                let mut queue = lock(&self.queue);
                if !queue.signalled {
                    queue = self.signal.wait_timeout(queue, Duration::from_secs(1)).unwrap_or_else(|e| e.into_inner()).0;
                }
                queue.signalled = false;
            }
            if self.closing.is_cancelled() {
                return;
            }
            loop {
                enum Next {
                    Control(Vec<u8>),
                    Stream(Arc<[u8]>),
                }
                let next = {
                    let mut queue = lock(&self.queue);
                    if let Some(control) = queue.control.pop_front() {
                        queue.control_bytes -= control.len();
                        Some(Next::Control(control))
                    } else if let Some(stream) = queue.stream.pop_front() {
                        queue.stream_bytes -= stream.len() as i64;
                        Some(Next::Stream(stream))
                    } else {
                        None
                    }
                };
                let written = match next {
                    Some(Next::Control(frame)) => self.channel.write_all(&frame),
                    Some(Next::Stream(frame)) => self.channel.write_all(&frame),
                    None => break,
                };
                if let Err(e) = written {
                    if !self.closing.is_cancelled() {
                        self.log(&format!("share: sending to {} failed: {e}", self.shown_name()));
                    }
                    self.end();
                    return;
                }
            }

            if self.close_after_send.load(Ordering::SeqCst) {
                self.end();
                return;
            }

            if last_ping.elapsed() >= PING_INTERVAL {
                last_ping = Instant::now();
                self.send_control(&json! { "t" => "ping" });
            }
        }
    }

    fn watchdog(&self) {
        while !self.closing.wait(Duration::from_secs(5)) {
            if self.prompting.load(Ordering::SeqCst) {
                *lock(&self.last_received) = Instant::now();
                continue;
            }
            if lock(&self.last_received).elapsed() > IDLE_TIMEOUT {
                self.log(&format!("share: {} silent for 45 s; closing", self.shown_name()));
                self.end();
                return;
            }
        }
    }

    pub fn drop_stream(&self) {
        let mut queue = lock(&self.queue);
        queue.stream.clear();
        queue.stream_bytes = 0;
    }

    /// Frames still queued are let go.
    pub fn dispose(&self) {
        self.end();
        let mut queue = lock(&self.queue);
        queue.released = true;
        queue.stream.clear();
        queue.stream_bytes = 0;
    }
}

fn truncated(version: &str, list: &[ShareChannel]) -> JsonObject {
    let mut array = Vec::new();
    let mut size = 200;
    for channel in list {
        let entry = channel.to_json();
        size += serde_json::to_vec(&entry).map(|j| j.len()).unwrap_or(0) + 1;
        if size > MAX_FRAME - 1 {
            break;
        }
        array.push(Value::Object(entry));
    }
    json! { "t" => "channels", "version" => version, "list" => array }
}
