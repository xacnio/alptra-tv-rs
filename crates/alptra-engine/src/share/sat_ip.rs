//! A SAT>IP tuner over RTSP and RTP: one unicast reservation whose MPEG-TS goes to a sink.

use std::collections::HashMap;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpStream, ToSocketAddrs, UdpSocket};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use anyhow::{bail, Result};

use super::{lock, Cancel, Slot};

/// Where a tuner is sent: the query of a SAT>IP `SETUP`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SatIpTune {
    pub frequency_mhz: i32,
    pub symbol_rate_ksps: i32,
    pub polarisation: char,
    pub source: i32,
    /// "dvbs" or "dvbs2".
    pub delivery: String,
    /// None, or "qpsk", "8psk", "16apsk", "32apsk".
    pub modulation: Option<String>,
}

impl SatIpTune {
    pub fn new(frequency_mhz: i32, symbol_rate_ksps: i32, polarisation: char, source: i32) -> Self {
        Self { frequency_mhz, symbol_rate_ksps, polarisation, source, delivery: "dvbs2".into(), modulation: None }
    }

    pub fn query(&self) -> Result<String> {
        let pol = self.polarisation.to_ascii_lowercase();
        if !(100..=15000).contains(&self.frequency_mhz)
            || !(100..=100_000).contains(&self.symbol_rate_ksps)
            || !(1..=255).contains(&self.source)
            || !"hvlr".contains(pol)
            || !matches!(self.delivery.as_str(), "dvbs" | "dvbs2")
            || !matches!(self.modulation.as_deref(), None | Some("qpsk" | "8psk" | "16apsk" | "32apsk"))
        {
            bail!("Invalid SAT>IP tuning parameters");
        }
        let mut query = format!(
            "src={}&freq={}&pol={pol}&msys={}&sr={}",
            self.source, self.frequency_mhz, self.delivery, self.symbol_rate_ksps
        );
        if let Some(modulation) = &self.modulation {
            query.push_str("&mtype=");
            query.push_str(modulation);
        }
        query.push_str("&fec=auto&pids=all");
        Ok(query)
    }
}

pub mod sat_ip_rtp {
    /// The MPEG-TS inside an RTP packet (payload type 33): its offset and length, or None
    /// when it is not whole 188-byte packets.
    pub fn payload(packet: &[u8]) -> Option<(usize, usize)> {
        if packet.len() < 12 || packet[0] >> 6 != 2 || (packet[1] & 127) != 33 {
            return None;
        }
        let mut start = 12 + (packet[0] & 15) as usize * 4;
        if start > packet.len() {
            return None;
        }
        if packet[0] & 16 != 0 {
            if start + 4 > packet.len() {
                return None;
            }
            start += 4 + (((packet[start + 2] as usize) << 8) | packet[start + 3] as usize) * 4;
        }
        let padded = packet[0] & 32 != 0;
        let padding = if padded { packet[packet.len() - 1] as usize } else { 0 };
        if padded && padding == 0 {
            return None;
        }
        let end = packet.len().checked_sub(padding)?;
        if start >= end || !(end - start).is_multiple_of(188) {
            return None;
        }
        if (start..end).step_by(188).any(|p| packet[p] != 0x47) {
            return None;
        }
        Some((start, end - start))
    }
}

/// A tuner's state from the server's RTCP report.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SatIpSignal {
    /// 0 to 255.
    pub level: u8,
    pub locked: bool,
    /// 0 to 15.
    pub quality: u8,
}

/// Reads `tuner=feID,level,lock,quality,...` from an RTCP packet; the rest of it is skipped.
pub fn parse_signal(packet: &[u8]) -> Option<SatIpSignal> {
    let at = packet.windows(6).position(|w| w == b"tuner=")? + 6;
    let end = packet[at..].iter().position(|b| matches!(b, b';' | 0 | b'\r' | b'\n')).map_or(packet.len(), |n| at + n);
    let text = std::str::from_utf8(&packet[at..end]).ok()?;
    let fields: Vec<&str> = text.split(',').map(str::trim).collect();
    if fields.len() < 4 {
        return None;
    }
    let level: u16 = fields[1].parse().ok()?;
    let quality: u16 = fields[3].parse().ok()?;
    Some(SatIpSignal { level: level.min(255) as u8, locked: fields[2] == "1", quality: quality.min(15) as u8 })
}

