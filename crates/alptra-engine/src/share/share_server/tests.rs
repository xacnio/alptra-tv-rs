//! A server and a client over TLS on 127.0.0.1, with a key made for the test alone.

use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use super::*;
use crate::share::share_backend::{ShareDatagramHandler, ShareStatus};
use crate::share::share_client::{share_pairing, ShareFailure, ShareSession};
use crate::share::share_protocol::{TS_PACKET, PACKETS_PER_DATAGRAM};
use crate::share::share_stores::{ShareChannel, ShareSealing};

const TEST_KEY: &str = "Alptra.Tv.Share.RustTestKeyServer";

/// The test's key goes whatever happens.
struct KeyGuard;

impl Drop for KeyGuard {
    fn drop(&mut self) {
        ShareIdentity::delete_key(TEST_KEY);
    }
}

#[derive(Default)]
struct FakeBackend {
    applied: Mutex<Vec<TunerAction>>,
}

impl ShareBackend for FakeBackend {
    fn device_name(&self) -> String {
        "Test PC".into()
    }

    fn local_exclusive(&self) -> bool {
        false
    }

    fn channels(&self) -> (String, Arc<Vec<ShareChannel>>) {
        let list = vec![
            ShareChannel::new("sat:1:100", 1, "One", false, false, "c1", ""),
            ShareChannel::new("sat:1:200", 2, "Two", false, false, "c1", ""),
        ];
        ("v1".into(), Arc::new(list))
    }

    fn apply(&self, actions: &[TunerAction]) -> bool {
        lock(&self.applied).extend_from_slice(actions);
        true
    }

    fn status(&self, _: &str) -> Option<ShareStatus> {
        Some(ShareStatus { locked: true, snr: 12.5, quality: 80, now: None, next: None, cam: String::new(), symbol_rate: 0 })
    }

    fn local_slot_moved(&self, _: i32) {}
}

#[derive(Default)]
struct FakeSource {
    handlers: Mutex<HashMap<i32, ShareDatagramHandler>>,
}

impl ShareStreamSource for FakeSource {
    fn subscribe(&self, wire_slot: i32, handler: ShareDatagramHandler) -> anyhow::Result<Box<dyn Send>> {
        lock(&self.handlers).insert(wire_slot, handler);
        Ok(Box::new(()))
    }
}

fn wait_for(span: Duration, done: impl Fn() -> bool) -> bool {
    let until = Instant::now() + span;
    while Instant::now() < until {
        if done() {
            return true;
        }
        thread::sleep(Duration::from_millis(10));
    }
    done()
}

