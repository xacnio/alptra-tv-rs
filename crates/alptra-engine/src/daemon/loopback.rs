//! One socket per loopback port, shared by every reader in this process.
//! A unicast datagram to 127.0.0.1 reaches one socket only, so the recorder,
//! teletext and the share server cannot each bind the mirror port.

use std::collections::{HashMap, VecDeque};
use std::io;
use std::net::{Ipv4Addr, SocketAddrV4, UdpSocket};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock, Weak};
use std::time::Duration;

type Handler = Arc<dyn Fn(&[u8]) + Send + Sync>;

struct Port {
    number: u16,
    socket: UdpSocket,
    handlers: Mutex<Vec<(u64, Handler)>>,
    closed: AtomicBool,
}

static PORTS: OnceLock<Mutex<HashMap<u16, Weak<Port>>>> = OnceLock::new();
static NEXT_ID: AtomicU64 = AtomicU64::new(1);

fn ports() -> &'static Mutex<HashMap<u16, Weak<Port>>> {
    PORTS.get_or_init(Default::default)
}

/// Dropping it stops the handler; the socket closes with the last one.
pub struct Subscription {
    port: Arc<Port>,
    id: u64,
}

impl Drop for Subscription {
    fn drop(&mut self) {
        let mut table = ports().lock().unwrap_or_else(|e| e.into_inner());
        let mut handlers = self.port.handlers.lock().unwrap_or_else(|e| e.into_inner());
        handlers.retain(|(id, _)| *id != self.id);
        if handlers.is_empty() {
            self.port.closed.store(true, Ordering::SeqCst);
            if table.get(&self.port.number).is_some_and(|w| w.as_ptr() == Arc::as_ptr(&self.port)) {
                table.remove(&self.port.number);
            }
        }
    }
}

/// Called on the receiving thread for every datagram; must be quick.
pub fn subscribe(port: u16, handler: impl Fn(&[u8]) + Send + Sync + 'static) -> io::Result<Subscription> {
    let mut table = ports().lock().unwrap_or_else(|e| e.into_inner());
    let open = match table.get(&port).and_then(Weak::upgrade).filter(|p| !p.closed.load(Ordering::SeqCst)) {
        Some(open) => open,
        None => {
            let open = Port::open(port)?;
            table.insert(port, Arc::downgrade(&open));
            open
        }
    };
    let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
    open.handlers.lock().unwrap_or_else(|e| e.into_inner()).push((id, Arc::new(handler)));
    Ok(Subscription { port: open, id })
}

pub fn is_open(port: u16) -> bool {
    ports().lock().map(|t| t.get(&port).is_some_and(|w| w.strong_count() > 0)).unwrap_or(false)
}

impl Port {
    fn open(number: u16) -> io::Result<Arc<Self>> {
        let socket = bind_when_free(number)?;
        set_receive_buffer(&socket, 8 << 20);
        // Lets the thread notice the last reader leaving.
        socket.set_read_timeout(Some(Duration::from_millis(250)))?;
        let port = Arc::new(Self { number, socket, handlers: Mutex::default(), closed: AtomicBool::new(false) });
        let weak = Arc::downgrade(&port);
        std::thread::Builder::new().name(format!("loopback tap {number}")).spawn(move || receive(weak))?;
        Ok(port)
    }
}

/// A port given up a moment ago is still held until its thread notices.
fn bind_when_free(number: u16) -> io::Result<UdpSocket> {
    let address = SocketAddrV4::new(Ipv4Addr::LOCALHOST, number);
    let mut tries = 0;
    loop {
        match UdpSocket::bind(address) {
            Err(e) if e.kind() == io::ErrorKind::AddrInUse && tries < 20 => {
                tries += 1;
                std::thread::sleep(Duration::from_millis(50));
            }
            other => return other,
        }
    }
}

fn receive(port: Weak<Port>) {
    // 64 KiB holds the largest datagram; the daemon sends 7 x 188.
    let mut buffer = vec![0u8; 65536];
    loop {
        let Some(port) = port.upgrade() else { return };
        if port.closed.load(Ordering::SeqCst) {
            return;
        }
        let read = match port.socket.recv(&mut buffer) {
            Ok(n) => n,
            Err(e) if matches!(e.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut) => continue,
            Err(e) if e.kind() == io::ErrorKind::ConnectionReset || e.raw_os_error() == Some(10040) => continue,
            Err(_) => return,
        };
        if read == 0 {
            continue;
        }
        let handlers: Vec<Handler> =
            port.handlers.lock().map(|h| h.iter().map(|(_, f)| f.clone()).collect()).unwrap_or_default();
        for handler in handlers {
            // One reader's panic is its own.
            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| handler(&buffer[..read])));
        }
    }
}

