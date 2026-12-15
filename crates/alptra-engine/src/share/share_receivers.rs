//! The client's paired servers: connections to enabled ones kept warm, each one's list, and a channel
//! tried on each in order until one serves it. Only the server in use streams to the sink.

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::thread;
use std::time::{Duration, Instant};

use super::share_backend::{ShareGuideEntry, ShareStatus};
use super::share_client::{share_discovery, ShareFailure, ShareSession, ShareSink, WatchReply};
use super::share_protocol::DISCOVERY_PORT;
use super::share_stores::{ShareChannel, ShareClientStore};
use super::share_tune::TuneTarget;
use super::{lock, Cancel, Event, Log, Slot};

/// A channel as the client wants it: by `key` on the server its list
/// came from, by `orbital` + `sid` on any other.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct WantedChannel {
    pub list_server_id: Option<String>,
    pub key: Option<String>,
    pub orbital: Option<i32>,
    pub sid: Option<i32>,
    /// Where it is, for a server whose list does not have it.
    pub tune: Option<TuneTarget>,
}

/// Where to try a channel: this device's own receiver, or a paired server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReceiverCandidate {
    Own,
    Server(String),
}

impl fmt::Display for ReceiverCandidate {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ReceiverCandidate::Own => f.write_str("local"),
            ReceiverCandidate::Server(id) => f.write_str(id),
        }
    }
}

/// Receiver order and channel matching, without sockets, so they can be checked on their own.
pub mod receiver_choice {
    use super::*;

    /// Own receiver first if plugged in; then the server in use (if still on); then other enabled servers in the
    /// user's order, discovery-idle before busy (a hint only). `leave_out` is the server that just took the
    /// stream away; it is not asked again on this try.
    pub fn order(
        own_receiver: bool,
        in_use: Option<&str>,
        enabled_in_order: &[String],
        busy_hints: Option<&HashMap<String, bool>>,
        leave_out: Option<&str>,
    ) -> Vec<ReceiverCandidate> {
        let mut order = Vec::new();
        if own_receiver {
            order.push(ReceiverCandidate::Own);
        }
        if let Some(in_use) = in_use {
            if Some(in_use) != leave_out && enabled_in_order.iter().any(|id| id == in_use) {
                order.push(ReceiverCandidate::Server(in_use.into()));
            }
        }
        let mut rest: Vec<&String> =
            enabled_in_order.iter().filter(|id| Some(id.as_str()) != in_use && Some(id.as_str()) != leave_out).collect();
        // A stable sort: within idle and within busy, the user's order holds.
        rest.sort_by_key(|id| busy_hints.and_then(|h| h.get(*id)).copied().unwrap_or(false));
        order.extend(rest.into_iter().map(|id| ReceiverCandidate::Server(id.clone())));
        order
    }

    /// The channel on one server's list: by key on the server the list came
    /// from, otherwise by orbital + sid (entries without them are not matched).
    pub fn find<'a>(list: &'a [ShareChannel], wanted: &WantedChannel, server_id: &str) -> Option<&'a ShareChannel> {
        if let Some(key) = &wanted.key {
            if wanted.list_server_id.as_deref() == Some(server_id) {
                if let Some(same) = list.iter().find(|c| &c.key == key) {
                    return Some(same);
                }
            }
        }
        let (orbital, sid) = (wanted.orbital?, wanted.sid?);
        list.iter().find(|c| c.orbital == Some(orbital) && c.sid == Some(sid))
    }
}

/// What trying the servers came to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReceiversReply {
    pub watching: bool,
    pub server_id: Option<String>,
    pub slot: i32,
    pub busy_by: Vec<String>,
    pub last_failure: ShareFailure,
}

impl ReceiversReply {
    pub fn none(busy_by: Vec<String>, last: ShareFailure) -> Self {
        Self { watching: false, server_id: None, slot: -1, busy_by, last_failure: last }
    }
}

/// A server that does not answer within this moves the channel on to the next.
pub const ANSWER_WITHIN: Duration = Duration::from_secs(3);

/// A watch, once asked: a receiver whose program was closed for being unused takes ~4.5 s to start again.
pub const WATCH_WITHIN: Duration = Duration::from_secs(8);

/// A server that did not answer is not tried again before this.
pub const RETRY_AFTER: Duration = Duration::from_secs(30);

type Connecting = Arc<Slot<Option<ShareSession>>>;

#[derive(Default)]
struct Held {
    sessions: HashMap<String, ShareSession>,
    connecting: HashMap<String, Connecting>,
    failed_at: HashMap<String, Instant>,
}

