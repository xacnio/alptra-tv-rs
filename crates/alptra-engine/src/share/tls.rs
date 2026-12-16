//! TLS for tuner sharing: the allowed versions and suites, the server's configuration,
//! the client's pinned certificate check, and a connection one thread reads while
//! others write.

use std::fmt;
use std::io::{self, Read, Write};
use std::net::TcpStream;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::{verify_tls12_signature, verify_tls13_signature, CryptoProvider};
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::server::{ClientHello, ResolvesServerCert};
use rustls::sign::CertifiedKey;
use rustls::{CipherSuite, ClientConfig, Connection, DigitallySignedStruct, ServerConfig, SignatureScheme};

use super::lock;
use super::share_protocol::{self, TLS12_SUITES};

/// The host name a client sends; no CA and no host name are checked, the fingerprint is.
pub const TARGET_HOST: &str = "alptra-tuner";

/// How often a blocked read looks whether the connection is being closed.
const POLL: Duration = Duration::from_millis(200);

/// A write the peer does not take within this closes the connection.
const WRITE_TIMEOUT: Duration = Duration::from_secs(45);

/// TLS 1.3 with any of its suites, TLS 1.2 with the three ECDHE-ECDSA AEAD suites only.
// ring builds without extra tools on MSVC; post-quantum key exchange is not part of the format.
#[allow(deprecated)]
pub fn provider() -> Arc<CryptoProvider> {
    let mut provider = rustls::crypto::ring::default_provider();
    provider.cipher_suites.retain(|s| match s {
        rustls::SupportedCipherSuite::Tls13(_) => true,
        rustls::SupportedCipherSuite::Tls12(_) => TLS12_SUITES.contains(&s.suite()),
    });
    Arc::new(provider)
}

/// Cryptographic random bytes.
pub fn fill_random(bytes: &mut [u8]) {
    #[allow(deprecated)]
    let provider = rustls::crypto::ring::default_provider();
    provider.secure_random.fill(bytes).expect("the system random number generator failed");
}

const VERSIONS: &[&rustls::SupportedProtocolVersion] = &[&rustls::version::TLS13, &rustls::version::TLS12];

#[derive(Debug)]
struct OneCertificate(Arc<CertifiedKey>);

impl ResolvesServerCert for OneCertificate {
    fn resolve(&self, _: ClientHello<'_>) -> Option<Arc<CertifiedKey>> {
        Some(self.0.clone())
    }
}

pub fn server_config(certificate: Arc<CertifiedKey>) -> Result<Arc<ServerConfig>, rustls::Error> {
    let config = ServerConfig::builder_with_provider(provider())
        .with_protocol_versions(VERSIONS)?
        .with_no_client_auth()
        .with_cert_resolver(Arc::new(OneCertificate(certificate)));
    Ok(Arc::new(config))
}

/// What the client's check saw: the certificate's fingerprint, and whether it was not the pinned one.
#[derive(Default)]
pub struct Seen {
    pub fingerprint: Mutex<Option<String>>,
    pub mismatch: AtomicBool,
}

/// No CA and no host name: the fingerprint is the check. Without a pin any
/// certificate is taken (pairing only); the handshake signature is checked either way.
struct PinnedVerifier {
    pinned: Option<String>,
    seen: Arc<Seen>,
    provider: Arc<CryptoProvider>,
}

impl fmt::Debug for PinnedVerifier {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PinnedVerifier").field("pinned", &self.pinned).finish()
    }
}

impl ServerCertVerifier for PinnedVerifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        let seen = share_protocol::fingerprint(end_entity.as_ref());
        *lock(&self.seen.fingerprint) = Some(seen.clone());
        let Some(pinned) = &self.pinned else { return Ok(ServerCertVerified::assertion()) };
        if share_protocol::fixed_time_equals(seen.as_bytes(), pinned.to_lowercase().as_bytes()) {
            Ok(ServerCertVerified::assertion())
        } else {
            self.seen.mismatch.store(true, Ordering::SeqCst);
            Err(rustls::Error::General("not the pinned certificate".into()))
        }
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        verify_tls12_signature(message, cert, dss, &self.provider.signature_verification_algorithms)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        verify_tls13_signature(message, cert, dss, &self.provider.signature_verification_algorithms)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.provider.signature_verification_algorithms.supported_schemes()
    }
}

pub fn client_config(pinned: Option<&str>, seen: Arc<Seen>) -> Result<Arc<ClientConfig>, rustls::Error> {
    let provider = provider();
    let verifier = PinnedVerifier { pinned: pinned.map(String::from), seen, provider: provider.clone() };
    let config = ClientConfig::builder_with_provider(provider)
        .with_protocol_versions(VERSIONS)?
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(verifier))
        .with_no_client_auth();
    Ok(Arc::new(config))
}

/// One TLS connection over a TCP socket. One thread reads (through [`TlsChannel::reader`]);
/// any thread writes, one write at a time. [`TlsChannel::close`] ends a blocked read soon.
pub struct TlsChannel {
    conn: Mutex<Connection>,
    socket: TcpStream,
    write_lock: Mutex<()>,
    closed: AtomicBool,
    read_deadline: Mutex<Option<Instant>>,
    /// TLS read off the socket that rustls could not take yet: its plaintext buffer (16 KiB) was full.
    unread: Mutex<Vec<u8>>,
}

fn closed_error() -> io::Error {
    io::Error::new(io::ErrorKind::ConnectionAborted, "the connection was closed")
}

fn tls_error(error: rustls::Error) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, error)
}