/// Reports sent before a tune may arrive just after it.
const REPORT_SETTLES: Duration = Duration::from_millis(300);

/// Where a session's MPEG-TS goes, on its receiving thread.
pub type SatIpSink = Arc<dyn Fn(&[u8]) + Send + Sync>;

/// The whole of an open: name lookup, connect, SETUP, PLAY and the first packet.
const OPEN_BUDGET: Duration = Duration::from_secs(9);

/// One RTSP request and its answer.
const REQUEST_BUDGET: Duration = Duration::from_secs(3);

/// A blocked read looks this often whether it is to give up.
const POLL: Duration = Duration::from_millis(200);

struct Control {
    stream: TcpStream,
    reader: BufReader<TcpStream>,
    uri: String,
    /// The stream's own URI, or the server's root when it gave no stream id.
    base: String,
    has_stream_id: bool,
    session: String,
    sequence: u32,
}

/// One unicast SAT>IP tuner reservation; the sink gets validated MPEG-TS.
pub struct SatIpSession {
    sink: SatIpSink,
    stop: Cancel,
    control: Mutex<Option<Control>>,
    rtp: Mutex<Option<Arc<UdpSocket>>>,
    rtcp: Mutex<Option<UdpSocket>>,
    last_packet: Mutex<Option<Instant>>,
    tuned_at: Mutex<Instant>,
    signal: Mutex<Option<(SatIpSignal, Instant)>>,
    disposed: AtomicBool,
    threads: Mutex<Vec<JoinHandle<()>>>,
}

fn invalid(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message.to_string())
}

fn timed_out() -> io::Error {
    io::Error::new(io::ErrorKind::TimedOut, "no answer in time")
}

/// The last `name<number>` part of a `;` list; `range` takes the first of `a-b`.
fn header_value(text: &str, name: &str, range: bool) -> Option<i32> {
    let mut found = None;
    for part in text.split(';').map(str::trim) {
        if part.get(..name.len()).is_some_and(|head| head.eq_ignore_ascii_case(name)) {
            let rest = &part[name.len()..];
            let rest = if range { rest.split('-').next().unwrap_or_default() } else { rest };
            if let Ok(value) = rest.trim().parse() {
                found = Some(value);
            }
        }
    }
    found
}

impl SatIpSession {
    pub fn new(sink: SatIpSink) -> Arc<Self> {
        Arc::new(Self {
            sink,
            stop: Cancel::new(),
            control: Mutex::new(None),
            rtp: Mutex::new(None),
            rtcp: Mutex::new(None),
            last_packet: Mutex::new(None),
            tuned_at: Mutex::new(Instant::now()),
            signal: Mutex::new(None),
            disposed: AtomicBool::new(false),
            threads: Mutex::new(Vec::new()),
        })
    }

    /// When the last packet came.
    pub fn last_packet_at(&self) -> Option<Instant> {
        *lock(&self.last_packet)
    }

    pub fn is_open(&self) -> bool {
        !self.disposed.load(Ordering::SeqCst) && lock(&self.control).is_some()
    }

    /// The last report made after the last tune.
    pub fn signal(&self) -> Option<SatIpSignal> {
        let since = *lock(&self.tuned_at) + REPORT_SETTLES;
        lock(&self.signal).filter(|(_, at)| *at >= since).map(|(signal, _)| signal)
    }

    /// Whether the server sends RTCP reports at all.
    pub fn reports(&self) -> bool {
        lock(&self.signal).is_some()
    }

    /// Whether packets came after the last tune.
    pub fn sending(&self) -> bool {
        let since = *lock(&self.tuned_at) + REPORT_SETTLES;
        self.last_packet_at().is_some_and(|at| at >= since)
    }