pub struct ShareReceivers {
    me: Weak<ShareReceivers>,
    store: Arc<ShareClientStore>,
    sink: ShareSink,
    log: Log,
    held: Mutex<Held>,
    watching: Mutex<()>,
    active: Mutex<Option<String>>,
    leave_out: Mutex<Option<String>>,
    disposed: AtomicBool,
    busy_hints: Mutex<HashMap<String, bool>>,
    status_received: Event<ShareStatus>,
    guide_received: Event<Vec<ShareGuideEntry>>,
    ended: Event<str>,
    lost: Event<()>,
    list_arrived: Event<str>,
}

impl ShareReceivers {
    pub fn new(store: Arc<ShareClientStore>, sink: ShareSink, log: Option<Log>) -> Arc<Self> {
        Arc::new_cyclic(|me| Self {
            me: me.clone(),
            store,
            sink,
            log: log.unwrap_or_else(super::no_log),
            held: Mutex::default(),
            watching: Mutex::new(()),
            active: Mutex::new(None),
            leave_out: Mutex::new(None),
            disposed: AtomicBool::new(false),
            busy_hints: Mutex::default(),
            status_received: Event::default(),
            guide_received: Event::default(),
            ended: Event::default(),
            lost: Event::default(),
            list_arrived: Event::default(),
        })
    }

    /// Discovery's busy hints, by server id; sorts only.
    pub fn busy_hints(&self) -> HashMap<String, bool> {
        lock(&self.busy_hints).clone()
    }

    pub fn set_busy_hints(&self, hints: HashMap<String, bool>) {
        *lock(&self.busy_hints) = hints;
    }

    /// The server streaming to this device now.
    pub fn active_server_id(&self) -> Option<String> {
        lock(&self.active).clone()
    }

    pub fn active(&self) -> Option<ShareSession> {
        self.active_server_id().and_then(|id| self.session(&id))
    }

    fn is_active(&self, id: &str) -> bool {
        lock(&self.active).as_deref() == Some(id)
    }

    /// The server in use: its status (on any thread).
    pub fn on_status(&self, handler: impl Fn(&ShareStatus) + Send + Sync + 'static) {
        self.status_received.subscribe(handler);
    }

    /// The server in use: programmes of the carrier's guide (on any thread).
    pub fn on_guide(&self, handler: impl Fn(&Vec<ShareGuideEntry>) + Send + Sync + 'static) {
        self.guide_received.subscribe(handler);
    }

    /// The server in use ended the stream (lost, server_stopped, removed, taken).
    pub fn on_ended(&self, handler: impl Fn(&str) + Send + Sync + 'static) {
        self.ended.subscribe(handler);
    }

    /// The connection to the server in use went away.
    pub fn on_lost(&self, handler: impl Fn(&()) + Send + Sync + 'static) {
        self.lost.subscribe(handler);
    }

    /// A server's list came in (it may be new or changed).
    pub fn on_list_arrived(&self, handler: impl Fn(&str) + Send + Sync + 'static) {
        self.list_arrived.subscribe(handler);
    }

    pub fn session(&self, server_id: &str) -> Option<ShareSession> {
        lock(&self.held).sessions.get(server_id).filter(|s| s.is_open()).cloned()
    }

    pub fn is_connected(&self, server_id: &str) -> bool {
        self.session(server_id).is_some()
    }

    /// The first server that is on, in order, that has a list (connected now or remembered).
    pub fn first_list_server(&self) -> Option<String> {
        let enabled = self.store.enabled();
        let has_list = |id: &str| !self.store.channels(id).1.is_empty();
        enabled
            .iter()
            .find(|s| self.is_connected(&s.id) && has_list(&s.id))
            .or_else(|| enabled.iter().find(|s| has_list(&s.id)))
            .map(|s| s.id.clone())
    }

    /// Opens what is not open among the servers that are on (not one that failed in the
    /// last 30 s); closes the ones turned off.
    pub fn warm(&self) {
        if self.disposed.load(Ordering::SeqCst) {
            return;
        }
        let enabled = self.store.enabled();
        let active = self.active_server_id();
        let off: Vec<ShareSession> = {
            let mut held = lock(&self.held);
            let gone: Vec<String> = held
                .sessions
                .keys()
                .filter(|id| enabled.iter().all(|s| &s.id != *id) && Some(id.as_str()) != active.as_deref())
                .cloned()
                .collect();
            gone.iter().filter_map(|id| held.sessions.remove(id)).collect()
        };
        for session in off {
            session.close();
        }
        let Some(me) = self.me.upgrade() else { return };
        let opening: Vec<_> = enabled
            .into_iter()
            .map(|s| {
                let me = me.clone();
                thread::spawn(move || me.connect(&s.id, false, None))
            })
            .collect();
        for one in opening {
            let _ = one.join();
        }
    }