impl TlsChannel {
    pub fn new(socket: TcpStream, conn: Connection) -> io::Result<Arc<Self>> {
        socket.set_read_timeout(Some(POLL))?;
        socket.set_write_timeout(Some(WRITE_TIMEOUT))?;
        Ok(Arc::new(Self {
            conn: Mutex::new(conn),
            socket,
            write_lock: Mutex::new(()),
            closed: AtomicBool::new(false),
            read_deadline: Mutex::new(None),
            unread: Mutex::new(Vec::new()),
        }))
    }

    pub fn is_closed(&self) -> bool {
        self.closed.load(Ordering::SeqCst)
    }

    /// Closes the socket: a blocked read or write ends with an error.
    pub fn close(&self) {
        self.closed.store(true, Ordering::SeqCst);
        let _ = self.socket.shutdown(std::net::Shutdown::Both);
    }

    /// Reads past this moment fail with a timeout; None lets them wait.
    pub fn set_read_deadline(&self, deadline: Option<Instant>) {
        *lock(&self.read_deadline) = deadline;
    }

    /// The negotiated version and suite, for the allowed-versions-and-suites check.
    pub fn negotiated(&self) -> (Option<rustls::ProtocolVersion>, Option<CipherSuite>) {
        let conn = lock(&self.conn);
        (conn.protocol_version(), conn.negotiated_cipher_suite().map(|s| s.suite()))
    }

    /// Runs the handshake, until `deadline` at most.
    pub fn handshake(&self, deadline: Option<Instant>) -> io::Result<()> {
        loop {
            self.flush_pending()?;
            if !lock(&self.conn).is_handshaking() {
                return Ok(());
            }
            if !self.receive(deadline)? {
                return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "closed during the handshake"));
            }
        }
    }

    /// Reads TLS records off the socket and processes them; false at the end of the stream.
    fn receive(&self, deadline: Option<Instant>) -> io::Result<bool> {
        // What was read before goes first; the socket waits until rustls has taken it all.
        {
            let mut unread = lock(&self.unread);
            if !unread.is_empty() {
                let taken = self.take_tls(&unread)?;
                unread.drain(..taken);
                return Ok(true);
            }
        }
        let mut buffer = [0u8; 16 * 1024];
        let read = loop {
            if self.is_closed() {
                return Err(closed_error());
            }
            let deadline = deadline.or(*lock(&self.read_deadline));
            if deadline.is_some_and(|d| Instant::now() >= d) {
                return Err(io::Error::new(io::ErrorKind::TimedOut, "no answer in time"));
            }
            match (&self.socket).read(&mut buffer) {
                Ok(n) => break n,
                Err(e) if matches!(e.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut) => continue,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(e),
            }
        };
        if read == 0 {
            let _ = lock(&self.conn).read_tls(&mut &buffer[..0]);
            return Ok(false);
        }
        let taken = self.take_tls(&buffer[..read])?;
        if taken < read {
            lock(&self.unread).extend_from_slice(&buffer[taken..read]);
        }
        Ok(true)
    }

    /// Gives rustls what it takes of `data` and processes it; how much it took. A fast stream fills its
    /// plaintext buffer before 16 KiB of TLS is in: the rest waits for the reader to empty it.
    fn take_tls(&self, data: &[u8]) -> io::Result<usize> {
        let mut conn = lock(&self.conn);
        let mut input = data;
        while !input.is_empty() {
            if let Err(e) = conn.read_tls(&mut input) {
                let waiting = conn.process_new_packets().map_or(0, |state| state.plaintext_bytes_to_read());
                if waiting > 0 {
                    break;
                }
                return Err(e);
            }
            if let Err(e) = conn.process_new_packets() {
                // The alert goes out before the connection is given up.
                drop(conn);
                let _ = self.flush_pending();
                return Err(tls_error(e));
            }
        }
        Ok(data.len() - input.len())
    }

    /// Sends whatever TLS has queued (handshake messages, alerts, tickets).
    fn flush_pending(&self) -> io::Result<()> {
        self.write_all(&[])
    }

    /// Encrypts and sends `data`.
    pub fn write_all(&self, data: &[u8]) -> io::Result<()> {
        let mut rest = data;
        loop {
            if self.is_closed() {
                return Err(closed_error());
            }
            let mut conn = lock(&self.conn);
            let taken = if rest.is_empty() { 0 } else { conn.writer().write(rest)? };
            rest = &rest[taken..];
            let mut out = Vec::new();
            while conn.wants_write() {
                conn.write_tls(&mut out)?;
            }
            // Taken before the connection is let go: records reach the socket in the order they were made.
            let _writing = lock(&self.write_lock);
            drop(conn);
            if !out.is_empty() {
                (&self.socket).write_all(&out)?;
            }
            if rest.is_empty() {
                return Ok(());
            }
            if taken == 0 && out.is_empty() {
                return Err(io::Error::new(io::ErrorKind::WriteZero, "TLS took nothing"));
            }
        }
    }

    pub fn reader(self: &Arc<Self>) -> TlsReader {
        TlsReader(self.clone())
    }
}

/// The plaintext side of a [`TlsChannel`]; a clean end and an unannounced one both read as 0.
pub struct TlsReader(Arc<TlsChannel>);

impl Read for TlsReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        loop {
            {
                let mut conn = lock(&self.0.conn);
                match conn.reader().read(buf) {
                    Ok(n) => return Ok(n),
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock => {}
                    Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => return Ok(0),
                    Err(e) => return Err(e),
                }
            }
            if !self.0.receive(None)? {
                continue;
            }
            // A key update or a ticket may want an answer.
            if lock(&self.0.conn).wants_write() {
                self.0.flush_pending()?;
            }
        }
    }
}
