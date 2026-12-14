//! OAuth for installed applications: the system browser, a loopback redirect to a free
//! port, PKCE (S256), and only the drive.appdata scope: the application's own hidden folder, nothing else of the
//! user's Drive.

use std::collections::HashMap;
use std::fmt;
use std::io::{self, Read, Write};
use std::net::{Ipv4Addr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::Result;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use serde_json::Value;
use sha2::{Digest, Sha256};

use super::sync_format::segment;
use crate::iptv::refresher::{unescape_data_string, Cancelled};

/// Where the refresh token is kept; the application encrypts it (`token_store`).
pub trait SyncTokenVault: Send + Sync {
    fn read(&self) -> Option<String>;

    /// Keeps the token, or forgets it for none.
    fn write(&self, refresh_token: Option<&str>);
}

/// Signing in failed, or the saved sign-in is no longer accepted.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SyncAuthError {
    pub message: String,
    /// Google refused the saved token: the user has to sign in again.
    pub signed_out: bool,
}

impl SyncAuthError {
    pub fn new(message: impl Into<String>, signed_out: bool) -> Self {
        Self { message: message.into(), signed_out }
    }
}

impl fmt::Display for SyncAuthError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for SyncAuthError {}

// Desktop OAuth client, set at build time and masked by build.rs. Sync is off while either is empty.
include!(concat!(env!("OUT_DIR"), "/oauth_client.rs"));

fn client_id() -> &'static str {
    static VALUE: OnceLock<String> = OnceLock::new();
    VALUE.get_or_init(|| unmask(CLIENT_ID_SEED, CLIENT_ID_DATA))
}

fn client_secret() -> &'static str {
    static VALUE: OnceLock<String> = OnceLock::new();
    VALUE.get_or_init(|| unmask(CLIENT_SECRET_SEED, CLIENT_SECRET_DATA))
}

// Same xorshift keystream as build.rs.
fn unmask(seed: u64, data: &[u8]) -> String {
    let mut x = std::hint::black_box(seed) | 1;
    let bytes = data
        .iter()
        .map(|b| {
            x ^= x >> 12;
            x ^= x << 25;
            x ^= x >> 27;
            b ^ (x.wrapping_mul(0x2545_F491_4F6C_DD1D) >> 56) as u8
        })
        .collect();
    String::from_utf8(bytes).unwrap_or_default()
}

pub const SCOPE: &str = "https://www.googleapis.com/auth/drive.appdata";

const AUTHORIZE_ENDPOINT: &str = "https://accounts.google.com/o/oauth2/v2/auth";
const TOKEN_ENDPOINT: &str = "https://oauth2.googleapis.com/token";
const REVOKE_ENDPOINT: &str = "https://oauth2.googleapis.com/revoke";

/// The longest request line or header line the loopback listener reads.
pub(crate) const MAX_REQUEST_LINE: usize = 8 * 1024;

/// How long one browser connection to the loopback listener may take.
pub(crate) const CONNECTION_TIMEOUT: Duration = Duration::from_secs(10);

/// Sign-in gives up after five minutes.
const SIGN_IN_TIMEOUT: Duration = Duration::from_secs(5 * 60);

pub fn is_configured() -> bool {
    !client_id().is_empty() && !client_secret().is_empty()
}

/// The token read once and kept: whether sync can run is asked at every change, often on the window's thread.
struct CachedVault {
    inner: Box<dyn SyncTokenVault>,
    token: Mutex<Option<Option<String>>>,
}

impl CachedVault {
    fn read(&self) -> Option<String> {
        let mut token = self.token.lock().unwrap_or_else(|e| e.into_inner());
        token.get_or_insert_with(|| self.inner.read()).clone()
    }

    fn write(&self, refresh_token: Option<&str>) {
        let mut token = self.token.lock().unwrap_or_else(|e| e.into_inner());
        self.inner.write(refresh_token);
        *token = Some(refresh_token.map(str::to_owned));
    }
}

pub struct GoogleOAuth {
    http: ureq::Agent,
    vault: CachedVault,
    access: Mutex<Option<(String, Instant)>>,
}

