//! The client's half: discovery, the TLS connection with the pinned
//! certificate, pairing and a session with a paired server.

use std::fmt;
use std::io;
use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpStream, ToSocketAddrs, UdpSocket};
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use rustls::pki_types::ServerName;
use rustls::{ClientConnection, Connection};
use serde_json::Value;

use super::share_backend::{guide_from_message, ShareGuideEntry, ShareStatus};
use super::share_frames::{self, is_protocol_error, json, protocol_error, FrameReader, JsonObject};
use super::share_networks::network_adapters;
use super::share_protocol::{
    self, CONTROL_FRAME, DISCOVERY_QUERY, EXTRA_SLOTS, IDLE_TIMEOUT, MAX_DISCOVERY_REPLY, MAX_FRAME,
    PACKETS_PER_DATAGRAM, PAIRING_WINDOW, PING_INTERVAL, SOCKET_BUFFER, STREAM_FRAME, TS_PACKET, VERSION,
};
use super::share_stores::{channels_from_json, PairedServer, ShareChannel};
use super::share_tune::TuneTarget;
use super::tls::{self, Seen, TlsChannel, TlsReader};
use super::{lock, Cancel, Event, Log, Slot};

/// A server that answered discovery. A hint only: TLS and pairing are the real check.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiscoveredServer {
    pub id: String,
    pub name: String,
    pub host: String,
    pub port: u16,
    pub busy: bool,
    pub fingerprint_prefix: String,
}

/// Client side of discovery.
pub mod share_discovery {
    use super::*;

    /// Broadcasts `ALPTRA-TUNER?1` (255.255.255.255 and each interface's directed
    /// broadcast) three times 300 ms apart and gathers the answers.
    pub fn discover(listen: Duration, port: u16, also_ask: &[IpAddr], cancel: Option<&Cancel>) -> Vec<DiscoveredServer> {
        let Ok(socket) = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)) else { return Vec::new() };
        let _ = socket.set_broadcast(true);
        let _ = socket.set_read_timeout(Some(Duration::from_millis(50)));
        let socket = Arc::new(socket);

        let mut targets: Vec<IpAddr> = vec![IpAddr::V4(Ipv4Addr::BROADCAST)];
        targets.extend(network_adapters::directed_broadcasts().into_iter().map(IpAddr::V4));
        targets.extend(also_ask.iter().copied());
        let mut distinct = Vec::new();
        for target in targets {
            if !distinct.contains(&target) {
                distinct.push(target);
            }
        }

        let until = Instant::now() + listen + Duration::from_millis(600);
        let done = Arc::new(Cancel::new());
        let sending = {
            let (socket, done) = (socket.clone(), done.clone());
            thread::spawn(move || {
                for _ in 0..3 {
                    for target in &distinct {
                        let address = match target {
                            IpAddr::V4(v4) => SocketAddr::from((*v4, port)),
                            IpAddr::V6(_) => continue,
                        };
                        let _ = socket.send_to(DISCOVERY_QUERY.as_bytes(), address);
                    }
                    if done.wait(Duration::from_millis(300)) {
                        return;
                    }
                }
            })
        };

        let mut found: Vec<DiscoveredServer> = Vec::new();
        let mut buffer = [0u8; 2048];
        while Instant::now() < until && !cancel.is_some_and(Cancel::is_cancelled) {
            match socket.recv_from(&mut buffer) {
                Ok((received, from)) => {
                    if received <= MAX_DISCOVERY_REPLY {
                        if let Some(server) = parse(&buffer[..received], from.ip()) {
                            found.retain(|s| s.id != server.id);
                            found.push(server);
                        }
                    }
                }
                Err(e) if matches!(e.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut) => {}
                // A port that answered "unreachable" to an earlier datagram says nothing.
                Err(e) if e.kind() == io::ErrorKind::ConnectionReset => {}
                Err(_) => break,
            }
        }
        done.cancel();
        let _ = sending.join();
        found.sort_by_key(|s| s.name.to_lowercase());
        found
    }

    /// An answer of the documented shape, or None (answers of any other shape are ignored).
    pub fn parse(reply: &[u8], from: IpAddr) -> Option<DiscoveredServer> {
        let message = share_frames::parse_control(reply).ok()?;
        let Some(Value::Bool(busy)) = message.get("busy") else { return None };
        if share_frames::number(&message, "v", 0) != VERSION {
            return None;
        }
        let id = share_frames::text(&message, "id");
        let name = share_frames::text(&message, "name");
        let fp = share_frames::text(&message, "fp");
        let port = share_frames::number(&message, "port", 0);
        if !share_protocol::is_server_id(&id)
            || name.is_empty()
            || !(1..=65535).contains(&port)
            || fp.len() != 16
            || !fp.bytes().all(|b| b.is_ascii_hexdigit())
        {
            return None;
        }
        Some(DiscoveredServer {
            id,
            name: share_protocol::clean_name(&name),
            host: share_protocol::unmap(from).to_string(),
            port: port as u16,
            busy: *busy,
            fingerprint_prefix: fp.to_lowercase(),
        })
    }

    /// Whether the paired server itself (its pinned certificate) answers at an
    /// address discovery gave. Discovery is a hint anyone on the network can
    /// answer in a server's name; an address is kept only once this is true.
    pub fn confirm(server: &PairedServer, host: &str, port: u16, cancel: Option<&Cancel>) -> bool {
        match ShareConnection::open(host, port, Some(&server.fingerprint), Duration::from_secs(3), cancel) {
            Ok(connection) => {
                connection.close();
                true
            }
            Err(_) => false,
        }
    }
}