    /// The server's session, opened if need be; None when it cannot be had within
    /// `within` (or failed in the last 30 s, unless `wait`).
    pub fn connect(&self, server_id: &str, wait: bool, within: Option<Duration>) -> Option<ShareSession> {
        if let Some(open) = self.session(server_id) {
            return Some(open);
        }
        let connecting = {
            let mut held = lock(&self.held);
            if !wait && held.failed_at.get(server_id).is_some_and(|at| at.elapsed() < RETRY_AFTER) {
                return None;
            }
            match held.connecting.get(server_id) {
                Some(connecting) => connecting.clone(),
                None => {
                    let connecting: Connecting = Arc::new(Slot::default());
                    held.connecting.insert(server_id.into(), connecting.clone());
                    let me = self.me.upgrade()?;
                    let (id, done) = (server_id.to_string(), connecting.clone());
                    thread::spawn(move || {
                        let session = me.open(&id);
                        lock(&me.held).connecting.remove(&id);
                        done.set(session);
                    });
                    connecting
                }
            }
        };
        // Not within the time given (or it failed): the next server is asked.
        connecting.wait(within.unwrap_or(Duration::from_secs(3600)), || false).flatten()
    }

    fn stream_sink(&self, id: &str) -> ShareSink {
        let (me, id, sink) = (self.me.clone(), id.to_string(), self.sink.clone());
        Arc::new(move |data: &[u8]| {
            if me.upgrade().is_some_and(|r| r.is_active(&id)) {
                sink(data);
            }
        })
    }

    fn open(&self, server_id: &str) -> Option<ShareSession> {
        let mut server = self.store.find(server_id)?;
        let id = server_id.to_string();
        let mut session = None;
        let mut failure = ShareFailure::Unreachable;
        // The LAN address first, then the typed ones, each within the 3 s limit.
        for (host, port) in server.endpoints() {
            let tried = ShareSession::connect(
                &server,
                self.store.client_id(),
                self.stream_sink(&id),
                Some(self.log.clone()),
                None,
                Some((&host, port)),
                Some(ANSWER_WITHIN),
            );
            match tried {
                Ok(open) => {
                    session = Some(open);
                    break;
                }
                // Someone else's certificate at one address is no reason not to try the next.
                Err(f @ (ShareFailure::Unreachable | ShareFailure::WrongServer)) => failure = f,
                Err(f) => {
                    failure = f;
                    break;
                }
            }
        }

        if session.is_none() && matches!(failure, ShareFailure::Unreachable | ShareFailure::WrongServer) {
            // It may answer at another address now. Discovery is a hint anyone on the
            // network can answer: an address is kept only once the pinned server answered there.
            let found = share_discovery::discover(Duration::from_secs(1), DISCOVERY_PORT, &[], None);
            self.set_busy_hints(found.iter().map(|s| (s.id.clone(), s.busy)).collect());
            let moved = found.into_iter().find(|s| s.id == server.id && server.fingerprint.starts_with(&s.fingerprint_prefix));
            if let Some(moved) = moved.filter(|m| m.host != server.host || m.port != server.port) {
                let tried = ShareSession::connect(
                    &server,
                    self.store.client_id(),
                    self.stream_sink(&id),
                    Some(self.log.clone()),
                    None,
                    Some((&moved.host, moved.port)),
                    None,
                );
                match tried {
                    Ok(open) => {
                        self.store.update_address(&server.id, &moved.host, moved.port, None);
                        server = self.store.find(&server.id).unwrap_or(server);
                        session = Some(open);
                    }
                    Err(f) => failure = f,
                }
            }
        }

        let Some(session) = session else {
            lock(&self.held).failed_at.insert(id, Instant::now());
            (self.log)(&format!("share: the network receiver {} could not be used ({failure})", server.name));
            return None;
        };

        let name = session.server_name();
        if !name.is_empty() && name != server.name {
            self.store.update_address(&server.id, &server.host, server.port, Some(&name));
        }
        let me = self.me.clone();
        let watched = id.clone();
        session.on_status(move |status| {
            if let Some(r) = me.upgrade().filter(|r| r.is_active(&watched)) {
                r.status_received.raise(status);
            }
        });
        let me = self.me.clone();
        let watched = id.clone();
        session.on_guide(move |entries| {
            if let Some(r) = me.upgrade().filter(|r| r.is_active(&watched)) {
                r.guide_received.raise(entries);
            }
        });
        let me = self.me.clone();
        let watched = id.clone();
        session.on_ended(move |code| {
            let Some(r) = me.upgrade().filter(|r| r.is_active(&watched)) else { return };
            // Taken, lost, stopped: that server is left out of the next try.
            *lock(&r.leave_out) = Some(watched.clone());
            *lock(&r.active) = None;
            r.ended.raise(code);
        });
        let me = self.me.clone();
        let watched = id.clone();
        let this = session.clone();
        session.on_closed(move |_| {
            let Some(r) = me.upgrade() else { return };
            {
                let mut held = lock(&r.held);
                if held.sessions.get(&watched).is_some_and(|s| s.same(&this)) {
                    held.sessions.remove(&watched);
                }
            }
            if r.is_active(&watched) {
                *lock(&r.leave_out) = Some(watched.clone());
                *lock(&r.active) = None;
                r.lost.raise(&());
            }
        });

        {
            let mut held = lock(&self.held);
            held.failed_at.remove(&id);
            held.sessions.insert(id.clone(), session.clone());
        }
        (self.log)(&format!("share: connected to the network receiver {name}"));
        if let Some(me) = self.me.upgrade() {
            let (refreshing, id) = (session.clone(), id.clone());
            thread::spawn(move || me.refresh_list(&refreshing, &id, Duration::from_secs(20), None));
        }
        Some(session)
    }

