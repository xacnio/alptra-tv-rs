//! Reads a source's channels and guide from the internet into the store.
//!
//! One refresh runs at a time, whoever asks for it (the settings page or the update at start), so two
//! writers never contend for the guide's transaction.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::fmt;
use std::fs::{self, File};
use std::hash::{BuildHasher, RandomState};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{LazyLock, Mutex};
use std::time::Duration;

use chrono::{DateTime, Local, NaiveDateTime, TimeDelta, TimeZone, Utc};

use super::channel_names;
use super::iptv_org;
use super::m3u::{self, Playlist};
use super::models::{IptvError, IptvProgramme, IptvProgress, IptvRefreshResult, IptvSourceKind, PlaylistEntry};
use super::platform_playlist::{self, PlatformProgrammeUpdate};
use super::store::{self, GuideTarget, IptvStore};
use super::xmltv;
use super::xtream::XtreamClient;

/// What the downloads and the player call themselves. Many panels turn away a client they do not
/// recognise; a media player's name is let through.
pub const DEFAULT_USER_AGENT: &str = "VLC/3.0.21 LibVLC/3.0.21";

static GATE: Mutex<()> = Mutex::new(());
static RUNNING: LazyLock<Mutex<HashSet<i64>>> = LazyLock::new(|| Mutex::new(HashSet::new()));

type RefreshedHandler = Box<dyn Fn(i64) + Send + Sync>;
static REFRESHED: Mutex<Vec<(u64, RefreshedHandler)>> = Mutex::new(Vec::new());
static NEXT_HANDLER: AtomicU64 = AtomicU64::new(1);

static HTTP: LazyLock<ureq::Agent> = LazyLock::new(|| {
    ureq::AgentBuilder::new()
        .timeout_connect(Duration::from_secs(20))
        .timeout_read(Duration::from_secs(600))
        .timeout_write(Duration::from_secs(600))
        .redirects(50)
        .user_agent(DEFAULT_USER_AGENT)
        .build()
});

/// The client playlists, guides and Xtream panels are read with: the player's user agent, 20 s to
/// connect, ten minutes for an answer, redirects followed and gzip unpacked.
pub fn http_agent() -> ureq::Agent {
    HTTP.clone()
}

/// The work was stopped through its cancel flag.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Cancelled;

impl fmt::Display for Cancelled {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("The operation was canceled.")
    }
}

impl std::error::Error for Cancelled {}

pub(crate) fn check(cancel: &AtomicBool) -> anyhow::Result<()> {
    if cancel.load(Ordering::Relaxed) {
        Err(Cancelled.into())
    } else {
        Ok(())
    }
}

/// Calls `handler` with the source's id whenever a refresh ends, well or not, on the refreshing thread.
/// The returned number takes it off again with [`unsubscribe_refreshed`].
pub fn subscribe_refreshed(handler: impl Fn(i64) + Send + Sync + 'static) -> u64 {
    let id = NEXT_HANDLER.fetch_add(1, Ordering::Relaxed);
    REFRESHED.lock().unwrap_or_else(|e| e.into_inner()).push((id, Box::new(handler)));
    id
}

pub fn unsubscribe_refreshed(id: u64) {
    REFRESHED.lock().unwrap_or_else(|e| e.into_inner()).retain(|(handler, _)| *handler != id);
}

pub fn is_refreshing(source_id: i64) -> bool {
    RUNNING.lock().unwrap_or_else(|e| e.into_inner()).contains(&source_id)
}

/// Takes the source off the running set and tells the listeners, however the refresh ended.
struct Running(i64);

impl Drop for Running {
    fn drop(&mut self) {
        RUNNING.lock().unwrap_or_else(|e| e.into_inner()).remove(&self.0);
        for (_, handler) in REFRESHED.lock().unwrap_or_else(|e| e.into_inner()).iter() {
            handler(self.0);
        }
    }
}