/// Why a client could not get what it asked for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShareFailure {
    None,
    Unreachable,
    /// The certificate is not the pinned one: someone else answers at that address.
    WrongServer,
    PairRefused,
    UnknownDevice,
    ProRequired,
    SharingOff,
    Busy,
    ScrambledBusy,
    UnknownChannel,
    /// `no_receiver`, or any error code this client does not know: as with no receiver.
    NoReceiver,
    Protocol,
    /// The caller gave up (its cancel fired).
    Cancelled,
}

impl fmt::Display for ShareFailure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(self, f)
    }
}

/// Closes a channel when a cancel fires; stops watching when dropped.
struct CloseOnCancel(Option<Arc<AtomicBool>>);

impl CloseOnCancel {
    fn new(channel: &Arc<TlsChannel>, cancel: Option<&Cancel>) -> Self {
        let Some(cancel) = cancel.cloned() else { return Self(None) };
        let done = Arc::new(AtomicBool::new(false));
        let (channel, stop) = (channel.clone(), done.clone());
        thread::spawn(move || {
            while !stop.load(Ordering::SeqCst) {
                if cancel.wait(Duration::from_millis(100)) {
                    channel.close();
                    return;
                }
            }
        });
        Self(Some(done))
    }
}

impl Drop for CloseOnCancel {
    fn drop(&mut self) {
        if let Some(done) = &self.0 {
            done.store(true, Ordering::SeqCst);
        }
    }
}

fn cancelled(cancel: Option<&Cancel>) -> bool {
    cancel.is_some_and(Cancel::is_cancelled)
}

/// Resolves a name within the time left; addresses are tried in the order given.
fn resolve(host: &str, port: u16, until: Instant) -> Option<Vec<SocketAddr>> {
    if let Some(address) = share_protocol::parse_ip(host) {
        return Some(vec![SocketAddr::new(address, port)]);
    }
    let (sender, receiver) = mpsc::channel();
    let name = host.to_string();
    thread::spawn(move || {
        let _ = sender.send((name.as_str(), port).to_socket_addrs().map(|a| a.collect::<Vec<_>>()));
    });
    receiver.recv_timeout(until.saturating_duration_since(Instant::now())).ok()?.ok()
}

fn connect(host: &str, port: u16, until: Instant, cancel: Option<&Cancel>) -> Option<TcpStream> {
    for address in resolve(host, port, until)? {
        let left = until.saturating_duration_since(Instant::now());
        if left.is_zero() || cancelled(cancel) {
            return None;
        }
        if let Ok(stream) = TcpStream::connect_timeout(&address, left) {
            return Some(stream);
        }
    }
    None
}

pub(crate) fn tune_socket(socket: &TcpStream) {
    let _ = socket.set_nodelay(true);
    let tuned = socket2::SockRef::from(socket);
    let _ = tuned.set_send_buffer_size(SOCKET_BUFFER);
    let _ = tuned.set_recv_buffer_size(SOCKET_BUFFER);
}

/// A TLS connection to a server and its frames; the server's certificate pinned or, to pair, remembered.
pub(crate) struct ShareConnection {
    channel: Arc<TlsChannel>,
    reader: Mutex<FrameReader<TlsReader>>,
    fingerprint: String,
}