    fn refresh_list(
        &self,
        session: &ShareSession,
        server_id: &str,
        within: Duration,
        cancel: Option<&Cancel>,
    ) -> Arc<Vec<ShareChannel>> {
        let (have, held) = self.store.channels(server_id);
        match session.channels(&have, within, cancel) {
            Some((version, Some(list))) => {
                self.store.set_channels(server_id, &version, &list);
                self.list_arrived.raise(server_id);
                Arc::new(list)
            }
            _ => held,
        }
    }

    /// Asks the server in use, then the others that are on in
    /// order, each asked for the channel (found by orbital + sid, or by key on the
    /// list's own server); busy, scrambled_busy, unknown_channel, no_receiver or no
    /// answer within 3 s moves on.
    pub fn watch(&self, wanted: &WantedChannel, cancel: Option<&Cancel>, exclude: Option<&HashSet<String>>) -> ReceiversReply {
        let _one = lock(&self.watching);
        let mut busy_by: Vec<String> = Vec::new();
        let mut last = ShareFailure::Unreachable;
        let previous = self.active_server_id();
        // The server that just took the stream away sits this one try out.
        let leave_out = lock(&self.leave_out).take();
        let enabled: Vec<String> = self.store.enabled().into_iter().map(|s| s.id).collect();
        let hints = self.busy_hints();
        let order =
            receiver_choice::order(false, previous.as_deref(), &enabled, Some(&hints), leave_out.as_deref());
        for candidate in order {
            if cancel.is_some_and(Cancel::is_cancelled) {
                return ReceiversReply::none(busy_by, ShareFailure::Cancelled);
            }
            let ReceiverCandidate::Server(id) = candidate else { continue };
            if exclude.is_some_and(|e| e.contains(&id)) {
                continue;
            }
            let until = Instant::now() + ANSWER_WITHIN;
            let left = || until.saturating_duration_since(Instant::now());

            let Some(session) = self.connect(&id, true, Some(ANSWER_WITHIN)) else {
                last = ShareFailure::Unreachable;
                continue;
            };
            let mut list = self.store.channels(&id).1;
            if list.is_empty() {
                list = self.refresh_list(&session, &id, left(), cancel);
            }
            let found = receiver_choice::find(&list, wanted, &id).cloned();
            let name = match (&found, &wanted.tune) {
                (Some(channel), _) => channel.name.clone(),
                (None, Some(target)) => format!("{} MHz {} {}", target.frequency_mhz, target.polarisation, target.sid),
                (None, None) => {
                    last = ShareFailure::UnknownChannel;
                    continue;
                }
            };

            // This server's frames reach the sink from its answer on; any other's stop here.
            *lock(&self.active) = Some(id.clone());
            let reply = if left().is_zero() {
                WatchReply::failed(ShareFailure::Unreachable)
            } else if let Some(channel) = &found {
                session.watch(&channel.key, WATCH_WITHIN, cancel)
            } else {
                session.watch_tune(wanted.tune.as_ref().expect("checked above"), WATCH_WITHIN, cancel)
            };
            if reply.failure == ShareFailure::None {
                if let Some(old) = previous.as_deref().filter(|p| *p != id).and_then(|p| self.session(p)) {
                    thread::spawn(move || old.stop());
                }
                (self.log)(&format!("share: {} sends {name} (slot {})", session.server_name(), reply.slot));
                return ReceiversReply {
                    watching: true,
                    server_id: Some(id),
                    slot: reply.slot,
                    busy_by,
                    last_failure: ShareFailure::None,
                };
            }

            // A late "watching" must not leave a stream running there.
            if reply.failure == ShareFailure::Unreachable {
                let late = session.clone();
                thread::spawn(move || late.stop());
            }
            if reply.failure == ShareFailure::Busy && !reply.by.is_empty() && !busy_by.contains(&reply.by) {
                busy_by.push(reply.by.clone());
            }
            last = reply.failure;
            (self.log)(&format!("share: {} cannot send {name} ({}); trying the next", session.server_name(), reply.failure));
            *lock(&self.active) = None;
        }

        // None could: whatever was streaming before stops too (the device has no receiver now).
        if let Some(stale) = previous.and_then(|p| self.session(&p)) {
            thread::spawn(move || stale.stop());
        }
        ReceiversReply::none(busy_by, last)
    }