#[test]
fn pairs_says_hello_and_streams_over_loopback_tls() {
    ShareIdentity::delete_key(TEST_KEY);
    let _key = KeyGuard;
    let folder = tempfile::tempdir().unwrap();
    let store = Arc::new(ShareServerStore::new(folder.path().join("server.dat"), ShareSealing::none(), None));
    store.set_sharing(true);
    let identity =
        ShareIdentity::open_or_create(store.server_id(), &folder.path().join("server.cer"), TEST_KEY, None).unwrap();
    let backend = Arc::new(FakeBackend::default());
    let source = Arc::new(FakeSource::default());
    let options = ShareServerOptions {
        service_port: 0,
        last_service_port: 0,
        run_discovery: false,
        allow_loopback: true,
        loopback_only: true,
        accept_burst: 20.0,
        ..Default::default()
    };
    let server = ShareServer::new(options, identity, store.clone(), backend.clone(), source.clone(), None).unwrap();
    server.start().unwrap();
    let port = server.port();
    assert_ne!(port, 0);

    let shown = Arc::new(Mutex::new(String::new()));
    let asked = shown.clone();
    server.on_pairing_requested(move |prompt| {
        *lock(&asked) = prompt.code_text();
        assert!(prompt.allow());
    });

    // Without the window open, pairing is refused.
    let client_id = share_protocol::new_id();
    let refused = share_pairing::pair("127.0.0.1", port, &client_id, "Phone", |_| {}, None, None);
    assert_eq!(refused, Err(ShareFailure::PairRefused));

    server.open_pairing_window();
    let code = Arc::new(Mutex::new(String::new()));
    let seen = code.clone();
    let paired =
        share_pairing::pair("127.0.0.1", port, &client_id, "Phone", move |c| *lock(&seen) = c.to_string(), None, None)
            .unwrap();
    assert_eq!(paired.fingerprint, server.fingerprint());
    assert_eq!(paired.id, store.server_id());
    assert_eq!(*lock(&code), *lock(&shown));
    assert!(!server.pairing_open());
    assert!(store.find(&client_id).is_some());

    // A wrong token is an unknown device.
    let mut wrong = paired.clone();
    wrong.token = share_protocol::new_token();
    let sink_none: crate::share::share_client::ShareSink = Arc::new(|_| {});
    let failure = ShareSession::connect(&wrong, &client_id, sink_none, None, None, None, None).err();
    assert_eq!(failure, Some(ShareFailure::UnknownDevice));

    let received = Arc::new(AtomicUsize::new(0));
    let counting = received.clone();
    let sink: crate::share::share_client::ShareSink = Arc::new(move |bytes| {
        counting.fetch_add(bytes.len(), Ordering::SeqCst);
    });
    let session = ShareSession::connect(&paired, &client_id, sink.clone(), None, None, None, None).unwrap();
    assert_eq!(session.server_name(), "Test PC");
    assert!(wait_for(Duration::from_secs(2), || server.sessions().len() == 1));

    // A search's connection stays beside the usual one; a second usual one replaces the first.
    let quiet: crate::share::share_client::ShareSink = Arc::new(|_| {});
    let search = ShareSession::connect_for_search(&paired, &client_id, quiet.clone(), None).unwrap();
    assert!(wait_for(Duration::from_secs(2), || server.sessions().len() == 2));
    let again = ShareSession::connect(&paired, &client_id, quiet.clone(), None, None, None, None).unwrap();
    assert!(wait_for(Duration::from_secs(2), || server.sessions().len() == 2));
    again.close();
    search.close();
    assert!(wait_for(Duration::from_secs(2), || server.sessions().is_empty()));
    let session = ShareSession::connect(&paired, &client_id, sink.clone(), None, None, None, None).unwrap();
    assert!(wait_for(Duration::from_secs(2), || server.sessions().len() == 1));

    let (version, list) = session.channels("", Duration::from_secs(5), None).unwrap();
    assert_eq!(version, "v1");
    assert_eq!(list.unwrap().len(), 2);
    let (_, same) = session.channels("v1", Duration::from_secs(5), None).unwrap();
    assert!(same.is_none());

    let reply = session.watch("sat:1:100", Duration::from_secs(5), None);
    assert_eq!(reply.failure, ShareFailure::None);
    assert_eq!(reply.slot, 0);
    assert!(lock(&backend.applied).iter().any(|a| a.kind == TunerActionKind::TuneMain));
    // The server notes the viewer just after its reply.
    assert!(wait_for(Duration::from_secs(2), || server.viewers().len() == 1));
    assert!(wait_for(Duration::from_secs(2), || server.sessions()[0].watching.as_deref() == Some("sat:1:100")));

    // The slot's output reaches the client in stream frames.
    let handler = lock(&source.handlers).get(&0).cloned().expect("slot 0 is read");
    let datagram = vec![0x47u8; TS_PACKET * PACKETS_PER_DATAGRAM];
    for _ in 0..4 {
        handler(&datagram);
    }
    assert!(wait_for(Duration::from_secs(3), || received.load(Ordering::SeqCst) >= datagram.len() * 4));

    // A whole carrier's rate: the connection keeps up and stays open.
    let before = received.load(Ordering::SeqCst);
    for _ in 0..3000 {
        handler(&datagram);
    }
    assert!(wait_for(Duration::from_secs(5), || received.load(Ordering::SeqCst) >= before + datagram.len() * 2500));
    assert!(session.is_open());

    // A key not in the list is refused; the client stops taking the stream.
    let unknown = session.watch("sat:9:999", Duration::from_secs(5), None);
    assert_eq!(unknown.failure, ShareFailure::UnknownChannel);

    session.stop();
    assert!(wait_for(Duration::from_secs(2), || server.viewers().is_empty()));
    assert!(lock(&backend.applied).iter().any(|a| a.kind == TunerActionKind::Stop));

    session.close();
    assert!(wait_for(Duration::from_secs(3), || server.sessions().is_empty()));
    assert!(!server.is_banned(IpAddr::V4(Ipv4Addr::LOCALHOST)));
    server.stop();
}