impl ShareConnection {
    /// Connects; with `pinned` None any certificate is taken (pairing only).
    pub fn open(
        host: &str,
        port: u16,
        pinned: Option<&str>,
        timeout: Duration,
        cancel: Option<&Cancel>,
    ) -> Result<Self, ShareFailure> {
        let until = Instant::now() + timeout;
        let gone = |failure| if cancelled(cancel) { ShareFailure::Cancelled } else { failure };
        // An address, or a name (one a VPN's own name service gives, say).
        let Some(socket) = connect(host, port, until, cancel) else { return Err(gone(ShareFailure::Unreachable)) };
        tune_socket(&socket);

        let seen = Arc::new(Seen::default());
        let config = tls::client_config(pinned, seen.clone()).map_err(|_| ShareFailure::Protocol)?;
        let name = ServerName::try_from(tls::TARGET_HOST).map_err(|_| ShareFailure::Protocol)?;
        let client = ClientConnection::new(config, name).map_err(|_| ShareFailure::Protocol)?;
        let channel = TlsChannel::new(socket, Connection::Client(client)).map_err(|_| gone(ShareFailure::Unreachable))?;
        let watch = CloseOnCancel::new(&channel, cancel);
        if channel.handshake(Some(until)).is_err() {
            channel.close();
            let mismatch = seen.mismatch.load(Ordering::SeqCst);
            return Err(gone(if mismatch { ShareFailure::WrongServer } else { ShareFailure::Unreachable }));
        }
        drop(watch);

        // A TLS version or suite outside the allowed ones closes before any frame.
        let (version, suite) = channel.negotiated();
        if !share_protocol::tls_acceptable(version, suite) {
            channel.close();
            return Err(ShareFailure::Protocol);
        }
        let fingerprint = lock(&seen.fingerprint).clone().unwrap_or_default();
        // Control frames up to 1 MiB: the server's channel list may be that big.
        let reader = Mutex::new(FrameReader::with_limit(channel.reader(), MAX_FRAME - 1));
        Ok(Self { channel, reader, fingerprint })
    }

    pub fn fingerprint(&self) -> &str {
        &self.fingerprint
    }

    pub fn send(&self, message: &JsonObject) -> anyhow::Result<()> {
        let frame = share_frames::control(message)?;
        self.channel.write_all(&frame)?;
        Ok(())
    }

    /// The next control message, stream frames skipped (pairing and hello come before any stream).
    pub fn next_control(&self) -> anyhow::Result<Option<JsonObject>> {
        let mut reader = lock(&self.reader);
        loop {
            match reader.read()? {
                None => return Ok(None),
                Some((CONTROL_FRAME, payload)) => return Ok(Some(share_frames::parse_control(payload)?)),
                Some(_) => continue,
            }
        }
    }

    pub fn close(&self) {
        self.channel.close();
    }
}

/// Client side of pairing.
pub mod share_pairing {
    use super::*;

    /// Asks `host` to pair. `show_fingerprint` gets the certificate's first 16 hex characters, then
    /// `show_code` the six digits once both nonces are known, shown while the server's user compares and answers.
    /// Returns the server to store, or why not.
    pub fn pair(
        host: &str,
        port: u16,
        client_id: &str,
        client_name: &str,
        show_code: impl Fn(&str),
        cancel: Option<&Cancel>,
        show_fingerprint: Option<&dyn Fn(&str)>,
    ) -> Result<PairedServer, ShareFailure> {
        let connection = ShareConnection::open(host, port, None, Duration::from_secs(8), cancel)?;
        if let Some(show) = show_fingerprint {
            show(&connection.fingerprint()[..16]);
        }
        let _watch = CloseOnCancel::new(&connection.channel, cancel);
        connection.channel.set_read_deadline(Some(Instant::now() + PAIRING_WINDOW + Duration::from_secs(15)));
        let result = run(&connection, host, port, client_id, client_name, &show_code);
        connection.close();
        match result {
            Err(_) if cancelled(cancel) => Err(ShareFailure::Cancelled),
            // A fake or broken server: whatever it sent, the pairing fails.
            Err(_) => Err(ShareFailure::PairRefused),
            Ok(outcome) => outcome,
        }
    }

