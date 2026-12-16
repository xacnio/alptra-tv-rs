//! The sharing server: discovery answers,
//! the TLS listener, pairing, sessions, and the streams of the engine's loopback
//! outputs forwarded to whoever watches them.

mod prompt;
mod pump;
mod session;
#[cfg(windows)]
mod sockets;
#[cfg(unix)]
#[path = "sockets_unix.rs"]
mod sockets;

use std::collections::{HashMap, HashSet};
use std::io;
use std::net::{IpAddr, Ipv4Addr, TcpListener, TcpStream, UdpSocket};
use std::sync::atomic::{AtomicBool, AtomicU16, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread;
use std::time::{Duration, Instant};

use chrono::{DateTime, Utc};
use rustls::{Connection, ServerConfig, ServerConnection};

pub use prompt::PairingPrompt;
use prompt::HelloDeadline;
use pump::SlotPump;
use session::Session;

use super::share_backend::{ShareBackend, ShareStatus, ShareStreamSource};
use super::share_client::tune_socket;
use super::share_frames::{self, json};
use super::share_identity::ShareIdentity;
use super::share_networks::{
    network_adapters, network_classifier, AdapterInfo, PeerNetwork, RateLimit, RefusalLog,
};
use super::share_protocol::{self, DISCOVERY_PORT, DISCOVERY_QUERY, LAST_SERVICE_PORT, MAX_DISCOVERY_REPLY, SERVICE_PORT};
use super::share_stores::ShareServerStore;
use super::tls::{self, TlsChannel};
use super::tuner_arbiter::{
    ArbiterDecision, ArbiterService, ArbiterViewer, SlotMove, SlotReserved, TunerAction, TunerActionKind, TunerArbiter,
    WatchOutcome, LOCAL_VIEWER,
};
use super::{lock, Cancel, Event, Log};

#[derive(Debug, Clone)]
pub struct ShareServerOptions {
    /// The first TCP port tried; the next free up to `last_service_port` otherwise.
    pub service_port: u16,
    pub last_service_port: u16,
    pub discovery_port: u16,
    pub run_discovery: bool,
    /// Only the tests: both ends on 127.0.0.1.
    pub allow_loopback: bool,
    /// One fixed deadline from accept to hello: not moved by pings or bytes,
    /// paused only while the prompt is shown.
    pub hello_deadline: Duration,
    /// Connections without a hello, in all.
    pub max_unauthenticated: i32,
    /// Connection caps: from one address, and in all.
    pub max_per_address: i32,
    pub max_connections: i32,
    /// Accept rate: new connections a second per address (burst) and in all (burst).
    pub accept_rate: f64,
    pub accept_burst: f64,
    pub accept_rate_total: f64,
    pub accept_burst_total: f64,
    /// Only the tests: which network a loopback peer stands in for (with `allow_loopback`).
    pub loopback_as: PeerNetwork,
    /// Only the tests: the listener takes 127.0.0.1 alone (port 0: any free one).
    pub loopback_only: bool,
}

impl Default for ShareServerOptions {
    fn default() -> Self {
        Self {
            service_port: SERVICE_PORT,
            last_service_port: LAST_SERVICE_PORT,
            discovery_port: DISCOVERY_PORT,
            run_discovery: true,
            allow_loopback: false,
            hello_deadline: Duration::from_secs(15),
            max_unauthenticated: 8,
            max_per_address: 4,
            max_connections: 32,
            accept_rate: 2.0,
            accept_burst: 5.0,
            accept_rate_total: 20.0,
            accept_burst_total: 40.0,
            loopback_as: PeerNetwork::Local,
            loopback_only: false,
        }
    }
}

/// A connected client as the settings page lists it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShareSessionInfo {
    pub client_id: String,
    pub name: String,
    pub address: String,
    pub watching: Option<String>,
    pub slot: i32,
    pub dropped_frames: i64,
}

/// A rate-limit table past this many addresses is pruned (many IPv6 addresses).
const MAX_TRACKED_ADDRESSES: usize = 4096;

/// Stream frames queued for one client at most, whatever the measured rate.
const MAX_QUEUED_STREAM: i64 = 32 << 20;

type Book = HashMap<IpAddr, Vec<Instant>>;

#[derive(Default)]
struct State {
    sessions: Vec<Arc<Session>>,
    pair_attempts: Book,
    hello_failures: Book,
    violations: Book,
    blocked: HashMap<IpAddr, Instant>,
    unauthenticated: HashMap<IpAddr, i32>,
    per_address: HashMap<IpAddr, i32>,
    unauthenticated_total: i32,
    connections: i32,
    prompt: Option<Arc<PairingPrompt>>,
}

/// Which book [`Server::count`] keeps.
#[derive(Clone, Copy)]
enum Tally {
    PairAttempts,
    HelloFailures,
    Violations,
}