    /// Nothing is watched through the network any more.
    pub fn stop(&self) {
        let active = lock(&self.active).take();
        if let Some(session) = active.and_then(|id| self.session(&id)) {
            session.stop();
        }
    }

    /// A server forgotten or turned off: its connection goes.
    pub fn close(&self, server_id: &str) {
        let session = {
            let mut held = lock(&self.held);
            held.failed_at.remove(server_id);
            held.sessions.remove(server_id)
        };
        {
            let mut active = lock(&self.active);
            if active.as_deref() == Some(server_id) {
                *active = None;
            }
        }
        if let Some(session) = session {
            session.close();
        }
    }

    pub fn dispose(&self) {
        self.disposed.store(true, Ordering::SeqCst);
        *lock(&self.active) = None;
        let sessions: Vec<ShareSession> = lock(&self.held).sessions.drain().map(|(_, s)| s).collect();
        for session in sessions {
            session.stop();
            session.close();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::receiver_choice::{find, order};
    use super::*;

    fn ids(list: &[ReceiverCandidate]) -> Vec<String> {
        list.iter().map(|c| c.to_string()).collect()
    }

    #[test]
    fn order_and_matching() {
        let enabled: Vec<String> = ["a", "b", "c"].iter().map(|s| s.to_string()).collect();
        assert_eq!(ids(&order(true, Some("b"), &enabled, None, None)), ["local", "b", "a", "c"]);
        assert_eq!(ids(&order(false, Some("c"), &enabled, None, None)), ["c", "a", "b"]);
        assert_eq!(ids(&order(false, Some("z"), &enabled, None, None)), ["a", "b", "c"]);
        let hints: HashMap<String, bool> = [("a".to_string(), true), ("c".to_string(), false)].into();
        assert_eq!(ids(&order(false, None, &enabled, Some(&hints), None)), ["b", "c", "a"]);
        assert_eq!(ids(&order(false, Some("b"), &enabled, None, Some("b"))), ["a", "c"]);

        let mut one = ShareChannel::new("sat:1:7", 1, "One", false, false, "c", "");
        one.orbital = Some(420);
        one.sid = Some(7);
        let mut other = ShareChannel::new("sat:9:7", 2, "Other", false, false, "c", "");
        other.orbital = Some(192);
        other.sid = Some(7);
        let plain = ShareChannel::new("k", 3, "Plain", false, false, "c", "");
        let list = vec![one.clone(), other.clone(), plain.clone()];
        let by_sid = WantedChannel { key: Some("x".into()), orbital: Some(420), sid: Some(7), ..Default::default() };
        assert_eq!(find(&list, &by_sid, "s1"), Some(&one));
        let wrong_orbital = WantedChannel { orbital: Some(130), sid: Some(7), ..Default::default() };
        assert_eq!(find(&list, &wrong_orbital, "s1"), None);
        let by_key = WantedChannel { list_server_id: Some("s1".into()), key: Some("k".into()), ..Default::default() };
        assert_eq!(find(&list, &by_key, "s1"), Some(&plain));
        assert_eq!(find(&list, &by_key, "s2"), None);
    }
}