    /// Reserves the tuner and waits for its first packet, within `within` and 9 seconds at most.
    pub fn open(
        self: &Arc<Self>,
        host: &str,
        port: i32,
        tune: &SatIpTune,
        within: Duration,
        cancel: Option<&Cancel>,
    ) -> Result<()> {
        if host.trim().is_empty()
            || host.chars().any(|c| c <= ' ' || "/?#@".contains(c))
            || !(1..=65535).contains(&port)
            || lock(&self.control).is_some()
        {
            bail!("Invalid SAT>IP endpoint");
        }
        let until = Instant::now() + within.min(OPEN_BUDGET);
        let result = self.open_within(host, port as u16, tune, until, cancel, true);
        if result.is_err() {
            self.dispose();
        }
        result
    }

    /// Reserves the tuner without waiting for a packet: a carrier with no signal sends none.
    pub fn reserve(self: &Arc<Self>, host: &str, port: i32, tune: &SatIpTune, cancel: Option<&Cancel>) -> Result<()> {
        if host.trim().is_empty()
            || host.chars().any(|c| c <= ' ' || "/?#@".contains(c))
            || !(1..=65535).contains(&port)
            || lock(&self.control).is_some()
        {
            bail!("Invalid SAT>IP endpoint");
        }
        let result = self.open_within(host, port as u16, tune, Instant::now() + OPEN_BUDGET, cancel, false);
        if result.is_err() {
            self.dispose();
        }
        result
    }

    /// Moves the open stream to another carrier with PLAY.
    pub fn retune(&self, tune: &SatIpTune) -> Result<()> {
        let query = tune.query()?;
        {
            let mut guard = lock(&self.control);
            let control = guard.as_mut().ok_or_else(|| io::Error::other("Session closed"))?;
            control.uri = format!("{}?{query}", control.base);
        }
        *lock(&self.tuned_at) = Instant::now();
        let abort = || self.stop.is_cancelled();
        let played = self.request("PLAY", "", Instant::now() + REQUEST_BUDGET, &abort);
        if let Some(control) = lock(&self.control).as_mut() {
            if control.has_stream_id {
                control.uri = control.base.clone();
            }
        }
        played?;
        Ok(())
    }