pub(crate) struct Server {
    options: ShareServerOptions,
    identity: ShareIdentity,
    store: Arc<ShareServerStore>,
    backend: Arc<dyn ShareBackend>,
    source: Arc<dyn ShareStreamSource>,
    log: Log,
    tls_config: Arc<ServerConfig>,
    stop: Cancel,
    stopped: AtomicBool,
    /// Held while the receiver is being driven: one change at a time. Taken before `state`.
    gate: Mutex<TunerArbiter>,
    state: Mutex<State>,
    pumps: Mutex<HashMap<i32, Arc<SlotPump>>>,
    viewers: Mutex<Arc<Vec<ArbiterViewer>>>,
    carrier_held: AtomicBool,
    slot_reserved: Arc<Mutex<SlotReserved>>,
    /// When the pairing window closes, on the monotonic clock.
    pairing_until: Mutex<Option<Instant>>,
    port: AtomicU16,
    accept_rate: RateLimit,
    discovery_rate: RateLimit,
    refused: RefusalLog,
    last_refusal_log: Mutex<Option<Instant>>,
    pairing_requested: Event<Arc<PairingPrompt>>,
    paired: Event<str>,
    changed: Event<()>,
}

/// Every limit, bucket, ban and window runs on the monotonic clock; the wall
/// clock set back (or forward) must neither lock everyone out nor lift a ban.
fn now() -> Instant {
    Instant::now()
}

fn loopback_adapter() -> AdapterInfo {
    AdapterInfo::loopback()
}

impl Server {
    fn log(&self, message: &str) {
        (self.log)(message);
    }