impl GoogleOAuth {
    pub fn new(http: ureq::Agent, vault: Box<dyn SyncTokenVault>) -> Self {
        Self { http, vault: CachedVault { inner: vault, token: Mutex::new(None) }, access: Mutex::new(None) }
    }

    pub fn is_signed_in(&self) -> bool {
        self.vault.read().is_some_and(|token| !token.is_empty())
    }

    /// Opens Google's consent page through `open_browser` and waits for it to come back to this computer. The page
    /// the browser is left on says `done_page`.
    pub fn sign_in(
        &self,
        done_page: &str,
        open_browser: &dyn Fn(&str) -> Result<()>,
        cancel: &AtomicBool,
    ) -> Result<()> {
        if !is_configured() {
            return Err(SyncAuthError::new("Sync is not set up in this build.", false).into());
        }

        // A refresh token every time, also after signing out and in again.
        let token = authorize(
            &self.http,
            SCOPE,
            "&access_type=offline&prompt=consent",
            done_page,
            &|| self.vault.write(None),
            open_browser,
            cancel,
        )?;

        let refresh = token.get("refresh_token").and_then(Value::as_str).filter(|token| !token.is_empty());
        let Some(refresh) = refresh else {
            return Err(SyncAuthError::new("Google did not send a lasting sign-in.", false).into());
        };

        self.vault.write(Some(refresh));
        let mut access = self.access.lock().unwrap_or_else(|e| e.into_inner());
        remember(&mut access, &token)?;
        Ok(())
    }

    /// Forgets the tokens here, and asks Google to forget them too where it can be reached.
    pub fn sign_out(&self) {
        let refresh = self.vault.read();
        self.vault.write(None);
        *self.access.lock().unwrap_or_else(|e| e.into_inner()) = None;
        let Some(refresh) = refresh else {
            return;
        };
        // Signed out here regardless; the token lapses at Google.
        let _ = self.http.post(REVOKE_ENDPOINT).send_form(&[("token", refresh.as_str())]);
    }

    /// A current access token, renewed from the refresh token as it runs out.
    pub fn access_token(&self, renew: bool, cancel: &AtomicBool) -> Result<String> {
        let mut access = self.access.lock().unwrap_or_else(|e| e.into_inner());
        if cancel.load(Ordering::Relaxed) {
            return Err(Cancelled.into());
        }
        if !renew {
            if let Some((held, expires)) = access.as_ref() {
                if Instant::now() < *expires {
                    return Ok(held.clone());
                }
            }
        }

        let Some(refresh) = self.vault.read().filter(|token| !token.is_empty()) else {
            return Err(SyncAuthError::new("Not signed in.", true).into());
        };

        let token = post_token(
            &self.http,
            &[
                ("refresh_token", refresh.as_str()),
                ("client_id", client_id()),
                ("client_secret", client_secret()),
                ("grant_type", "refresh_token"),
            ],
            &|| self.vault.write(None),
        )?;
        remember(&mut access, &token)
    }
}

fn remember(access: &mut Option<(String, Instant)>, token: &serde_json::Map<String, Value>) -> Result<String> {
    let given = token.get("access_token").and_then(Value::as_str).unwrap_or_default();
    if given.is_empty() {
        return Err(SyncAuthError::new("Google did not send an access token.", false).into());
    }
    let seconds =
        token.get("expires_in").and_then(Value::as_i64).and_then(|seconds| i32::try_from(seconds).ok()).unwrap_or(3600);
    // A minute early, so a token is never sent as it runs out.
    let lasting = (i64::from(seconds) - 60).max(30) as u64;
    *access = Some((given.to_owned(), Instant::now() + Duration::from_secs(lasting)));
    Ok(given.to_owned())
}