#[cfg(windows)]
fn set_receive_buffer(socket: &UdpSocket, bytes: i32) {
    use std::os::windows::io::AsRawSocket;
    use windows::Win32::Networking::WinSock::{setsockopt, SOCKET, SOL_SOCKET, SO_RCVBUF};
    let value = bytes.to_ne_bytes();
    unsafe {
        setsockopt(SOCKET(socket.as_raw_socket() as usize), SOL_SOCKET, SO_RCVBUF, Some(&value));
    }
}

#[cfg(not(windows))]
fn set_receive_buffer(socket: &UdpSocket, bytes: i32) {
    // The system may cap it (net.core.rmem_max); what it allows is taken.
    let _ = socket2::SockRef::from(socket).set_recv_buffer_size(bytes.max(0) as usize);
}

/// A bounded queue of datagrams; a reader that falls behind loses the oldest.
pub struct Reader {
    queue: Arc<(Mutex<ReaderState>, Condvar)>,
    _subscription: Option<Subscription>,
}

type Queue = (Mutex<ReaderState>, Condvar);

fn push(queue: &Queue, capacity: usize, datagram: &[u8]) {
    let (lock, ready) = queue;
    if let Ok(mut state) = lock.lock() {
        if state.items.len() >= capacity {
            state.items.pop_front();
        }
        state.items.push_back(datagram.to_vec());
        ready.notify_one();
    }
}

/// Feeds a reader made by `Reader::fed`; does nothing once the reader is gone.
#[derive(Clone)]
pub struct Feeder {
    queue: Weak<Queue>,
    capacity: usize,
}

impl Feeder {
    pub fn feed(&self, datagram: &[u8]) {
        if let Some(queue) = self.queue.upgrade() {
            push(&queue, self.capacity, datagram);
        }
    }
}

#[derive(Default)]
struct ReaderState {
    items: VecDeque<Vec<u8>>,
    closed: bool,
}

impl Reader {
    pub fn open(port: u16, capacity: usize) -> io::Result<Self> {
        let queue: Arc<Queue> = Arc::default();
        let feed = queue.clone();
        let subscription = subscribe(port, move |datagram| push(&feed, capacity, datagram))?;
        Ok(Self { queue, _subscription: Some(subscription) })
    }

    /// A reader fed by hand instead of a port.
    pub fn fed(capacity: usize) -> (Self, Feeder) {
        let queue: Arc<Queue> = Arc::default();
        let feeder = Feeder { queue: Arc::downgrade(&queue), capacity };
        (Self { queue, _subscription: None }, feeder)
    }

    /// The next datagram, or None after `close` or the timeout.
    pub fn receive(&self, timeout: Duration) -> Option<Vec<u8>> {
        let (lock, ready) = &*self.queue;
        let state = lock.lock().ok()?;
        let (mut state, _) =
            ready.wait_timeout_while(state, timeout, |s| s.items.is_empty() && !s.closed).ok()?;
        state.items.pop_front()
    }

    /// Wakes a blocked `receive`.
    pub fn close(&self) {
        let (lock, ready) = &*self.queue;
        if let Ok(mut state) = lock.lock() {
            state.closed = true;
        }
        ready.notify_all();
    }

    pub fn handle(&self) -> ReaderHandle {
        ReaderHandle(self.queue.clone())
    }
}

/// Closes a reader from another thread.
#[derive(Clone)]
pub struct ReaderHandle(Arc<(Mutex<ReaderState>, Condvar)>);

impl ReaderHandle {
    pub fn close(&self) {
        let (lock, ready) = &*self.0;
        if let Ok(mut state) = lock.lock() {
            state.closed = true;
        }
        ready.notify_all();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_fed_reader_drops_the_oldest() {
        let (reader, feeder) = Reader::fed(2);
        feeder.feed(b"a");
        feeder.feed(b"b");
        feeder.feed(b"c");
        assert_eq!(reader.receive(Duration::from_millis(10)).as_deref(), Some(&b"b"[..]));
        assert_eq!(reader.receive(Duration::from_millis(10)).as_deref(), Some(&b"c"[..]));
        drop(reader);
        feeder.feed(b"d");
    }

    #[test]
    fn two_readers_get_every_datagram() {
        let port = 47911;
        let a = Reader::open(port, 16).unwrap();
        let b = Reader::open(port, 16).unwrap();
        assert!(is_open(port));
        let sender = UdpSocket::bind("127.0.0.1:0").unwrap();
        sender.send_to(b"hello", ("127.0.0.1", port)).unwrap();
        assert_eq!(a.receive(Duration::from_secs(2)).as_deref(), Some(&b"hello"[..]));
        assert_eq!(b.receive(Duration::from_secs(2)).as_deref(), Some(&b"hello"[..]));
        drop(a);
        drop(b);
        assert!(!is_open(port));
        let again = Reader::open(port, 16).unwrap();
        sender.send_to(b"x", ("127.0.0.1", port)).unwrap();
        assert_eq!(again.receive(Duration::from_secs(2)).as_deref(), Some(&b"x"[..]));
    }
}