/// Reads one source again. Blocks until done; an `Err` is a cancellation or a store failure, while a
/// source that could not be read comes back as the result's error.
pub fn refresh(
    source_id: i64,
    progress: Option<&dyn Fn(IptvProgress)>,
    database_path: Option<&Path>,
    cancel: &AtomicBool,
) -> anyhow::Result<IptvRefreshResult> {
    if !RUNNING.lock().unwrap_or_else(|e| e.into_inner()).insert(source_id) {
        return Ok(IptvRefreshResult {
            error: Some("This playlist is already being updated.".into()),
            ..Default::default()
        });
    }
    let _running = Running(source_id);

    report(progress, "Waiting for another update to finish", 0, 0);
    let _gate = loop {
        match GATE.try_lock() {
            Ok(gate) => break gate,
            Err(std::sync::TryLockError::Poisoned(poisoned)) => break poisoned.into_inner(),
            Err(std::sync::TryLockError::WouldBlock) => {
                check(cancel)?;
                std::thread::sleep(Duration::from_millis(50));
            }
        }
    };
    check(cancel)?;
    refresh_now(source_id, progress, database_path, cancel)
}

/// Refreshes every source last read longer ago than `age`, or never.
pub fn refresh_due(age: TimeDelta, database_path: Option<&Path>, cancel: &AtomicBool) -> anyhow::Result<()> {
    let sources: Vec<_> = {
        let store = IptvStore::open(database_path)?;
        store.sources()?.into_iter().filter(|source| source.kind != IptvSourceKind::Manual).collect()
    };

    for source in sources {
        if source.updated_utc.is_some_and(|updated| Utc::now() - updated < age) {
            continue;
        }
        refresh(source.id, None, database_path, cancel)?;
    }
    Ok(())
}

fn report(progress: Option<&dyn Fn(IptvProgress)>, stage: &str, count: i64, total: i64) {
    if let Some(progress) = progress {
        progress(IptvProgress { stage: stage.into(), count, total });
    }
}

fn refresh_now(
    source_id: i64,
    progress: Option<&dyn Fn(IptvProgress)>,
    database_path: Option<&Path>,
    cancel: &AtomicBool,
) -> anyhow::Result<IptvRefreshResult> {
    let store = IptvStore::open(database_path)?;
    let Some(source) = store.source(source_id)? else {
        return Ok(IptvRefreshResult { error: Some("This playlist no longer exists.".into()), ..Default::default() });
    };
    if source.kind == IptvSourceKind::Manual {
        return Ok(IptvRefreshResult { channels: source.channels, ..Default::default() });
    }

    let read = || -> anyhow::Result<(Vec<PlaylistEntry>, Vec<PlatformProgrammeUpdate>, String)> {
        let entries;
        let mut platform_programmes = Vec::new();
        let guide_url;
        if source.kind == IptvSourceKind::Xtream {
            report(progress, "Signing in to the server", 0, 0);
            let client = XtreamClient::new(http_agent(), &source.url, &source.username, &source.password);
            let account = client.sign_in()?;
            check(cancel)?;

            report(progress, "Reading the channel list", 0, 0);
            entries = client.live_streams(&account)?;
            guide_url = if source.epg_url.is_empty() { client.guide_url() } else { source.epg_url.clone() };
        } else {
            report(progress, "Downloading the playlist", 0, 0);
            let playlist = read_playlist(&source.url, cancel)?;
            let cache = match database_path {
                Some(path) => path.parent().map(Path::to_path_buf).unwrap_or_default(),
                None => IptvStore::default_path().parent().map(Path::to_path_buf).unwrap_or_default(),
            };
            let with_languages = iptv_org::add_languages(&source.url, playlist.entries, &cache, &http_agent(), cancel)?;
            let platform = platform_playlist::enrich(with_languages, progress, cancel, None)?;
            entries = platform.entries;
            platform_programmes = platform.programmes;
            guide_url = if source.epg_url.is_empty() { playlist.epg_url } else { source.epg_url.clone() };
        }

        if entries.is_empty() {
            return Err(IptvError::new("The playlist has no live channels.").into());
        }
        Ok((entries, platform_programmes, guide_url))
    };

    let (entries, platform_programmes, guide_url) = match read() {
        Ok(read) => read,
        Err(error) => {
            check(cancel)?;
            let error = describe(&error);
            store.mark_refreshed(source_id, None, &error)?;
            return Ok(IptvRefreshResult { error: Some(error), ..Default::default() });
        }
    };

    report(progress, "Saving {0} channels", entries.len() as i64, 0);
    let channels = store.replace_channels(source_id, &entries)? as i32;

    let mut programmes = 0;
    let mut guide_error = None;
    if !guide_url.is_empty() {
        match read_guide(&store, source_id, &guide_url, progress, cancel) {
            Ok(count) => programmes = count,
            Err(error) => {
                check(cancel)?;
                guide_error = Some(describe(&error));
            }
        }
    }

    programmes += store.replace_platform_programmes(source_id, &platform_programmes)? as i32;

    let marked = guide_error.as_ref().map(|error| format!("Guide: {error}")).unwrap_or_default();
    store.mark_refreshed(source_id, Some(Utc::now()), &marked)?;
    Ok(IptvRefreshResult { channels, programmes, error: None, guide_error })
}