/// The browser's consent and the code exchange; `revoked` runs when Google says invalid_grant.
fn authorize(
    http: &ureq::Agent,
    scope: &str,
    access: &str,
    done_page: &str,
    revoked: &dyn Fn(),
    open_browser: &dyn Fn(&str) -> Result<()>,
    cancel: &AtomicBool,
) -> Result<serde_json::Map<String, Value>> {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
    let port = listener.local_addr()?.port();
    let redirect = format!("http://127.0.0.1:{port}/");

    let verifier = base64_url(&random_bytes(32)?);
    let challenge = base64_url(&Sha256::digest(verifier.as_bytes()));
    let state = base64_url(&random_bytes(16)?);

    let url = format!(
        "{AUTHORIZE_ENDPOINT}?client_id={}&redirect_uri={}&response_type=code&scope={}&code_challenge={challenge}\
         &code_challenge_method=S256&state={state}{access}",
        segment(client_id()),
        segment(&redirect),
        segment(scope),
    );
    open_browser(&url)?;

    let answer = await_redirect(&listener, &state, done_page, Instant::now() + SIGN_IN_TIMEOUT, cancel)?;

    if let Some(error) = answer.get("error") {
        return Err(SyncAuthError::new(format!("Google did not allow the sign-in: {error}"), false).into());
    }
    let Some(code) = answer.get("code").filter(|code| !code.is_empty()) else {
        return Err(SyncAuthError::new("Google did not send a sign-in code.", false).into());
    };

    post_token(
        http,
        &[
            ("code", code.as_str()),
            ("client_id", client_id()),
            ("client_secret", client_secret()),
            ("redirect_uri", redirect.as_str()),
            ("grant_type", "authorization_code"),
            ("code_verifier", verifier.as_str()),
        ],
        revoked,
    )
}

fn post_token(http: &ureq::Agent, form: &[(&str, &str)], revoked: &dyn Fn()) -> Result<serde_json::Map<String, Value>> {
    let (status, body) = match http.post(TOKEN_ENDPOINT).send_form(form) {
        Ok(response) => (response.status(), response.into_string()?),
        Err(ureq::Error::Status(status, response)) => (status, response.into_string().unwrap_or_default()),
        Err(error) => return Err(error.into()),
    };
    if !(200..300).contains(&status) {
        // invalid_grant: the token was revoked, expired or the password changed.
        let invalid = body.contains("invalid_grant");
        if invalid {
            revoked();
        }
        let message = if invalid {
            "The Google sign-in is no longer valid. Sign in again.".to_owned()
        } else {
            format!("Google refused the sign-in (HTTP {status}).")
        };
        return Err(SyncAuthError::new(message, invalid).into());
    }
    match serde_json::from_str::<Value>(&body)? {
        Value::Object(token) => Ok(token),
        _ => Err(anyhow::anyhow!("Google sent an answer that is not a token.")),
    }
}

/// The browser's request to the loopback address that carries `state`: its query, answered with a page saying it
/// can be closed. Anything else (a favicon, another state, an over-long or slow request) is turned away and the
/// listener goes on waiting, until `deadline` or `cancel` ends it.
pub(crate) fn await_redirect(
    listener: &TcpListener,
    state: &str,
    done_page: &str,
    deadline: Instant,
    cancel: &AtomicBool,
) -> Result<HashMap<String, String>> {
    listener.set_nonblocking(true)?;
    loop {
        if cancel.load(Ordering::Relaxed) || Instant::now() >= deadline {
            return Err(Cancelled.into());
        }
        let stream = match listener.accept() {
            Ok((stream, _)) => stream,
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                thread::sleep(Duration::from_millis(50));
                continue;
            }
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(error.into()),
        };
        let until = (Instant::now() + CONNECTION_TIMEOUT).min(deadline);
        // One slow, broken or over-long connection; the next one may be the browser's.
        if let Ok(Some(query)) = answer(stream, state, done_page, until) {
            return Ok(query);
        }
    }
}

/// Reads lines from a connection until a deadline.
struct LineReader {
    stream: TcpStream,
    buffer: Vec<u8>,
    at: usize,
    until: Instant,
}