    fn arbiter(&self) -> MutexGuard<'_, TunerArbiter> {
        lock(&self.gate)
    }

    fn device_name(&self) -> String {
        share_protocol::clean_name(&self.backend.device_name())
    }

    fn pairing_open(&self) -> bool {
        lock(&self.pairing_until).is_some_and(|until| now() < until)
    }

    fn sessions(&self) -> Vec<Arc<Session>> {
        lock(&self.state).sessions.clone()
    }

    fn session_of(&self, client_id: &str, watching: bool) -> Option<Arc<Session>> {
        lock(&self.state)
            .sessions
            .iter()
            .find(|s| {
                let info = s.info();
                info.client_id.as_deref() == Some(client_id) && (!watching || info.watching.is_some())
            })
            .cloned()
    }

    /// Under the gate: the copy `viewers` hands out.
    fn publish_viewers(&self, arbiter: &TunerArbiter) {
        self.carrier_held.store(arbiter.carrier().is_some(), Ordering::SeqCst);
        *lock(&self.viewers) = Arc::new(arbiter.viewers());
    }

    /// Under the gate: the sessions the receiver was taken from stop, told why.
    fn take_from(&self, clients: &[String]) {
        for id in clients {
            let Some(session) = self.session_of(id, true) else { continue };
            self.log(&format!("share: {} let go: this PC took the receiver", session.name()));
            session.set_watching(None, -1);
            session.send_control(&json! { "t" => "ended", "code" => "taken" });
        }
    }

    fn release_session(self: &Arc<Self>, session: &Arc<Session>) {
        let mut arbiter = self.arbiter();
        let info = session.info();
        let (Some(client_id), Some(_)) = (info.client_id, info.watching) else { return };
        let decision = arbiter.release(&client_id);
        session.set_watching(None, -1);
        session.drop_stream();
        self.apply_release(&mut arbiter, &decision);
    }

    fn apply_release(self: &Arc<Self>, arbiter: &mut TunerArbiter, decision: &ArbiterDecision) {
        if !decision.actions.is_empty() {
            self.backend.apply(&decision.actions);
        }
        self.after_change(arbiter, &decision.moves);
    }

    /// Under the gate: the pumps follow the slots, and anyone moved is told.
    fn after_change(self: &Arc<Self>, arbiter: &TunerArbiter, moves: &[SlotMove]) {
        for moved in moves {
            if moved.viewer_id == LOCAL_VIEWER {
                self.backend.local_slot_moved(moved.slot);
                continue;
            }
            let Some(session) = self.session_of(&moved.viewer_id, true) else { continue };
            let Some(watching) = session.info().watching else { continue };
            session.set_slot(moved.slot);
            self.log(&format!("share: {} now has the receiver (slot {})", session.name(), moved.slot));
            session.send_control(&json! { "t" => "watching", "key" => watching.key.as_str(), "slot" => moved.slot });
        }
        self.sync_pumps();
        self.publish_viewers(arbiter);
        self.changed.raise(&());
    }

    // --- rate limits ---

    fn is_blocked(&self, address: IpAddr) -> bool {
        let mut state = lock(&self.state);
        if state.blocked.get(&address).is_some_and(|until| *until > now()) {
            return true;
        }
        state.blocked.remove(&address);
        false
    }

    /// At most `limit` in `window`; true while under it (and counts this one).
    fn count(&self, tally: Tally, address: IpAddr, limit: usize, window: Duration) -> bool {
        let mut state = lock(&self.state);
        let book = match tally {
            Tally::PairAttempts => &mut state.pair_attempts,
            Tally::HelloFailures => &mut state.hello_failures,
            Tally::Violations => &mut state.violations,
        };
        let at = now();
        let times = book.entry(address).or_default();
        times.retain(|t| at.duration_since(*t) <= window);
        times.push(at);
        let under = times.len() <= limit;
        prune(book, at, window);
        under
    }

    /// 5 wrong hellos in 10 minutes: the address is banned.
    fn hello_failed(&self, address: IpAddr, network: PeerNetwork) {
        if !self.count(Tally::HelloFailures, address, 4, Duration::from_secs(600)) {
            self.ban(address, network, "5 wrong devices");
        }
    }

    /// 3 protocol violations in 10 minutes: the address is banned.
    fn violation(&self, address: IpAddr, network: PeerNetwork) {
        if !self.count(Tally::Violations, address, 2, Duration::from_secs(600)) {
            self.ban(address, network, "3 protocol violations");
        }
    }

    /// 10 minutes, 1 hour for an internet peer; at most 4096 addresses kept.
    fn ban(&self, address: IpAddr, network: PeerNetwork, why: &str) {
        let length = if network == PeerNetwork::Internet { Duration::from_secs(3600) } else { Duration::from_secs(600) };
        {
            let mut state = lock(&self.state);
            let at = now();
            state.blocked.insert(address, at + length);
            if state.blocked.len() > MAX_TRACKED_ADDRESSES {
                state.blocked.retain(|_, until| *until > at);
                let over = state.blocked.len().saturating_sub(MAX_TRACKED_ADDRESSES);
                if over > 0 {
                    let mut early: Vec<_> = state.blocked.iter().map(|(a, u)| (*u, *a)).collect();
                    early.sort();
                    for (_, address) in early.into_iter().take(over) {
                        state.blocked.remove(&address);
                    }
                }
            }
        }
        self.log(&format!("share: {address} is refused for {} minutes ({why})", length.as_secs() / 60));
    }

    // --- the stream ---

    /// Under the gate: one pump for every slot someone remote watches, and none for the others.
    fn sync_pumps(self: &Arc<Self>) {
        let wanted: HashSet<i32> = lock(&self.state)
            .sessions
            .iter()
            .filter_map(|s| {
                let info = s.info();
                (info.watching.is_some() && info.slot >= 0).then_some(info.slot)
            })
            .collect();

        let mut pumps = lock(&self.pumps);
        let gone: Vec<i32> = pumps.keys().filter(|slot| !wanted.contains(slot)).copied().collect();
        for slot in gone {
            if let Some(pump) = pumps.remove(&slot) {
                pump.dispose();
            }
        }
        for slot in wanted {
            if pumps.contains_key(&slot) {
                continue;
            }
            match SlotPump::start(self, self.source.as_ref(), slot) {
                Ok(pump) => {
                    pumps.insert(slot, pump);
                }
                Err(e) => self.log(&format!("share: slot {slot}'s output cannot be read: {e}")),
            }
        }
    }

    pub(crate) fn deliver(&self, slot: i32, frame: Arc<[u8]>, bytes_per_second: i64) {
        // Two seconds of this stream, clamped to 512 KiB..32 MiB: the rate is measured on a loopback port any
        // local process can flood, so one slow client must not hold gigabytes.
        let limit = (2 * bytes_per_second).clamp(512 * 1024, MAX_QUEUED_STREAM);
        let state = lock(&self.state);
        for session in &state.sessions {
            if session.carries(slot) {
                session.send_stream(&frame, limit);
            }
        }
    }

    // --- connections ---

    fn accept_loop(self: &Arc<Self>, listener: TcpListener) {
        while !self.stop.is_cancelled() {
            let (stream, peer) = match listener.accept() {
                Ok(accepted) => accepted,
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                    self.stop.wait(Duration::from_millis(25));
                    continue;
                }
                Err(_) => {
                    self.stop.wait(Duration::from_millis(25));
                    continue;
                }
            };
            let _ = stream.set_nonblocking(false);
            self.admit(stream, share_protocol::unmap(peer.ip()));
        }
    }

    fn admit(self: &Arc<Self>, stream: TcpStream, address: IpAddr) {
        // Admission checks, in order, before TLS costs anything:
        // 1. the peer's network is one of the chosen ones;
        let local = stream.local_addr().map(|a| share_protocol::unmap(a.ip())).unwrap_or(IpAddr::V4(Ipv4Addr::UNSPECIFIED));
        let arrived =
            if address.is_loopback() { Some(loopback_adapter()) } else { network_adapters::for_local_address(local) };
        let (network, accepted, why) = network_classifier::classify(
            address,
            arrived.as_ref(),
            &self.store.networks(),
            self.options.allow_loopback,
            self.options.loopback_as,
        );
        if !accepted {
            return self.refuse(stream, address, &why);
        }

        // Counted by address; an internet IPv6 peer by its /64 (it could take a new address each time).
        let key = network_classifier::limit_key(address, network);

        // 2. the address is not banned;
        if self.is_blocked(key) {
            return self.refuse(stream, address, "banned for now");
        }

        // 3. the accept rate, per address and in all;
        if !self.accept_rate.try_take(key) {
            return self.refuse(stream, address, "too many new connections a second");
        }

        // 4. the caps: per address, not yet past hello, in all.
        let refusal = {
            let mut state = lock(&self.state);
            if state.connections >= self.options.max_connections {
                Some("too many connections")
            } else if state.per_address.get(&key).copied().unwrap_or(0) >= self.options.max_per_address {
                Some("too many connections from this address")
            } else if state.unauthenticated_total >= self.options.max_unauthenticated {
                Some("too many connections without a hello")
            } else {
                state.connections += 1;
                *state.per_address.entry(key).or_default() += 1;
                *state.unauthenticated.entry(key).or_default() += 1;
                state.unauthenticated_total += 1;
                None
            }
        };
        if let Some(refusal) = refusal {
            return self.refuse(stream, address, refusal);
        }

        // 5. the fixed 15 s deadline runs from here (run_connection).
        let via = if network == PeerNetwork::Local { why } else { "internet".to_string() };
        self.log(&format!("share: connection from {address} ({via})"));
        let admission = Admission::new(self, key);
        let server = self.clone();
        thread::spawn(move || server.run_connection(stream, address, local, key, admission, network, via));
    }

    /// Closed at once, nothing read or written; counted for the Sharing page, logged at most once a second.
    fn refuse(&self, stream: TcpStream, address: IpAddr, why: &str) {
        drop(stream);
        self.refused.add(address);
        let mut last = lock(&self.last_refusal_log);
        if last.is_none_or(|at| at.elapsed() >= Duration::from_secs(1)) {
            *last = Some(Instant::now());
            drop(last);
            self.log(&format!("share: refused {address}: {why}"));
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn run_connection(
        self: Arc<Self>,
        stream: TcpStream,
        address: IpAddr,
        local: IpAddr,
        key: IpAddr,
        admission: Admission,
        network: PeerNetwork,
        via: String,
    ) {
        tune_socket(&stream);
        let channel = match ServerConnection::new(self.tls_config.clone())
            .map_err(io::Error::other)
            .and_then(|conn| TlsChannel::new(stream, Connection::Server(conn)))
        {
            Ok(channel) => channel,
            Err(e) => {
                self.log(&format!("share: TLS with {address} failed: {e}"));
                admission.close();
                return;
            }
        };

        // The deadline closes the connection itself: a stalled handshake, a
        // client pinging without a hello, a pairing that never finishes.
        let deadline = {
            let (closing, log, seconds) = (channel.clone(), self.log.clone(), self.options.hello_deadline.as_secs_f64());
            HelloDeadline::start(self.options.hello_deadline, move || {
                log(&format!("share: {address} said no hello within {seconds:.0} s; closing"));
                closing.close();
            })
        };

        let mut session = None;
        let result = self.serve(&channel, address, local, key, &deadline, admission.clone(), network, &via, &mut session);
        if let Err(e) = result {
            if session.is_none() {
                if !deadline.expired() {
                    self.log(&format!("share: TLS with {address} failed: {e}"));
                }
            } else if share_frames::is_protocol_error(&e) {
                // A broken frame, an oversize message, the wrong first message: a violation.
                self.log(&format!("share: {address} broke the protocol: {e}"));
                self.violation(key, network);
            } else if !(e.is::<io::Error>() || e.is::<rustls::Error>()) {
                self.log(&format!("share: session with {address} failed: {e}"));
            } else {
                self.log(&format!("share: the connection with {address} broke: {e}"));
            }
        }

        // The deadline passing before hello is a protocol violation; connections
        // that only sit there would otherwise hold the caps for everyone, never banned.
        if deadline.expired() {
            self.violation(key, network);
        }
        deadline.disarm();
        admission.close();
        match session {
            Some(session) => {
                self.release_session(&session);
                lock(&self.state).sessions.retain(|s| !Arc::ptr_eq(s, &session));
                session.dispose();
                let name = session.name();
                let shown = if name.is_empty() { address.to_string() } else { name };
                self.log(&format!("share: {shown} disconnected"));
                self.changed.raise(&());
            }
            None => channel.close(),
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn serve(
        self: &Arc<Self>,
        channel: &Arc<TlsChannel>,
        address: IpAddr,
        local: IpAddr,
        key: IpAddr,
        deadline: &Arc<HelloDeadline>,
        admission: Admission,
        network: PeerNetwork,
        via: &str,
        session: &mut Option<Arc<Session>>,
    ) -> anyhow::Result<()> {
        // In short steps, so a server stopping is seen; the deadline closes a stalled one.
        loop {
            match channel.handshake(Some(Instant::now() + Duration::from_millis(250))) {
                Ok(()) => break,
                Err(e) if e.kind() == io::ErrorKind::TimedOut && !self.stop.is_cancelled() => continue,
                Err(e) => return Err(e.into()),
            }
        }

        // TLS 1.3, or TLS 1.2 with one of three suites; anything else closes before any frame.
        let (version, suite) = channel.negotiated();
        if !share_protocol::tls_acceptable(version, suite) {
            self.log(&format!("share: refused {address}: {version:?} with {suite:?} is not allowed"));
            return Ok(());
        }

        let created = Session::new(self, channel.clone(), address, key, local, via, deadline.clone(), admission, network);
        lock(&self.state).sessions.push(created.clone());
        *session = Some(created.clone());
        created.run()
    }

    // --- discovery ---

    fn discovery_loop(self: &Arc<Self>, socket: UdpSocket) {
        let mut buffer = [0u8; 2048];
        while !self.stop.is_cancelled() {
            let arrival = match sockets::receive(&socket, &mut buffer, Duration::from_millis(250)) {
                Ok(Some(arrival)) => arrival,
                Ok(None) => continue,
                Err(_) => {
                    self.stop.wait(Duration::from_millis(50));
                    continue;
                }
            };

            // Exactly the query, from a peer of the chosen local network, at most 5 a second each and 50 in all.
            if &buffer[..arrival.length] != DISCOVERY_QUERY.as_bytes() {
                continue;
            }
            let from = share_protocol::unmap(arrival.from.ip());
            // A broadcast's destination is no address of ours: the adapter is found by the interface it came in on.
            let arrived = if from.is_loopback() {
                Some(loopback_adapter())
            } else {
                arrival
                    .local
                    .and_then(network_adapters::for_local_address)
                    .or_else(|| network_adapters::for_interface(arrival.interface))
            };
            let (network, accepted, _) = network_classifier::classify(
                from,
                arrived.as_ref(),
                &self.store.networks(),
                self.options.allow_loopback,
                self.options.loopback_as,
            );
            // Only on an enabled broadcast network (Wi-Fi, Ethernet).
            let broadcast = arrived.as_ref().is_some_and(|a| {
                a.is_broadcast() || (a.kind == super::share_networks::AdapterKind::Loopback && self.options.allow_loopback)
            });
            if !(accepted && network == PeerNetwork::Local && broadcast && self.discovery_rate.try_take(from)) {
                continue;
            }

            let busy = self.carrier_held.load(Ordering::SeqCst) || self.backend.local_exclusive();
            let reply = json! {
                "v" => share_protocol::VERSION,
                "id" => self.store.server_id(),
                "name" => self.device_name(),
                "port" => self.port.load(Ordering::SeqCst),
                "busy" => busy,
                "fp" => &self.identity.fingerprint()[..16],
            };
            let Ok(reply) = serde_json::to_vec(&reply) else { continue };
            if reply.len() > MAX_DISCOVERY_REPLY {
                continue;
            }
            let _ = socket.send_to(&reply, arrival.from);
        }
    }

    fn status_loop(self: &Arc<Self>) {
        let mut ticks = 0u64;
        while !self.stop.wait(Duration::from_secs(1)) {
            ticks += 1;
            if ticks.is_multiple_of(5) {
                self.enforce_networks();
            }

            let watching: Vec<_> = self.sessions().into_iter().filter(|s| s.info().watching.is_some()).collect();
            let mut said: HashMap<String, Option<ShareStatus>> = HashMap::new();
            for session in watching {
                let Some(channel) = session.info().watching else { continue };
                let status = said.entry(channel.key.clone()).or_insert_with(|| self.backend.status(&channel.key));
                if let Some(status) = status {
                    session.send_control(&status.to_json());
                }
            }
        }
    }

    fn flush_loop(self: &Arc<Self>) {
        while !self.stop.wait(Duration::from_millis(5)) {
            let pumps: Vec<_> = lock(&self.pumps).values().cloned().collect();
            for pump in pumps {
                pump.flush_if_due();
            }
        }
    }

    fn enforce_networks(self: &Arc<Self>) {
        let choice = self.store.networks();
        for session in self.sessions() {
            let address = session.address();
            let arrived = if address.is_loopback() {
                Some(loopback_adapter())
            } else {
                network_adapters::for_local_address(session.local())
            };
            let (network, accepted, mut why) = network_classifier::classify(
                address,
                arrived.as_ref(),
                &choice,
                self.options.allow_loopback,
                self.options.loopback_as,
            );
            let client_id = session.info().client_id;
            if accepted && network == session.network() {
                let allowed = match &client_id {
                    None => true,
                    Some(_) if session.network() != PeerNetwork::Internet => true,
                    Some(id) => self.store.find(id).is_some_and(|c| c.allow_outside),
                };
                if allowed {
                    continue;
                }
                why = "no longer allowed to connect from outside".into();
            } else if accepted {
                why = format!("now on {network}, not {}", session.network());
            }

            let name = session.name();
            let shown = if name.is_empty() { address.to_string() } else { name };
            self.log(&format!("share: {shown} closed: {why}"));
            self.release_session(&session);
            if client_id.is_some() {
                session.send_control(&json! { "t" => "ended", "code" => "removed" });
            }
            session.close_after_send();
        }
    }
}

/// Under the state lock: a table of many addresses (IPv6 makes that cheap) is kept small.
fn prune(book: &mut Book, at: Instant, window: Duration) {
    if book.len() <= MAX_TRACKED_ADDRESSES {
        return;
    }
    book.retain(|_, times| times.iter().any(|t| at.duration_since(*t) <= window));
    if book.len() <= MAX_TRACKED_ADDRESSES {
        return;
    }
    // Still too many: the ones heard from longest ago go.
    let mut heard: Vec<_> = book.iter().map(|(a, times)| (times.iter().max().copied(), *a)).collect();
    heard.sort();
    for (_, address) in heard.into_iter().take(book.len() - MAX_TRACKED_ADDRESSES / 2) {
        book.remove(&address);
    }
}

/// A connection counted against the caps: as "without a hello" until it says one, and as a connection until it goes.
#[derive(Clone)]
pub(crate) struct Admission(Arc<AdmissionInner>);

pub(crate) struct AdmissionInner {
    server: std::sync::Weak<Server>,
    address: IpAddr,
    hello: AtomicBool,
    gone: AtomicBool,
}

impl Admission {
    fn new(server: &Arc<Server>, address: IpAddr) -> Self {
        Self(Arc::new(AdmissionInner {
            server: Arc::downgrade(server),
            address,
            hello: AtomicBool::new(false),
            gone: AtomicBool::new(false),
        }))
    }

    /// Hello said: no longer counted as a connection without one.
    pub fn release(&self) {
        if self.0.hello.swap(true, Ordering::SeqCst) {
            return;
        }
        let Some(server) = self.0.server.upgrade() else { return };
        let mut state = lock(&server.state);
        state.unauthenticated_total -= 1;
        match state.unauthenticated.get(&self.0.address).copied() {
            Some(count) if count > 1 => {
                state.unauthenticated.insert(self.0.address, count - 1);
            }
            _ => {
                state.unauthenticated.remove(&self.0.address);
            }
        }
    }

    /// The connection is gone.
    pub fn close(&self) {
        self.release();
        if self.0.gone.swap(true, Ordering::SeqCst) {
            return;
        }
        let Some(server) = self.0.server.upgrade() else { return };
        let mut state = lock(&server.state);
        state.connections -= 1;
        match state.per_address.get(&self.0.address).copied() {
            Some(count) if count > 1 => {
                state.per_address.insert(self.0.address, count - 1);
            }
            _ => {
                state.per_address.remove(&self.0.address);
            }
        }
    }
}

/// The sharing server. Dropping it does not stop it: call [`ShareServer::stop`].
pub struct ShareServer(Arc<Server>);

impl ShareServer {
    pub fn new(
        options: ShareServerOptions,
        identity: ShareIdentity,
        store: Arc<ShareServerStore>,
        backend: Arc<dyn ShareBackend>,
        source: Arc<dyn ShareStreamSource>,
        log: Option<Log>,
    ) -> anyhow::Result<Self> {
        let tls_config = tls::server_config(identity.certified_key())?;
        let slot_reserved: Arc<Mutex<SlotReserved>> = Arc::new(Mutex::new(Arc::new(|_| false)));
        let mut arbiter = TunerArbiter::new();
        let reserved = slot_reserved.clone();
        arbiter.slot_reserved = Arc::new(move |slot| {
            let check = lock(&reserved).clone();
            check(slot)
        });
        let accept_rate = RateLimit::new(
            options.accept_rate,
            options.accept_burst,
            options.accept_rate_total,
            options.accept_burst_total,
        );
        Ok(Self(Arc::new(Server {
            options,
            identity,
            store,
            backend,
            source,
            log: log.unwrap_or_else(super::no_log),
            tls_config,
            stop: Cancel::new(),
            stopped: AtomicBool::new(false),
            gate: Mutex::new(arbiter),
            state: Mutex::new(State::default()),
            pumps: Mutex::new(HashMap::new()),
            viewers: Mutex::new(Arc::new(Vec::new())),
            carrier_held: AtomicBool::new(false),
            slot_reserved,
            pairing_until: Mutex::new(None),
            port: AtomicU16::new(0),
            accept_rate,
            discovery_rate: RateLimit::new(5.0, 5.0, 50.0, 50.0),
            refused: RefusalLog::default(),
            last_refusal_log: Mutex::new(None),
            pairing_requested: Event::default(),
            paired: Event::default(),
            changed: Event::default(),
        })))
    }

    /// The TCP port listened on, once started.
    pub fn port(&self) -> u16 {
        self.0.port.load(Ordering::SeqCst)
    }

    pub fn fingerprint(&self) -> &str {
        self.0.identity.fingerprint()
    }

    /// "Refused in the last hour: n (last from address)".
    pub fn refusals(&self) -> (usize, Option<String>) {
        self.0.refused.last_hour()
    }

    /// Raised on a pairing request while the window is open; answer it with allow or deny.
    pub fn on_pairing_requested(&self, handler: impl Fn(&Arc<PairingPrompt>) + Send + Sync + 'static) {
        self.0.pairing_requested.subscribe(handler);
    }

    /// Raised when a pairing ended with a new device stored.
    pub fn on_paired(&self, handler: impl Fn(&str) + Send + Sync + 'static) {
        self.0.paired.subscribe(handler);
    }

    /// Sessions, viewers or the pairing window changed (any thread).
    pub fn on_changed(&self, handler: impl Fn(&()) + Send + Sync + 'static) {
        self.0.changed.subscribe(handler);
    }

    /// Engine slots the server's own multi-channel window holds; not handed out.
    pub fn set_slot_reserved(&self, reserved: SlotReserved) {
        *lock(&self.0.slot_reserved) = reserved;
    }

    pub fn pairing_open(&self) -> bool {
        self.0.pairing_open()
    }

    /// For the page's "m:ss left": the monotonic close time as a wall-clock moment.
    pub fn pairing_until(&self) -> Option<DateTime<Utc>> {
        let until = (*lock(&self.0.pairing_until))?;
        let left = until.checked_duration_since(now())?;
        Some(Utc::now() + chrono::Duration::from_std(left).ok()?)
    }

    pub fn start(&self) -> anyhow::Result<()> {
        let server = &self.0;
        let edge_restricted = !server.store.networks().internet;
        let mut listener = None;
        for port in server.options.service_port..=server.options.last_service_port {
            if let Ok(socket) = sockets::listen(port, edge_restricted, server.options.loopback_only) {
                let bound = socket.local_addr().map(|a| a.port()).unwrap_or(port);
                server.port.store(bound, Ordering::SeqCst);
                listener = Some(socket);
                break;
            }
        }
        let Some(listener) = listener else {
            return Err(io::Error::from(io::ErrorKind::AddrInUse).into());
        };
        listener.set_nonblocking(true)?;
        server.log(&format!(
            "share: listening on TCP {}, fingerprint {}",
            self.port(),
            &server.identity.fingerprint()[..16]
        ));
        let accepting = server.clone();
        thread::spawn(move || accepting.accept_loop(listener));
        let status = server.clone();
        thread::spawn(move || status.status_loop());
        let flushing = server.clone();
        thread::spawn(move || flushing.flush_loop());

        if server.options.run_discovery {
            match sockets::discovery(server.options.discovery_port) {
                Ok(socket) => {
                    let discovering = server.clone();
                    thread::spawn(move || discovering.discovery_loop(socket));
                }
                Err(e) => server.log(&format!(
                    "share: discovery port {} unavailable ({e}); clients must be told the address",
                    server.options.discovery_port
                )),
            }
        }
        Ok(())
    }

    /// "Add a device": pairing requests are taken for two minutes.
    pub fn open_pairing_window(&self) {
        *lock(&self.0.pairing_until) = Some(now() + share_protocol::PAIRING_WINDOW);
        self.0.log("share: pairing window open for 2 minutes");
        self.0.changed.raise(&());
    }

    pub fn close_pairing_window(&self) {
        *lock(&self.0.pairing_until) = None;
        let prompt = lock(&self.0.state).prompt.clone();
        if let Some(prompt) = prompt {
            prompt.end();
        }
        self.0.changed.raise(&());
    }

    pub fn sessions(&self) -> Vec<ShareSessionInfo> {
        let state = lock(&self.0.state);
        state
            .sessions
            .iter()
            .filter_map(|s| {
                let info = s.info();
                Some(ShareSessionInfo {
                    client_id: info.client_id?,
                    name: info.name,
                    address: s.address().to_string(),
                    watching: info.watching.map(|c| c.key),
                    slot: info.slot,
                    dropped_frames: s.dropped_frames(),
                })
            })
            .collect()
    }

    /// Who watches through the server, the server's own player included. A copy taken at
    /// each change: the gate may be held while the receiver is being driven on the window's
    /// thread, which must never wait for it.
    pub fn viewers(&self) -> Arc<Vec<ArbiterViewer>> {
        lock(&self.0.viewers).clone()
    }

    /// The guide the receiver read, to the clients watching (each gets what it has not had).
    pub fn send_guide(&self, entries: &[crate::share::share_backend::ShareGuideEntry]) {
        let sessions: Vec<_> = lock(&self.0.state).sessions.iter().cloned().collect();
        for session in sessions {
            session.send_guide(entries);
        }
    }

    /// A paired client is connected, watching or not.
    pub fn has_clients(&self) -> bool {
        lock(&self.0.state).sessions.iter().any(|s| s.info().client_id.is_some())
    }

    /// A remote client is watching now.
    pub fn has_remote_viewers(&self) -> bool {
        lock(&self.0.state).sessions.iter().any(|s| s.info().watching.is_some())
    }

    /// Whether an address is banned now (the tests read it).
    pub fn is_banned(&self, address: IpAddr) -> bool {
        self.0.is_blocked(address)
    }

    /// The server's own player asks for a service, as a client would (rule 3 applies to it
    /// too). A TuneMain or SetMain of that service in the answer is left to the caller;
    /// everything else has been carried out.
    pub fn request_local(&self, service: &ArbiterService, local_name: &str) -> ArbiterDecision {
        let server = &self.0;
        let mut arbiter = server.arbiter();
        if server.stopped.load(Ordering::SeqCst) {
            return ArbiterDecision {
                outcome: WatchOutcome::Watching,
                slot: 0,
                by: String::new(),
                actions: vec![TunerAction { kind: TunerActionKind::TuneMain, service: Some(service.clone()), engine_slot: -1 }],
                moves: Vec::new(),
                taken: Vec::new(),
            };
        }

        // Rule 3: the server's own user may always change channel; clients it takes from are told.
        let decision = arbiter.preempt(LOCAL_VIEWER, local_name, service);
        server.take_from(&decision.taken);

        // The window tunes its own service on the main slot itself (TUNE then CHANNEL; the engine skips a TUNE
        // to the carrier it already streams).
        let others: Vec<TunerAction> = decision
            .actions
            .iter()
            .filter(|a| {
                !(matches!(a.kind, TunerActionKind::TuneMain | TunerActionKind::SetMain)
                    && a.service.as_ref() == Some(service))
            })
            .cloned()
            .collect();
        if !others.is_empty() && !server.backend.apply(&others) {
            server.log("share: the receiver did not take the commands for this PC's channel");
        }
        server.after_change(&arbiter, &decision.moves);
        decision
    }

    /// A search, the operator's list or the multi-channel window takes the receiver:
    /// every client gets `ended` / `taken`. The number taken.
    pub fn take_all(&self) -> usize {
        let server = &self.0;
        let mut arbiter = server.arbiter();
        let decision = arbiter.take_all();
        server.take_from(&decision.taken);
        if !decision.actions.is_empty() {
            server.backend.apply(&decision.actions);
        }
        server.after_change(&arbiter, &[]);
        decision.taken.len()
    }

    /// The server's own player stops watching the satellite; an owner's carrier goes to the next viewer.
    pub fn release_local(&self) {
        let server = &self.0;
        let mut arbiter = server.arbiter();
        if arbiter.viewer(LOCAL_VIEWER).is_none() {
            return;
        }
        let decision = arbiter.release(LOCAL_VIEWER);
        // Letting the carrier go when nobody is left is the window's own business.
        let actions: Vec<_> = decision.actions.iter().filter(|a| a.kind != TunerActionKind::Stop).cloned().collect();
        if !actions.is_empty() {
            server.backend.apply(&actions);
        }
        server.after_change(&arbiter, &decision.moves);
    }

    /// The receiver went away: every stream ends with `ended` and `code`.
    pub fn end_all(&self, code: &str) {
        let server = &self.0;
        {
            let mut arbiter = server.arbiter();
            let watching: Vec<_> = server.sessions().into_iter().filter(|s| s.info().watching.is_some()).collect();
            for session in watching {
                if let Some(id) = session.info().client_id {
                    arbiter.release(&id);
                }
                session.set_watching(None, -1);
                session.send_control(&json! { "t" => "ended", "code" => code });
            }
            if arbiter.viewer(LOCAL_VIEWER).is_none() {
                arbiter.clear();
            }
            server.sync_pumps();
            server.publish_viewers(&arbiter);
        }
        server.changed.raise(&());
    }

    /// Removes a paired device: its session, if any, ends at once with `ended` / `removed`.
    pub fn remove_device(&self, client_id: &str) {
        let server = &self.0;
        server.store.remove(client_id);
        server.log("share: a paired device was removed");
        if let Some(session) = server.session_of(client_id, false) {
            server.release_session(&session);
            session.send_control(&json! { "t" => "ended", "code" => "removed" });
            session.close_after_send();
        }
        server.changed.raise(&());
    }

    /// Network settings take effect at once: every session is classified again as at
    /// accept, and those no longer allowed end (`ended` / `removed`) and close. Run every
    /// few seconds, and by the settings after a change.
    pub fn enforce_networks(&self) {
        self.0.enforce_networks();
    }

    /// Says goodbye to every client, lets the extra slots and the carrier go, and stops.
    pub fn stop(&self) {
        let server = &self.0;
        if server.stopped.swap(true, Ordering::SeqCst) {
            return;
        }
        let prompt = lock(&server.state).prompt.clone();
        if let Some(prompt) = prompt {
            prompt.end();
        }

        for session in server.sessions() {
            let info = session.info();
            if info.client_id.is_some() && info.watching.is_some() {
                session.send_control(&json! { "t" => "ended", "code" => "server_stopped" });
            }
            session.close_after_send();
        }

        // Up to a second for the goodbyes to go out.
        let started = Instant::now();
        while started.elapsed() < Duration::from_secs(1) && !lock(&server.state).sessions.is_empty() {
            thread::sleep(Duration::from_millis(50));
        }

        server.stop.cancel();
        for session in server.sessions() {
            session.end();
        }
        {
            let mut arbiter = server.arbiter();
            let local_slot = arbiter.viewer(LOCAL_VIEWER).map(|v| v.slot);
            let mut slots: Vec<i32> = arbiter
                .viewers()
                .iter()
                .filter(|v| v.slot > 0 && v.id != LOCAL_VIEWER)
                .map(|v| v.slot)
                .filter(|slot| local_slot != Some(*slot))
                .collect();
            slots.dedup();
            let mut clear: Vec<TunerAction> = Vec::new();
            for slot in slots {
                if !clear.iter().any(|a| a.engine_slot == slot - 1) {
                    clear.push(TunerAction { kind: TunerActionKind::ClearExtra, service: None, engine_slot: slot - 1 });
                }
            }
            if local_slot.is_none() && arbiter.carrier().is_some() {
                clear.push(TunerAction { kind: TunerActionKind::Stop, service: None, engine_slot: -1 });
            }
            if !clear.is_empty() {
                server.backend.apply(&clear);
            }
            arbiter.clear();
            server.publish_viewers(&arbiter);
        }

        let pumps: Vec<_> = lock(&server.pumps).drain().map(|(_, pump)| pump).collect();
        for pump in pumps {
            pump.dispose();
        }
        server.log("share: server stopped");
    }
}

#[cfg(test)]
mod tests;