fn read_playlist(address: &str, cancel: &AtomicBool) -> anyhow::Result<Playlist> {
    let bytes = match local_file(address) {
        Some(path) => fs::read(path)?,
        None => {
            let response = get(&HTTP, address)?;
            read_body(response.into_reader(), cancel)?
        }
    };
    check(cancel)?;
    Ok(m3u::parse(&m3u::decode(&bytes))?)
}

/// The whole of a response body, stopping when the cancel flag is set.
pub(crate) fn read_body(mut body: impl Read, cancel: &AtomicBool) -> anyhow::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    let mut buffer = vec![0u8; 81_920];
    loop {
        check(cancel)?;
        let read = body.read(&mut buffer).map_err(io_error)?;
        if read == 0 {
            return Ok(bytes);
        }
        bytes.extend_from_slice(&buffer[..read]);
    }
}

/// Where guide programmes go while a guide is read, shared by the channel and programme callbacks.
struct GuideState<'a> {
    writer: super::store::GuideWriter<'a>,
    wanted: HashSet<String>,
    by_id_matched: HashSet<i64>,
    matched: HashSet<i64>,
}

/// Reads the guide and matches it to the channels: by the playlist's tvg-id where it has one, else by
/// folded name. A header may name several guides, separated by commas; they are read into one.
fn read_guide(
    store: &IptvStore,
    source_id: i64,
    guide_urls: &str,
    progress: Option<&dyn Fn(IptvProgress)>,
    cancel: &AtomicBool,
) -> anyhow::Result<i32> {
    let targets = store.guide_targets(source_id)?;

    let mut by_id: HashMap<String, Vec<GuideTarget>> = HashMap::new();
    for target in targets.iter().filter(|target| !target.tvg_id.is_empty()) {
        by_id.entry(target.tvg_id.to_lowercase()).or_default().push(target.clone());
    }

    let mut by_name: HashMap<String, Vec<GuideTarget>> = HashMap::new();
    for target in &targets {
        let mut names = vec![target.tvg_name.as_str()];
        if target.name != target.tvg_name {
            names.push(target.name.as_str());
        }
        for name in names.into_iter().filter(|name| !name.is_empty()) {
            let key = channel_names::key(name);
            if key.is_empty() {
                continue;
            }
            let list = by_name.entry(key).or_default();
            if !list.contains(target) {
                list.push(target.clone());
            }
        }
    }

    let keep_from = Utc::now() - store::KEEP_ENDED;
    let keep_to = Utc::now() + store::KEEP_AHEAD;

    let state = RefCell::new(GuideState {
        writer: store.begin_guide(source_id)?,
        wanted: HashSet::new(),
        by_id_matched: HashSet::new(),
        matched: HashSet::new(),
    });

    for url in guide_urls.split(',').map(str::trim).filter(|url| !url.is_empty()) {
        let (path, downloaded) = match local_file(url) {
            Some(path) => (path, false),
            None => (download(url, progress, cancel)?, true),
        };

        let read = || -> anyhow::Result<()> {
            report(progress, "Reading the guide: {0} programmes", state.borrow().writer.count() as i64, 0);
            let xml = xmltv::open(File::open(&path)?)?;

            let mut on_channel = |channel: xmltv::XmltvChannel| -> anyhow::Result<()> {
                let mut state = state.borrow_mut();
                let state = &mut *state;
                let key = channel.id.to_lowercase();

                // The guide's own id wins over a match by name made before it.
                if let Some(same_id) = by_id.get(&key) {
                    state.wanted.insert(key.clone());
                    for target in same_id {
                        state.writer.match_channel(target.channel_id, &key)?;
                        state.matched.insert(target.channel_id);
                        state.by_id_matched.insert(target.channel_id);
                    }
                }

                for name in &channel.names {
                    let Some(same_name) = by_name.get(&channel_names::key(name)) else { continue };
                    for target in same_name {
                        if state.matched.contains(&target.channel_id)
                            || (!target.tvg_id.is_empty() && state.by_id_matched.contains(&target.channel_id))
                        {
                            continue;
                        }
                        state.wanted.insert(key.clone());
                        state.writer.match_channel(target.channel_id, &key)?;
                        state.matched.insert(target.channel_id);
                    }
                }
                Ok(())
            };

            let mut on_programme = |programme: xmltv::XmltvProgramme| -> anyhow::Result<()> {
                if programme.end_utc < keep_from || programme.start_utc > keep_to {
                    return Ok(());
                }
                let key = programme.channel_id.to_lowercase();
                let mut state = state.borrow_mut();
                if !state.wanted.contains(&key) && !by_id.contains_key(&key) {
                    return Ok(());
                }

                state.writer.add(
                    &key,
                    &IptvProgramme {
                        start_utc: programme.start_utc,
                        end_utc: programme.end_utc,
                        title: programme.title,
                        description: programme.description,
                    },
                )?;
                let count = state.writer.count() as i32;
                if count % 5_000 == 0 {
                    report(progress, "Reading the guide: {0} programmes", count as i64, 0);
                }
                Ok(())
            };

            xmltv::read(xml, &mut on_channel, &mut on_programme, cancel)
        };
        let result = read();
        if downloaded {
            let _ = fs::remove_file(&path);
        }
        result?;
    }

    let state = state.into_inner();
    let count = state.writer.count() as i32;
    state.writer.commit()?;
    Ok(count)
}