impl LineReader {
    /// One line of ASCII, at most `MAX_REQUEST_LINE` bytes; none at the end of the stream.
    fn line(&mut self) -> io::Result<Option<String>> {
        let mut line = Vec::new();
        loop {
            if self.at == self.buffer.len() {
                let left = self.until.saturating_duration_since(Instant::now());
                if left.is_zero() {
                    return Err(io::ErrorKind::TimedOut.into());
                }
                self.stream.set_read_timeout(Some(left))?;
                let mut chunk = [0u8; 1024];
                let read = self.stream.read(&mut chunk)?;
                if read == 0 {
                    return Ok((!line.is_empty()).then(|| ascii(&line)));
                }
                self.buffer = chunk[..read].to_vec();
                self.at = 0;
            }
            let byte = self.buffer[self.at];
            self.at += 1;
            if byte == b'\n' {
                break;
            }
            if line.len() >= MAX_REQUEST_LINE {
                return Err(io::Error::new(io::ErrorKind::InvalidData, "The request line is too long."));
            }
            line.push(byte);
        }
        let mut text = ascii(&line);
        while text.ends_with('\r') {
            text.pop();
        }
        Ok(Some(text))
    }
}

fn ascii(bytes: &[u8]) -> String {
    bytes.iter().map(|&b| if b.is_ascii() { b as char } else { '?' }).collect()
}

/// One connection: the query when it is the answer with our state, else none.
fn answer(
    stream: TcpStream,
    state: &str,
    done_page: &str,
    until: Instant,
) -> io::Result<Option<HashMap<String, String>>> {
    stream.set_nonblocking(false)?;
    let mut reader = LineReader { stream, buffer: Vec::new(), at: 0, until };
    let line = reader.line()?;

    // The headers are read to their end: a socket closed with them still unread is reset, and the browser shows
    // an error instead of the page.
    let mut headers = 0;
    while reader.line()?.is_some_and(|header| !header.is_empty()) {
        headers += 1;
        if headers > 100 {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "Too many header lines."));
        }
    }

    // The request line: "GET /?code=...&state=... HTTP/1.1".
    let line = line.unwrap_or_default();
    let target = line.split(' ').nth(1).unwrap_or_default();
    let query = target.strip_prefix("/?").map(parse_query);
    // Ours only when it carries the state this sign-in made, compared in constant time.
    let ours = query
        .as_ref()
        .and_then(|query| query.get("state"))
        .is_some_and(|given| fixed_time_equals(given.as_bytes(), state.as_bytes()));

    let page = format!(
        "<!doctype html><meta charset=\"utf-8\"><title>Alptra TV</title>\
         <body style=\"font-family:Segoe UI,sans-serif;margin:3em\"><p>{}</p></body>",
        html_encode(done_page)
    );
    let head = if ours {
        format!(
            "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            page.len()
        )
    } else {
        "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_owned()
    };
    let stream = &mut reader.stream;
    stream.set_write_timeout(Some(until.saturating_duration_since(Instant::now()).max(Duration::from_millis(1))))?;
    stream.write_all(head.as_bytes())?;
    if ours {
        stream.write_all(page.as_bytes())?;
    }
    stream.flush()?;
    Ok(if ours { query } else { None })
}

fn parse_query(text: &str) -> HashMap<String, String> {
    let mut query = HashMap::new();
    for pair in text.split('&').filter(|pair| !pair.is_empty()) {
        let (name, value) = pair.split_once('=').unwrap_or((pair, ""));
        let decode = |part: &str| unescape_data_string(&part.replace('+', " "));
        query.insert(decode(name), if pair.contains('=') { decode(value) } else { String::new() });
    }
    query
}

fn fixed_time_equals(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

/// HTML text as the other side encodes it: `< > & " '` as entities, and characters from U+00A0 to U+00FF and above
/// U+FFFF as numeric ones.
fn html_encode(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '&' => out.push_str("&amp;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            '\u{a0}'..='\u{ff}' | '\u{10000}'.. => out.push_str(&format!("&#{};", c as u32)),
            _ => out.push(c),
        }
    }
    out
}

fn base64_url(bytes: &[u8]) -> String {
    URL_SAFE_NO_PAD.encode(bytes)
}