    fn run(
        connection: &ShareConnection,
        host: &str,
        port: u16,
        client_id: &str,
        client_name: &str,
        show_code: &dyn Fn(&str),
    ) -> anyhow::Result<Result<PairedServer, ShareFailure>> {
        let client_nonce = share_protocol::new_nonce();
        // Committed first: the nonce itself goes only once the server's is known.
        connection.send(&json! {
            "t" => "pair",
            "client" => client_id,
            "name" => share_protocol::clean_name(client_name),
            "commit" => share_protocol::commit(&client_nonce),
        })?;

        let mut waits = 0;
        loop {
            let Some(message) = connection.next_control()? else { return Ok(Err(ShareFailure::PairRefused)) };
            match share_frames::kind(&message).as_str() {
                "pair_wait" => {
                    // Exactly one: a second nonce would be a second guess at the code.
                    waits += 1;
                    let nonce = share_protocol::try_hex(&share_frames::text(&message, "nonce"), 16);
                    let Some(server_nonce) = nonce.filter(|_| waits == 1) else { return Ok(Err(ShareFailure::Protocol)) };
                    let code = share_protocol::pairing_code(connection.fingerprint(), &client_nonce, &server_nonce);
                    show_code(&share_protocol::format_code(code));
                    connection.send(&json! { "t" => "pair_nonce", "nonce" => share_protocol::hex(&client_nonce) })?;
                }
                "pair_ok" => {
                    // Only after the one pair_wait whose code was shown.
                    if waits != 1 {
                        return Ok(Err(ShareFailure::Protocol));
                    }
                    let id = share_frames::text(&message, "id");
                    let token = share_frames::text(&message, "token");
                    if !share_protocol::is_server_id(&id) || !(16..=256).contains(&token.encode_utf16().count()) {
                        return Ok(Err(ShareFailure::Protocol));
                    }
                    let name = share_protocol::clean_name(&share_frames::text(&message, "name"));
                    return Ok(Ok(PairedServer::new(&id, &name, connection.fingerprint(), &token, host, port)));
                }
                "error" => return Ok(Err(ShareFailure::PairRefused)),
                "ping" => connection.send(&json! { "t" => "pong" })?,
                "pong" => {}
                // Anything else ends the pairing.
                _ => return Ok(Err(ShareFailure::Protocol)),
            }
        }
    }
}

/// What a watch request came to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WatchReply {
    pub failure: ShareFailure,
    pub slot: i32,
    pub by: String,
}

impl WatchReply {
    pub fn failed(failure: ShareFailure) -> Self {
        Self { failure, slot: -1, by: String::new() }
    }
}

/// Writes a stream to the player's loopback ports: 7 x 188 bytes a
/// datagram, to the main port and its mirror, from the one thread that reads the connection.
pub struct LoopbackStreamWriter {
    sockets: Vec<UdpSocket>,
    datagrams: AtomicU64,
}

impl LoopbackStreamWriter {
    pub fn new(ports: &[u16]) -> io::Result<Self> {
        let mut sockets = Vec::new();
        for &port in ports {
            let socket = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0))?;
            let _ = socket2::SockRef::from(&socket).set_send_buffer_size(4 << 20);
            // A port with nobody reading (the mirror, often) must not fail the next send.
            #[cfg(windows)]
            udp_connreset_off(&socket);
            socket.connect((Ipv4Addr::LOCALHOST, port))?;
            sockets.push(socket);
        }
        Ok(Self { sockets, datagrams: AtomicU64::new(0) })
    }

    pub fn datagrams(&self) -> u64 {
        self.datagrams.load(Ordering::Relaxed)
    }

    pub fn write(&self, packets: &[u8]) {
        for part in packets.chunks(PACKETS_PER_DATAGRAM * TS_PACKET) {
            for socket in &self.sockets {
                // Nobody listening yet: the datagram is dropped.
                let _ = socket.send(part);
            }
            self.datagrams.fetch_add(1, Ordering::Relaxed);
        }
    }
}

#[cfg(windows)]
fn udp_connreset_off(socket: &UdpSocket) {
    use std::os::windows::io::AsRawSocket;
    use windows::Win32::Networking::WinSock::{WSAIoctl, SOCKET};
    const SIO_UDP_CONNRESET: u32 = 0x9800_000C;
    let off = 0u32;
    let mut returned = 0u32;
    unsafe {
        WSAIoctl(
            SOCKET(socket.as_raw_socket() as usize),
            SIO_UDP_CONNRESET,
            Some(&off as *const u32 as *const _),
            4,
            None,
            0,
            &mut returned,
            None,
            None,
        );
    }
}

/// Where a session's stream goes.
pub type ShareSink = Arc<dyn Fn(&[u8]) + Send + Sync>;

type Wants = Box<dyn Fn(&str) -> bool + Send>;

struct SessionState {
    watching: Option<String>,
    last_own_frame: Instant,
}