/// The guide to a file first: parsing it off the socket would hold the connection for minutes.
fn download(url: &str, progress: Option<&dyn Fn(IptvProgress)>, cancel: &AtomicBool) -> anyhow::Result<PathBuf> {
    let path = std::env::temp_dir().join(format!("alptra-guide-{}.xml", random_hex()));
    let result = (|| -> anyhow::Result<()> {
        let response = get(&HTTP, url)?;
        let mut body = response.into_reader();
        let mut file = File::create(&path)?;

        let mut buffer = vec![0u8; 81_920];
        let mut total: i64 = 0;
        let mut reported: i64 = 0;
        loop {
            check(cancel)?;
            let read = body.read(&mut buffer).map_err(io_error)?;
            if read == 0 {
                break;
            }
            file.write_all(&buffer[..read])?;
            total += read as i64;
            if total - reported >= 2_000_000 {
                reported = total;
                report(progress, "Downloading the guide: {0} MB", total / 1_000_000, 0);
            }
        }
        file.flush()?;
        Ok(())
    })();

    match result {
        Ok(()) => Ok(path),
        Err(error) => {
            let _ = fs::remove_file(&path);
            Err(error)
        }
    }
}

/// 32 random hexadecimal digits, for a temporary file's name.
pub(crate) fn random_hex() -> String {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let count = COUNTER.fetch_add(1, Ordering::Relaxed);
    let state = RandomState::new();
    let high = state.hash_one((count, std::process::id(), Utc::now().timestamp_nanos_opt()));
    let low = RandomState::new().hash_one(count);
    format!("{high:016x}{low:016x}")
}