    fn open_within(
        self: &Arc<Self>,
        host: &str,
        port: u16,
        tune: &SatIpTune,
        until: Instant,
        cancel: Option<&Cancel>,
        wait_first: bool,
    ) -> Result<()> {
        let abort = || self.stop.is_cancelled() || cancel.is_some_and(Cancel::is_cancelled) || Instant::now() >= until;
        let address = (host, port)
            .to_socket_addrs()?
            .map(|a| a.ip())
            .find(IpAddr::is_ipv4)
            .ok_or_else(|| invalid("no IPv4 address for the SAT>IP server"))?;
        if abort() {
            return Err(timed_out().into());
        }
        let stream = TcpStream::connect_timeout(
            &SocketAddr::new(address, port),
            until.saturating_duration_since(Instant::now()).max(Duration::from_millis(1)),
        )?;

        // An even RTP port, and RTCP on the next, on the address the server is reached from.
        let local = match stream.local_addr()?.ip() {
            IpAddr::V4(v4) => v4,
            IpAddr::V6(_) => Ipv4Addr::UNSPECIFIED,
        };
        let mut pair = None;
        for _ in 0..64 {
            let rtp = UdpSocket::bind((local, 0))?;
            let even = rtp.local_addr()?.port();
            if even % 2 != 0 {
                continue;
            }
            if let Ok(rtcp) = UdpSocket::bind((local, even + 1)) {
                pair = Some((rtp, rtcp));
                break;
            }
        }
        let (rtp, rtcp) = pair.ok_or_else(|| io::Error::other("No RTP port pair available"))?;
        let local_port = rtp.local_addr()?.port();
        let rtp = Arc::new(rtp);
        let reports = rtcp.try_clone()?;
        *lock(&self.rtp) = Some(rtp.clone());
        *lock(&self.rtcp) = Some(rtcp);

        let authority = if host.contains(':') { format!("[{host}]:{port}") } else { format!("{host}:{port}") };
        *lock(&self.control) = Some(Control {
            reader: BufReader::new(stream.try_clone()?),
            stream,
            uri: format!("rtsp://{authority}/?{}", tune.query()?),
            base: format!("rtsp://{authority}/"),
            has_stream_id: false,
            session: String::new(),
            sequence: 0,
        });

        let transport_line = format!("Transport: RTP/AVP;unicast;client_port={local_port}-{}\r\n", local_port + 1);
        let setup = self.request("SETUP", &transport_line, until, &abort)?;
        let Some(sid) = setup.get("session").cloned() else { return Err(invalid("Missing SAT>IP session").into()) };
        let session = sid.split(';').next().unwrap_or_default().trim().to_string();
        if session.is_empty() || session.chars().count() > 256 || session.chars().any(char::is_whitespace) {
            return Err(invalid("Invalid SAT>IP session").into());
        }
        let transport = setup.get("transport").cloned().unwrap_or_default().to_ascii_lowercase();
        if !transport.contains("rtp/avp") || transport.contains("multicast") {
            return Err(invalid("Unsupported SAT>IP transport").into());
        }
        let server_port = header_value(&transport, "server_port=", true);
        let mut uri = None;
        if let Some(id) = setup.get("com.ses.streamid") {
            if id.is_empty() || id.len() > 10 || !id.bytes().all(|b| b.is_ascii_digit()) {
                return Err(invalid("Invalid SAT>IP stream id").into());
            }
            uri = Some(format!("rtsp://{authority}/stream={id}"));
        }
        if let Some(control) = lock(&self.control).as_mut() {
            control.session = session;
            if let Some(uri) = uri {
                control.base = uri.clone();
                control.has_stream_id = true;
                control.uri = uri;
            }
        }

        let first = Arc::new(Slot::<()>::default());
        let receiving = self.clone();
        let arrived = first.clone();
        let receive = thread::spawn(move || receiving.receive_loop(&rtp, address, server_port, &arrived));
        lock(&self.threads).push(receive);
        let reporting = self.clone();
        let report = thread::spawn(move || reporting.report_loop(&reports, address));
        lock(&self.threads).push(report);

        *lock(&self.tuned_at) = Instant::now();
        self.request("PLAY", "", until, &abort)?;
        if wait_first && first.wait(until.saturating_duration_since(Instant::now()), abort).is_none() {
            return Err(timed_out().into());
        }

        let timeout = header_value(&sid, "timeout=", false).unwrap_or(60);
        let interval = Duration::from_millis((timeout as i64 * 500).clamp(1000, 15000) as u64);
        let keeping = self.clone();
        let keep_alive = thread::spawn(move || keeping.keep_alive(interval));
        lock(&self.threads).push(keep_alive);
        Ok(())
    }

    fn receive_loop(&self, rtp: &UdpSocket, address: IpAddr, server_port: Option<i32>, first: &Slot<()>) {
        let mut buffer = vec![0u8; 65536];
        if rtp.set_read_timeout(Some(POLL)).is_err() {
            self.stop.cancel();
            return;
        }
        while !self.stop.is_cancelled() {
            let (length, from) = match rtp.recv_from(&mut buffer) {
                Ok(received) => received,
                Err(e) if matches!(e.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut) => continue,
                // A port-unreachable answer to something sent from this port says nothing.
                Err(e) if e.kind() == io::ErrorKind::ConnectionReset => continue,
                Err(_) => {
                    self.stop.cancel();
                    return;
                }
            };
            if from.ip() != address || server_port.is_some_and(|p| i32::from(from.port()) != p) {
                continue;
            }
            let Some((offset, size)) = sat_ip_rtp::payload(&buffer[..length]) else { continue };
            (self.sink)(&buffer[offset..offset + size]);
            *lock(&self.last_packet) = Some(Instant::now());
            first.set(());
        }
    }