struct SessionInner {
    client_id: String,
    sink: ShareSink,
    log: Log,
    connection: ShareConnection,
    requests: Mutex<()>,
    pending: Mutex<Option<(Wants, Arc<Slot<JsonObject>>)>>,
    stop: Cancel,
    last_received: Mutex<Instant>,
    closed: AtomicBool,
    pong_queued: AtomicBool,
    server_name: Mutex<String>,
    state: Mutex<SessionState>,
    slot: AtomicI32,
    stream_frames: AtomicU64,
    status_received: Event<ShareStatus>,
    guide_received: Event<Vec<ShareGuideEntry>>,
    ended: Event<str>,
    closed_event: Event<()>,
    slot_moved: Event<i32>,
}

/// The watched slot silent this long, frames of another slot are followed.
const FOLLOW_AFTER: Duration = Duration::from_millis(1500);

/// A connected paired server: hello, the channel list, one watched service streamed to a sink, its
/// status and end reported. Requests go one at a time; an idle connection pings every 15 seconds.
#[derive(Clone)]
pub struct ShareSession(Arc<SessionInner>);

impl ShareSession {
    pub fn connect(
        server: &PairedServer,
        client_id: &str,
        sink: ShareSink,
        log: Option<Log>,
        cancel: Option<&Cancel>,
        at: Option<(&str, u16)>,
        within: Option<Duration>,
    ) -> Result<Self, ShareFailure> {
        Self::open(server, client_id, sink, log, cancel, at, within, "")
    }

    /// A connection for a search, beside the device's usual one: the server closes neither for the other.
    pub fn connect_for_search(
        server: &PairedServer,
        client_id: &str,
        sink: ShareSink,
        log: Option<Log>,
    ) -> Result<Self, ShareFailure> {
        Self::open(server, client_id, sink, log, None, None, None, "search")
    }

    #[allow(clippy::too_many_arguments)]
    fn open(
        server: &PairedServer,
        client_id: &str,
        sink: ShareSink,
        log: Option<Log>,
        cancel: Option<&Cancel>,
        at: Option<(&str, u16)>,
        within: Option<Duration>,
        role: &str,
    ) -> Result<Self, ShareFailure> {
        let (host, port) = at.unwrap_or((&server.host, server.port));
        let within = within.unwrap_or(Duration::from_secs(6));
        let connection = ShareConnection::open(host, port, Some(&server.fingerprint), within, cancel)?;
        let now = Instant::now();
        let session = Self(Arc::new(SessionInner {
            client_id: client_id.into(),
            sink,
            log: log.unwrap_or_else(super::no_log),
            connection,
            requests: Mutex::new(()),
            pending: Mutex::new(None),
            stop: Cancel::new(),
            last_received: Mutex::new(now),
            closed: AtomicBool::new(false),
            pong_queued: AtomicBool::new(false),
            server_name: Mutex::new(String::new()),
            state: Mutex::new(SessionState { watching: None, last_own_frame: now }),
            slot: AtomicI32::new(-1),
            stream_frames: AtomicU64::new(0),
            status_received: Event::default(),
            guide_received: Event::default(),
            ended: Event::default(),
            closed_event: Event::default(),
            slot_moved: Event::default(),
        }));

        let inner = &session.0;
        let watch = CloseOnCancel::new(&inner.connection.channel, cancel);
        let hello = (|| -> anyhow::Result<Option<JsonObject>> {
            let mut hello = json! {
                "t" => "hello",
                "v" => VERSION,
                "client" => client_id,
                "token" => server.token.as_str(),
            };
            if !role.is_empty() {
                hello.insert("role".into(), Value::String(role.into()));
            }
            inner.connection.send(&hello)?;
            inner.connection.channel.set_read_deadline(Some(Instant::now() + Duration::from_secs(10)));
            let reply = inner.connection.next_control()?;
            inner.connection.channel.set_read_deadline(None);
            Ok(reply)
        })();
        drop(watch);
        let reply = match hello {
            Ok(Some(reply)) => reply,
            Ok(None) => {
                session.close();
                return Err(ShareFailure::Unreachable);
            }
            Err(_) => {
                session.close();
                return Err(if cancelled(cancel) { ShareFailure::Cancelled } else { ShareFailure::Unreachable });
            }
        };
        if share_frames::kind(&reply) != "hello_ok" {
            session.close();
            return Err(match share_frames::text(&reply, "code").as_str() {
                "unknown_device" => ShareFailure::UnknownDevice,
                "pro_required" => ShareFailure::ProRequired,
                "sharing_off" => ShareFailure::SharingOff,
                _ => ShareFailure::Protocol,
            });
        }
        *lock(&inner.server_name) = share_protocol::clean_name(&share_frames::text(&reply, "name"));

        let reading = session.0.clone();
        thread::Builder::new()
            .name("share session read".into())
            .spawn(move || read_loop(&reading))
            .map_err(|_| ShareFailure::Unreachable)?;
        let keeping = session.0.clone();
        thread::Builder::new()
            .name("share session ping".into())
            .spawn(move || keep_alive(&keeping))
            .map_err(|_| ShareFailure::Unreachable)?;
        Ok(session)
    }