/// Bytes from the system's secure random generator.
pub fn random_bytes(count: usize) -> Result<Vec<u8>> {
    let mut bytes = vec![0u8; count];
    fill_random(&mut bytes)?;
    Ok(bytes)
}

#[cfg(windows)]
fn fill_random(bytes: &mut [u8]) -> Result<()> {
    use windows::Win32::Security::Cryptography::{BCryptGenRandom, BCRYPT_USE_SYSTEM_PREFERRED_RNG};
    // SAFETY: the buffer is a valid, writable slice for the length passed.
    let status = unsafe { BCryptGenRandom(None, bytes, BCRYPT_USE_SYSTEM_PREFERRED_RNG) };
    status.ok()?;
    Ok(())
}

#[cfg(not(windows))]
fn fill_random(bytes: &mut [u8]) -> Result<()> {
    std::fs::File::open("/dev/urandom")?.read_exact(bytes)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn masked_client_round_trips() {
        assert_eq!(client_id(), option_env!("ALPTRA_GOOGLE_CLIENT_ID").unwrap_or(""));
        assert_eq!(client_secret(), option_env!("ALPTRA_GOOGLE_CLIENT_SECRET").unwrap_or(""));
    }

    #[test]
    fn query_and_encoding() {
        let query = parse_query("code=4%2F0Ab+c&state=xyz&flag&=empty");
        assert_eq!(query["code"], "4/0Ab c");
        assert_eq!(query["state"], "xyz");
        assert_eq!(query["flag"], "");
        assert_eq!(html_encode("Bitti <ok> & 'é' \"x\""), "Bitti &lt;ok&gt; &amp; &#39;&#233;&#39; &quot;x&quot;");
        assert_eq!(html_encode("Giriş yapıldı"), "Giri\u{15f} yap\u{131}ld\u{131}");
        assert!(fixed_time_equals(b"abc", b"abc"));
        assert!(!fixed_time_equals(b"abc", b"abd"));
        assert!(!fixed_time_equals(b"abc", b"ab"));
        assert_eq!(random_bytes(32).unwrap().len(), 32);
        assert_ne!(random_bytes(16).unwrap(), random_bytes(16).unwrap());
        // RFC 7636 appendix B.
        let challenge = base64_url(&Sha256::digest(b"dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk"));
        assert_eq!(challenge, "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM");
    }

    #[test]
    fn loopback_takes_only_the_answer_with_its_state() {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let browser = thread::spawn(move || {
            let send = |request: &str| {
                let mut stream = TcpStream::connect((Ipv4Addr::LOCALHOST, port)).unwrap();
                stream.write_all(request.as_bytes()).unwrap();
                let mut reply = String::new();
                stream.read_to_string(&mut reply).unwrap();
                reply
            };
            let favicon = send("GET /favicon.ico HTTP/1.1\r\nHost: x\r\n\r\n");
            let other = send("GET /?code=bad&state=other HTTP/1.1\r\nHost: x\r\n\r\n");
            let ours = send("GET /?code=good&state=s1 HTTP/1.1\r\nHost: x\r\nAccept: */*\r\n\r\n");
            (favicon, other, ours)
        });
        let cancel = AtomicBool::new(false);
        let query = await_redirect(&listener, "s1", "Done & dusted", Instant::now() + Duration::from_secs(20), &cancel)
            .unwrap();
        assert_eq!(query["code"], "good");
        let (favicon, other, ours) = browser.join().unwrap();
        assert!(favicon.starts_with("HTTP/1.1 404"));
        assert!(other.starts_with("HTTP/1.1 404"));
        assert!(ours.starts_with("HTTP/1.1 200"));
        assert!(ours.ends_with("<p>Done &amp; dusted</p></body>"));
    }

    #[test]
    fn loopback_stops_when_cancelled() {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let cancel = AtomicBool::new(true);
        let error = await_redirect(&listener, "s", "", Instant::now() + Duration::from_secs(5), &cancel).unwrap_err();
        assert!(error.is::<Cancelled>());
    }
}