    fn report_loop(&self, rtcp: &UdpSocket, address: IpAddr) {
        let mut buffer = vec![0u8; 4096];
        if rtcp.set_read_timeout(Some(POLL)).is_err() {
            return;
        }
        while !self.stop.is_cancelled() {
            let (length, from) = match rtcp.recv_from(&mut buffer) {
                Ok(received) => received,
                Err(e) if matches!(e.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut) => continue,
                Err(e) if e.kind() == io::ErrorKind::ConnectionReset => continue,
                Err(_) => return,
            };
            if from.ip() != address {
                continue;
            }
            if let Some(signal) = parse_signal(&buffer[..length]) {
                *lock(&self.signal) = Some((signal, Instant::now()));
            }
        }
    }

    fn keep_alive(&self, interval: Duration) {
        while !self.stop.wait(interval) {
            let abort = || self.stop.is_cancelled();
            if self.request("OPTIONS", "", Instant::now() + REQUEST_BUDGET, &abort).is_err() {
                self.stop.cancel();
                lock(&self.rtp).take();
                return;
            }
        }
    }

    fn request(
        &self,
        method: &str,
        extra: &str,
        until: Instant,
        abort: &dyn Fn() -> bool,
    ) -> io::Result<HashMap<String, String>> {
        let until = until.min(Instant::now() + REQUEST_BUDGET);
        let mut guard = lock(&self.control);
        let control = guard.as_mut().ok_or_else(|| io::Error::other("Session closed"))?;
        control.sequence += 1;
        let sequence = control.sequence;
        let session = if control.session.is_empty() { String::new() } else { format!("Session: {}\r\n", control.session) };
        let text = format!(
            "{method} {} RTSP/1.0\r\nCSeq: {sequence}\r\nUser-Agent: Alptra-TV\r\n{session}{extra}\r\n",
            control.uri
        );
        control.stream.set_write_timeout(Some(until.saturating_duration_since(Instant::now()).max(Duration::from_millis(1))))?;
        control.stream.write_all(text.as_bytes())?;

        let mut count = 0usize;
        let status = read_line(control, &mut count, until, abort)?;
        let status: Vec<&str> = status.split(' ').collect();
        if status.len() < 2 || status[0] != "RTSP/1.0" {
            return Err(invalid("Invalid RTSP status"));
        }
        let code = status[1].to_string();
        let mut headers = HashMap::new();
        loop {
            let line = read_line(control, &mut count, until, abort)?;
            if line.is_empty() {
                break;
            }
            let colon = line.find(':').filter(|c| *c >= 1).ok_or_else(|| invalid("Invalid RTSP header"))?;
            headers.insert(line[..colon].to_ascii_lowercase(), line[colon + 1..].trim().to_string());
        }
        if headers.get("cseq").map(String::as_str) != Some(sequence.to_string().as_str()) {
            return Err(invalid("RTSP sequence mismatch"));
        }
        let mut length = 0usize;
        if let Some(value) = headers.get("content-length") {
            length = value.trim().parse::<i32>().ok().filter(|l| (0..=65536).contains(l)).ok_or_else(|| invalid("Invalid RTSP body length"))?
                as usize;
        }
        let mut body = vec![0u8; length];
        let mut read = 0;
        while read < length {
            set_poll(control, until, abort)?;
            match control.reader.read(&mut body[read..]) {
                Ok(0) => return Err(invalid("Invalid RTSP response")),
                Ok(n) => read += n,
                Err(e) if matches!(e.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut) => continue,
                Err(e) => return Err(e),
            }
        }
        if code != "200" {
            return Err(io::Error::other(format!("SAT>IP RTSP {code}")));
        }
        Ok(headers)
    }