    /// The server's name as hello_ok gave it.
    pub fn server_name(&self) -> String {
        lock(&self.0.server_name).clone()
    }

    pub fn client_id(&self) -> &str {
        &self.0.client_id
    }

    /// The key watched.
    pub fn watching(&self) -> Option<String> {
        lock(&self.0.state).watching.clone()
    }

    /// The slot its frames come on; -1 when nothing is watched.
    pub fn slot(&self) -> i32 {
        self.0.slot.load(Ordering::SeqCst)
    }

    pub fn is_open(&self) -> bool {
        !self.0.closed.load(Ordering::SeqCst)
    }

    pub fn stream_frames(&self) -> u64 {
        self.0.stream_frames.load(Ordering::Relaxed)
    }

    pub fn same(&self, other: &ShareSession) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }

    pub fn on_status(&self, handler: impl Fn(&ShareStatus) + Send + Sync + 'static) {
        self.0.status_received.subscribe(handler);
    }

    /// Programmes of the carrier's guide, as the server's receiver reads them.
    pub fn on_guide(&self, handler: impl Fn(&Vec<ShareGuideEntry>) + Send + Sync + 'static) {
        self.0.guide_received.subscribe(handler);
    }

    /// The server ended the stream itself (lost, server_stopped, removed, taken).
    pub fn on_ended(&self, handler: impl Fn(&str) + Send + Sync + 'static) {
        self.0.ended.subscribe(handler);
    }

    /// The connection is gone.
    pub fn on_closed(&self, handler: impl Fn(&()) + Send + Sync + 'static) {
        self.0.closed_event.subscribe(handler);
    }

    /// The server moved the stream to another slot (an owner left, this one has the receiver now).
    pub fn on_slot_moved(&self, handler: impl Fn(&i32) + Send + Sync + 'static) {
        self.0.slot_moved.subscribe(handler);
    }

    /// The server's list: `have` is the version held; the list is None when it is still the same.
    pub fn channels(&self, have: &str, within: Duration, cancel: Option<&Cancel>) -> Option<(String, Option<Vec<ShareChannel>>)> {
        let reply = self.request(json! { "t" => "channels", "have" => have }, |k| k == "channels", within, cancel)?;
        let version = share_frames::text(&reply, "version");
        if share_frames::flag(&reply, "same") {
            return Some((version, None));
        }
        let Some(Value::Array(list)) = reply.get("list") else { return None };
        Some((version, Some(channels_from_json(list))))
    }

    pub fn watch(&self, key: &str, within: Duration, cancel: Option<&Cancel>) -> WatchReply {
        self.watch_with(json! { "t" => "watch", "key" => key }, key, within, cancel)
    }

    /// A service of this device's own list, or a whole carrier (service 0), tuned by the server's dish.
    pub fn watch_tune(&self, target: &TuneTarget, within: Duration, cancel: Option<&Cancel>) -> WatchReply {
        let mut message = target.to_json();
        message.insert("t".into(), "watch_tune".into());
        self.watch_with(message, &target.key(), within, cancel)
    }

    /// The orbital positions and names of the satellites the server's dish reaches.
    pub fn satellites(&self, within: Duration, cancel: Option<&Cancel>) -> Option<Vec<(i32, String)>> {
        let reply = self.request(json! { "t" => "satellites" }, |k| k == "satellites", within, cancel)?;
        let Some(Value::Array(list)) = reply.get("list") else { return None };
        let satellites = list
            .iter()
            .filter_map(Value::as_object)
            .filter_map(|o| {
                let orbital = o.get("orbital").and_then(Value::as_i64).filter(|v| (-1800..=1800).contains(v))?;
                Some((orbital as i32, share_protocol::clean_name(&share_frames::text(o, "name"))))
            })
            .take(64)
            .collect();
        Some(satellites)
    }

    fn watch_with(&self, message: JsonObject, key: &str, within: Duration, cancel: Option<&Cancel>) -> WatchReply {
        let wants = |k: &str| k == "watching" || k == "error";
        let Some(reply) = self.request(message, wants, within, cancel) else {
            return WatchReply::failed(ShareFailure::Unreachable);
        };
        if share_frames::kind(&reply) == "watching" {
            let slot = share_frames::number(&reply, "slot", -1) as i32;
            self.0.slot.store(slot, Ordering::SeqCst);
            lock(&self.0.state).watching = Some(key.into());
            return WatchReply { failure: ShareFailure::None, slot, by: String::new() };
        }
        lock(&self.0.state).watching = None;
        self.0.slot.store(-1, Ordering::SeqCst);
        match share_frames::text(&reply, "code").as_str() {
            "busy" => WatchReply {
                failure: ShareFailure::Busy,
                slot: -1,
                by: share_protocol::clean_name(&share_frames::text(&reply, "by")),
            },
            "scrambled_busy" => WatchReply::failed(ShareFailure::ScrambledBusy),
            "unknown_channel" => WatchReply::failed(ShareFailure::UnknownChannel),
            // no_receiver, and any code not known here: as with no receiver.
            _ => WatchReply::failed(ShareFailure::NoReceiver),
        }
    }

    pub fn stop(&self) {
        lock(&self.0.state).watching = None;
        self.0.slot.store(-1, Ordering::SeqCst);
        if !self.is_open() {
            return;
        }
        if self.0.connection.send(&json! { "t" => "stop" }).is_err() {
            self.close();
        }
    }

    fn request(
        &self,
        message: JsonObject,
        wants: impl Fn(&str) -> bool + Send + 'static,
        within: Duration,
        cancel: Option<&Cancel>,
    ) -> Option<JsonObject> {
        let inner = &self.0;
        if !self.is_open() {
            return None;
        }
        let _one = lock(&inner.requests);
        let answer = Arc::new(Slot::default());
        *lock(&inner.pending) = Some((Box::new(wants), answer.clone()));
        let result = match inner.connection.send(&message) {
            Ok(()) => answer.wait(within.min(Duration::from_secs(20)), || {
                inner.stop.is_cancelled() || cancelled(cancel)
            }),
            Err(_) => {
                self.close();
                None
            }
        };
        *lock(&inner.pending) = None;
        result
    }

    pub fn close(&self) {
        close(&self.0);
    }
}