/// The path of an address that is a file on this computer: a file URI, a drive or network path, or
/// an existing relative path.
pub(crate) fn local_file(address: &str) -> Option<PathBuf> {
    let bytes = address.as_bytes();
    let drive =
        bytes.len() >= 3 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' && matches!(bytes[2], b'\\' | b'/');
    if drive || address.starts_with("\\\\") {
        return Some(PathBuf::from(address));
    }
    if let Ok(url) = url::Url::parse(address) {
        return if url.scheme() == "file" { url.to_file_path().ok() } else { None };
    }
    let path = Path::new(address);
    if path.is_file() {
        std::path::absolute(path).ok()
    } else {
        None
    }
}

/// A GET that fails with the interface's texts: a refusal by its status, a transport failure by kind.
pub(crate) fn get(agent: &ureq::Agent, url: &str) -> Result<ureq::Response, IptvError> {
    match agent.get(url).call() {
        Ok(response) => Ok(response),
        Err(ureq::Error::Status(code, _)) => {
            Err(IptvError::with_detail("The server refused the request", format!("HTTP {code}")))
        }
        Err(ureq::Error::Transport(transport)) => Err(transport_error(transport)),
    }
}

/// A failure before an answer came, in the texts the interface translates.
pub(crate) fn transport_error(transport: ureq::Transport) -> IptvError {
    let described = describe_transport(&transport);
    if described.message.starts_with("The address could not be reached") {
        described.caused_by(transport)
    } else {
        described
    }
}

fn describe_transport(transport: &ureq::Transport) -> IptvError {
    use ureq::ErrorKind;
    if is_timeout(transport) {
        return IptvError::new("The server did not answer in time.");
    }
    match transport.kind() {
        ErrorKind::InvalidUrl | ErrorKind::UnknownScheme => IptvError::new("The address is not valid."),
        _ => IptvError::with_detail("The address could not be reached", transport.to_string()),
    }
}

fn is_timeout(error: &(dyn std::error::Error + 'static)) -> bool {
    let mut current = Some(error);
    while let Some(error) = current {
        if let Some(io) = error.downcast_ref::<io::Error>() {
            if matches!(io.kind(), io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock) {
                return true;
            }
        }
        current = error.source();
    }
    false
}

/// A failure while an answer's body was read.
pub(crate) fn io_error(error: io::Error) -> IptvError {
    if matches!(error.kind(), io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock) {
        return IptvError::new("The server did not answer in time.");
    }
    let message = error.to_string();
    IptvError::with_detail("The address could not be reached", message).caused_by(error)
}

/// What went wrong, in the fixed English texts the interface translates by their start.
pub fn describe(error: &anyhow::Error) -> String {
    if let Some(known) = error.downcast_ref::<IptvError>() {
        return known.spelled();
    }
    if let Some(io) = error.downcast_ref::<io::Error>() {
        return match io.kind() {
            io::ErrorKind::NotFound => "The file was not found.".into(),
            io::ErrorKind::TimedOut => "The server did not answer in time.".into(),
            _ => io.to_string(),
        };
    }
    if let Some(ureq::Error::Transport(transport)) = error.downcast_ref::<ureq::Error>() {
        return describe_transport(transport).spelled();
    }
    error.to_string()
}

/// Escapes everything but the unreserved characters, as a URI data string.
pub fn escape_data_string(text: &str) -> String {
    let mut escaped = String::with_capacity(text.len());
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
            escaped.push(byte as char);
        } else {
            escaped.push_str(&format!("%{byte:02X}"));
        }
    }
    escaped
}