    /// Ends the reservation: TEARDOWN, the sockets closed, the threads done.
    pub fn dispose(&self) {
        if self.disposed.swap(true, Ordering::SeqCst) {
            return;
        }
        self.stop.cancel();
        lock(&self.rtp).take();
        lock(&self.rtcp).take();
        let has_session = lock(&self.control).as_ref().is_some_and(|c| !c.session.is_empty());
        if has_session {
            let _ = self.request("TEARDOWN", "", Instant::now() + REQUEST_BUDGET, &|| false);
        }
        if let Some(control) = lock(&self.control).take() {
            let _ = control.stream.shutdown(std::net::Shutdown::Both);
        }
        let threads: Vec<_> = lock(&self.threads).drain(..).collect();
        let current = thread::current().id();
        for handle in threads {
            if handle.thread().id() != current {
                let _ = handle.join();
            }
        }
    }
}

impl Drop for SatIpSession {
    fn drop(&mut self) {
        self.stop.cancel();
    }
}

fn set_poll(control: &Control, until: Instant, abort: &dyn Fn() -> bool) -> io::Result<()> {
    if abort() {
        return Err(timed_out());
    }
    let left = until.saturating_duration_since(Instant::now());
    if left.is_zero() {
        return Err(timed_out());
    }
    control.stream.set_read_timeout(Some(left.min(POLL)))
}