fn close(inner: &Arc<SessionInner>) {
    if inner.closed.swap(true, Ordering::SeqCst) {
        return;
    }
    inner.stop.cancel();
    inner.connection.close();
    lock(&inner.state).watching = None;
    inner.slot.store(-1, Ordering::SeqCst);
    inner.closed_event.raise(&());
}

fn send_quietly(inner: &Arc<SessionInner>, message: &JsonObject) {
    if !inner.closed.load(Ordering::SeqCst) {
        let _ = inner.connection.send(message);
    }
}

fn read_loop(inner: &Arc<SessionInner>) {
    let result = (|| -> anyhow::Result<()> {
        let mut reader = lock(&inner.connection.reader);
        while !inner.stop.is_cancelled() {
            let Some((kind, payload)) = reader.read()? else { break };
            *lock(&inner.last_received) = Instant::now();

            if kind == STREAM_FRAME {
                if payload.is_empty() {
                    continue;
                }
                {
                    let mut state = lock(&inner.state);
                    if state.watching.is_none() {
                        continue;
                    }
                    let slot = inner.slot.load(Ordering::SeqCst);
                    if payload[0] as i32 != slot {
                        // An owner left and this one has the receiver now: its stream moves
                        // to another slot, which is followed once its own has gone quiet.
                        if slot < 0 || payload[0] as i32 > EXTRA_SLOTS || state.last_own_frame.elapsed() < FOLLOW_AFTER {
                            continue;
                        }
                        (inner.log)(&format!("share: the stream moved from slot {slot} to {}", payload[0]));
                        inner.slot.store(payload[0] as i32, Ordering::SeqCst);
                        drop(state);
                        inner.slot_moved.raise(&(payload[0] as i32));
                        state = lock(&inner.state);
                    }
                    state.last_own_frame = Instant::now();
                }
                let packets = &payload[1..];
                if packets.len() % TS_PACKET != 0 {
                    return Err(protocol_error("a stream frame of broken packets"));
                }
                inner.stream_frames.fetch_add(1, Ordering::Relaxed);
                (inner.sink)(packets);
                continue;
            }

            if kind != CONTROL_FRAME {
                continue;
            }
            let message = share_frames::parse_control(payload)?;
            let kind = share_frames::kind(&message);
            let answered = {
                let pending = lock(&inner.pending);
                match pending.as_ref() {
                    Some((wants, answer)) if wants(&kind) => {
                        // Set here, on the reading thread, so the frames right behind the answer are not dropped.
                        let mut state = lock(&inner.state);
                        if kind == "watching" {
                            inner.slot.store(share_frames::number(&message, "slot", -1) as i32, Ordering::SeqCst);
                            state.watching = Some(share_frames::text(&message, "key"));
                            state.last_own_frame = Instant::now();
                        } else if kind == "error" && state.watching.is_some() {
                            state.watching = None;
                            inner.slot.store(-1, Ordering::SeqCst);
                        }
                        answer.set(message.clone());
                        true
                    }
                    _ => false,
                }
            };
            if answered {
                continue;
            }

            let watching = lock(&inner.state).watching.clone();
            match kind.as_str() {
                "ping" => {
                    // One pong on its way at a time: a server that pings without reading
                    // would otherwise pile up a waiting send per ping, without end.
                    if !inner.pong_queued.swap(true, Ordering::SeqCst) {
                        let ponging = inner.clone();
                        thread::spawn(move || {
                            send_quietly(&ponging, &json! { "t" => "pong" });
                            ponging.pong_queued.store(false, Ordering::SeqCst);
                        });
                    }
                }
                "status" if watching.is_some() => inner.status_received.raise(&ShareStatus::from_json(&message)),
                "guide" if watching.is_some() => {
                    let entries = guide_from_message(&message);
                    if !entries.is_empty() {
                        inner.guide_received.raise(&entries);
                    }
                }
                "ended" => {
                    lock(&inner.state).watching = None;
                    inner.slot.store(-1, Ordering::SeqCst);
                    inner.ended.raise(share_frames::text(&message, "code").as_str());
                }
                "watching" if watching.is_some() && share_frames::text(&message, "key") == watching.unwrap_or_default() => {
                    let slot = share_frames::number(&message, "slot", inner.slot.load(Ordering::SeqCst) as i64) as i32;
                    inner.slot.store(slot, Ordering::SeqCst);
                    inner.slot_moved.raise(&slot);
                }
                _ => {}
            }
        }
        Ok(())
    })();
    // Whatever the server sends, the connection only closes.
    if let Err(e) = result {
        if is_protocol_error(&e) {
            (inner.log)(&format!("share: the server broke the protocol: {e}"));
        } else if !inner.stop.is_cancelled() {
            (inner.log)(&format!("share: the connection to {} broke: {e}", lock(&inner.server_name)));
        }
    } else if !inner.stop.is_cancelled() {
        (inner.log)(&format!("share: {} closed the connection", lock(&inner.server_name)));
    }
    close(inner);
}

