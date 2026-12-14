//! Fills a timeshift buffer from the receiver's local UDP stream. A port delivers to one socket only, so this
//! takes the port and the player reads the buffer instead.

use std::io;
use std::net::{Ipv4Addr, UdpSocket};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use super::timeshift_buffer::TimeshiftBuffer;
use super::yt_dlp::LogFn;

pub struct TimeshiftFeed {
    buffer: TimeshiftBuffer,
    log: Option<LogFn>,
    stop: Arc<AtomicBool>,
    reading: Arc<AtomicBool>,
    started: bool,
}

impl TimeshiftFeed {
    pub fn new(buffer: TimeshiftBuffer, log: Option<LogFn>) -> Self {
        Self {
            buffer,
            log,
            stop: Arc::new(AtomicBool::new(false)),
            reading: Arc::new(AtomicBool::new(false)),
            started: false,
        }
    }

    /// Whether the port was taken and the broadcast is going into memory.
    pub fn running(&self) -> bool {
        self.reading.load(Ordering::SeqCst)
    }

    pub fn start(&mut self, port: u16) {
        if self.started {
            return;
        }
        let mut failure: Option<io::Error> = None;
        let mut socket = None;
        for _ in 0..10 {
            match UdpSocket::bind((Ipv4Addr::LOCALHOST, port)) {
                Ok(bound) => {
                    // A big socket buffer: the carrier arrives in bursts and this thread must never be the
                    // reason a datagram is dropped.
                    set_receive_buffer(&bound, 8 * 1024 * 1024);
                    socket = Some(bound);
                    failure = None;
                    break;
                }
                Err(e) if e.kind() == io::ErrorKind::AddrInUse => {
                    failure = Some(e);
                    // The player releases its old UDP socket just after it stops: a brief hand-over.
                    thread::sleep(Duration::from_millis(50));
                }
                Err(e) => {
                    failure = Some(e);
                    break;
                }
            }
        }

        let Some(socket) = socket else {
            let why = failure.map(|e| e.to_string()).unwrap_or_default();
            self.say(&format!("timeshift: port {port} could not be taken ({why}); the buffer stays empty"));
            return;
        };
        let _ = socket.set_read_timeout(Some(Duration::from_millis(200)));

        self.started = true;
        self.reading.store(true, Ordering::SeqCst);
        let (buffer, stop, reading, log) =
            (self.buffer.clone(), self.stop.clone(), self.reading.clone(), self.log.clone());
        thread::spawn(move || {
            let mut datagram = vec![0u8; 64 * 1024];
            while !stop.load(Ordering::SeqCst) {
                match socket.recv(&mut datagram) {
                    Ok(length) => buffer.write(&datagram[..length]),
                    Err(e) if matches!(e.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut) => {}
                    Err(e) => {
                        if let Some(log) = &log {
                            log(&format!("timeshift: the stream stopped: {e}"));
                        }
                        break;
                    }
                }
            }
            reading.store(false, Ordering::SeqCst);
            buffer.close();
        });
        self.say(&format!(
            "timeshift: up to {} MB available; memory grows with received history, from port {port}",
            self.buffer.capacity() / (1024 * 1024)
        ));
    }

    fn say(&self, line: &str) {
        if let Some(log) = &self.log {
            log(line);
        }
    }
}

impl Drop for TimeshiftFeed {
    /// The port is let go within a read timeout.
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Read;

    #[test]
    fn datagrams_go_into_the_buffer() {
        let probe = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = probe.local_addr().unwrap().port();
        drop(probe);

        let buffer = TimeshiftBuffer::new(0);
        let mut feed = TimeshiftFeed::new(buffer.clone(), None);
        feed.start(port);
        assert!(feed.running());
        let sender = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        sender.send_to(b"hello", (Ipv4Addr::LOCALHOST, port)).unwrap();
        let mut got = [0u8; 5];
        buffer.reader().read_exact(&mut got).unwrap();
        assert_eq!(&got, b"hello");

        drop(feed);
        let mut rest = Vec::new();
        buffer.reader().read_to_end(&mut rest).unwrap();
        assert!(rest.is_empty());
    }
}