/// One line of the answer, without its CR LF; 32768 bytes at most over the whole head.
fn read_line(control: &mut Control, count: &mut usize, until: Instant, abort: &dyn Fn() -> bool) -> io::Result<String> {
    let mut line = String::new();
    loop {
        set_poll(control, until, abort)?;
        let available = match control.reader.fill_buf() {
            Ok(bytes) => bytes,
            Err(e) if matches!(e.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut) => continue,
            Err(e) => return Err(e),
        };
        if available.is_empty() {
            return Err(invalid("Invalid RTSP response"));
        }
        let mut used = 0;
        let mut done = false;
        for &b in available {
            used += 1;
            *count += 1;
            if *count > 32768 {
                return Err(invalid("Invalid RTSP response"));
            }
            if b == b'\n' {
                done = true;
                break;
            }
            line.push(b as char);
        }
        control.reader.consume(used);
        if done {
            return Ok(line.trim_end_matches('\r').to_string());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;

    #[test]
    fn tune_query() {
        let mut tune = SatIpTune::new(11054, 29900, 'H', 1);
        assert_eq!(tune.query().unwrap(), "src=1&freq=11054&pol=h&msys=dvbs2&sr=29900&fec=auto&pids=all");
        tune.modulation = Some("8psk".into());
        tune.delivery = "dvbs".into();
        assert_eq!(tune.query().unwrap(), "src=1&freq=11054&pol=h&msys=dvbs&sr=29900&mtype=8psk&fec=auto&pids=all");
        tune.polarisation = 'x';
        assert!(tune.query().is_err());
        assert!(SatIpTune::new(99, 29900, 'v', 1).query().is_err());
        assert!(SatIpTune::new(11054, 29900, 'v', 0).query().is_err());
    }

    #[test]
    fn signal_from_rtcp() {
        let mut packet = vec![0x80, 204, 0, 20, 0, 0, 0, 0];
        packet.extend_from_slice(b"SES1\0\0\0\0ver=1.0;src=1;tuner=1,224,1,13,11054.00,h,dvbs2,8psk,on,0.35,29900,34;pids=0\0");
        assert_eq!(parse_signal(&packet), Some(SatIpSignal { level: 224, locked: true, quality: 13 }));
        assert_eq!(
            parse_signal(b"tuner=2,40,0,0,,,,,,,,"),
            Some(SatIpSignal { level: 40, locked: false, quality: 0 })
        );
        assert_eq!(parse_signal(b"ver=1.0;src=1"), None);
        assert_eq!(parse_signal(b"tuner=1,x,1,3"), None);
    }

    fn rtp(first: u8, extra: &[u8], packets: usize, padding: usize) -> Vec<u8> {
        let mut packet = vec![first, 33, 0, 1, 0, 0, 0, 0, 0, 0, 0, 0];
        packet.extend_from_slice(extra);
        for _ in 0..packets {
            let mut ts = vec![0u8; 188];
            ts[0] = 0x47;
            packet.extend_from_slice(&ts);
        }
        if padding > 0 {
            packet.extend(std::iter::repeat_n(0, padding - 1));
            packet.push(padding as u8);
        }
        packet
    }

    #[test]
    fn rtp_payloads() {
        assert_eq!(sat_ip_rtp::payload(&rtp(0x80, &[], 7, 0)), Some((12, 7 * 188)));
        // One CSRC, then an extension of one word.
        assert_eq!(sat_ip_rtp::payload(&rtp(0x91, &[0, 0, 0, 0, 0, 0, 0, 1, 9, 9, 9, 9], 1, 0)), Some((24, 188)));
        assert_eq!(sat_ip_rtp::payload(&rtp(0xa0, &[], 2, 4)), Some((12, 376)));
        assert_eq!(sat_ip_rtp::payload(&rtp(0x40, &[], 1, 0)), None);
        let mut wrong = rtp(0x80, &[], 1, 0);
        wrong[12] = 0;
        assert_eq!(sat_ip_rtp::payload(&wrong), None);
        assert_eq!(sat_ip_rtp::payload(&rtp(0x80, &[], 0, 0)), None);
        let mut type_ = rtp(0x80, &[], 1, 0);
        type_[1] = 96;
        assert_eq!(sat_ip_rtp::payload(&type_), None);
    }

    /// A one-shot RTSP server on 127.0.0.1: answers SETUP, PLAY (sending RTP) and TEARDOWN.
    #[test]
    fn opens_streams_and_tears_down() {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut writer = stream;
            let mut client_port = 0u16;
            let mut methods = Vec::new();
            let sender = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
            loop {
                let mut head = Vec::new();
                loop {
                    let mut line = String::new();
                    if reader.read_line(&mut line).unwrap() == 0 {
                        return methods;
                    }
                    if line == "\r\n" {
                        break;
                    }
                    head.push(line.trim_end().to_string());
                }
                let method = head[0].split(' ').next().unwrap().to_string();
                let cseq = head.iter().find_map(|h| h.strip_prefix("CSeq: ")).unwrap().to_string();
                if let Some(t) = head.iter().find_map(|h| h.strip_prefix("Transport: ")) {
                    let ports = t.split("client_port=").nth(1).unwrap();
                    client_port = ports.split('-').next().unwrap().parse().unwrap();
                }
                let extra = match method.as_str() {
                    "SETUP" => format!(
                        "Session: 12345678;timeout=30\r\nTransport: RTP/AVP;unicast;client_port={client_port}-{};server_port={}-{}\r\ncom.ses.streamID: 3\r\n",
                        client_port + 1,
                        sender.local_addr().unwrap().port(),
                        sender.local_addr().unwrap().port() + 1
                    ),
                    _ => String::new(),
                };
                write!(writer, "RTSP/1.0 200 OK\r\nCSeq: {cseq}\r\n{extra}\r\n").unwrap();
                if method == "PLAY" {
                    sender.send_to(&rtp(0x80, &[], 7, 0), (Ipv4Addr::LOCALHOST, client_port)).unwrap();
                }
                methods.push(head[0].clone());
                if method == "TEARDOWN" {
                    return methods;
                }
            }
        });

        let got = Arc::new(Mutex::new(0usize));
        let counting = got.clone();
        let session = SatIpSession::new(Arc::new(move |ts: &[u8]| *lock(&counting) += ts.len()));
        session.open("127.0.0.1", port as i32, &SatIpTune::new(11054, 29900, 'h', 1), Duration::from_secs(5), None).unwrap();
        assert!(session.is_open());
        assert_eq!(*lock(&got), 7 * 188);
        session.dispose();
        assert!(!session.is_open());
        let methods = server.join().unwrap();
        assert!(methods[0].starts_with("SETUP rtsp://127.0.0.1:"));
        assert!(methods[0].contains("/?src=1&freq=11054&pol=h&msys=dvbs2&sr=29900&fec=auto&pids=all"));
        assert!(methods[1].starts_with("PLAY rtsp://127.0.0.1:") && methods[1].contains("/stream=3"));
        assert!(methods[2].starts_with("TEARDOWN"));
    }
}