/// Undoes percent escapes. A run of escapes that is not UTF-8 is left as it was written.
pub fn unescape_data_string(text: &str) -> String {
    if !text.contains('%') {
        return text.to_owned();
    }
    let bytes = text.as_bytes();
    let mut out = String::with_capacity(text.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] != b'%' {
            let next = text[i..].find('%').map_or(bytes.len(), |at| i + at);
            out.push_str(&text[i..next]);
            i = next;
            continue;
        }
        // A run of escapes, decoded together so a character of several bytes comes back whole.
        let start = i;
        let mut run = Vec::new();
        while i + 2 < bytes.len() && bytes[i] == b'%' {
            let Some(value) = hex_pair(bytes[i + 1], bytes[i + 2]) else { break };
            run.push(value);
            i += 3;
        }
        if run.is_empty() {
            out.push('%');
            i += 1;
            continue;
        }
        match String::from_utf8(run) {
            Ok(decoded) => out.push_str(&decoded),
            Err(_) => out.push_str(&text[start..i]),
        }
    }
    out
}

fn hex_pair(high: u8, low: u8) -> Option<u8> {
    let digit = |b: u8| (b as char).to_digit(16).map(|d| d as u8);
    Some(digit(high)? * 16 + digit(low)?)
}

/// A date and time as .NET's DateTimeOffset.TryParse reads the forms these services send: with its
/// offset where it has one, else as UTC (`assume_utc`) or local time.
pub(crate) fn parse_date_time(text: &str, assume_utc: bool) -> Option<DateTime<Utc>> {
    let text = text.trim();
    if text.is_empty() {
        return None;
    }
    if let Ok(parsed) = DateTime::parse_from_rfc3339(text) {
        return Some(parsed.with_timezone(&Utc));
    }
    for format in ["%Y-%m-%dT%H:%M:%S%.f%:z", "%Y-%m-%d %H:%M:%S%.f%:z", "%Y-%m-%d %H:%M:%S%.f%z"] {
        if let Ok(parsed) = DateTime::parse_from_str(text, format) {
            return Some(parsed.with_timezone(&Utc));
        }
    }
    let naive = ["%Y-%m-%dT%H:%M:%S%.f", "%Y-%m-%d %H:%M:%S%.f", "%Y-%m-%dT%H:%M", "%Y-%m-%d %H:%M"]
        .iter()
        .find_map(|format| NaiveDateTime::parse_from_str(text, format).ok())?;
    if assume_utc {
        Some(Utc.from_utc_datetime(&naive))
    } else {
        Local.from_local_datetime(&naive).earliest().map(|local| local.with_timezone(&Utc))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn escapes() {
        assert_eq!(escape_data_string("a b/ç~"), "a%20b%2F%C3%A7~");
        assert_eq!(unescape_data_string("a%20b%2F%C3%A7~"), "a b/ç~");
        assert_eq!(unescape_data_string("100%"), "100%");
        assert_eq!(unescape_data_string("%zz%FF"), "%zz%FF");
    }

    #[test]
    fn local_files() {
        assert_eq!(local_file("C:\\lists\\a.m3u"), Some(PathBuf::from("C:\\lists\\a.m3u")));
        assert_eq!(local_file("http://example.com/a.m3u"), None);
        assert_eq!(local_file("not-a-file-that-exists.m3u"), None);
    }

    #[test]
    fn dates() {
        let utc = parse_date_time("2026-09-16T12:00:00.500Z", true).unwrap();
        assert_eq!(utc.timestamp(), 1_789_560_000);
        assert_eq!(parse_date_time("2026-09-16 12:00:00", true), Some(utc - TimeDelta::milliseconds(500)));
        assert_eq!(parse_date_time("2026-09-16T15:00:00+03:00", false).map(|d| d.timestamp()), Some(1_789_560_000));
        assert_eq!(parse_date_time("", true), None);
    }

    #[test]
    fn describes() {
        assert_eq!(
            describe(&IptvError::with_detail("The account has expired", "2026-01-01").into()),
            "The account has expired: 2026-01-01"
        );
        assert_eq!(describe(&io::Error::from(io::ErrorKind::NotFound).into()), "The file was not found.");
    }
}