fn keep_alive(inner: &Arc<SessionInner>) {
    let mut last_ping = Instant::now();
    while !inner.stop.wait(Duration::from_secs(5)) {
        if lock(&inner.last_received).elapsed() > IDLE_TIMEOUT {
            (inner.log)("share: the server said nothing for 45 s; closing");
            close(inner);
            return;
        }
        if last_ping.elapsed() >= PING_INTERVAL {
            last_ping = Instant::now();
            send_quietly(inner, &json! { "t" => "ping" });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::share_discovery::parse;
    use super::*;

    #[test]
    fn discovery_answers() {
        let good = br#"{"v":1,"id":"abcdefghijklmnopqrstuvwxyz","name":"PC","port":47471,"busy":false,"fp":"0123456789ABCDEF"}"#;
        let server = parse(good, "::ffff:192.168.1.5".parse().unwrap()).unwrap();
        assert!(server.port == 47471 && server.host == "192.168.1.5" && server.fingerprint_prefix == "0123456789abcdef");
        let local: IpAddr = "127.0.0.1".parse().unwrap();
        for bad in [
            &br#"{"v":2,"id":"abcdefghijklmnopqrstuvwxyz","name":"PC","port":47471,"busy":false,"fp":"0123456789abcdef"}"#[..],
            br#"{"v":1,"id":"short","name":"PC","port":47471,"busy":false,"fp":"0123456789abcdef"}"#,
            br#"{"v":1,"id":"abcdefghijklmnopqrstuvwxyz","name":"PC","port":47471,"fp":"0123456789abcdef"}"#,
            br#"{"v":1,"id":"abcdefghijklmnopqrstuvwxyz","name":"PC","port":0,"busy":false,"fp":"0123456789abcdef"}"#,
            br#"{"v":1,"id":"abcdefghijklmnopqrstuvwxyz","name":"PC","port":1,"busy":false,"fp":"0123456789abcdeg"}"#,
        ] {
            assert!(parse(bad, local).is_none());
        }
    }
}
