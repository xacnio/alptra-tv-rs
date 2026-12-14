//! Keeps yt-dlp current: GitHub releases are fetched into the data folder (one folder per version) and the newer
//! of those and the bundled copy is used. A release must match its SHA-256 and run and report its version.
//!
//! Also shared helpers for the internet-channel tools: hidden processes and a small zip reader.

use std::fmt;
use std::fs;
use std::io::{self, Read, Write};
use std::path::{Component, Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{anyhow, bail, Context, Result};
use serde_json::Value;
use sha2::{Digest, Sha256};

use super::youtube;

pub const AUTO_UPDATE_SETTING_KEY: &str = "ytdlp_auto_update";
pub const LAST_CHECK_SETTING_KEY: &str = "ytdlp_last_check";

/// How often the automatic check looks.
pub const CHECK_AGE: Duration = Duration::from_secs(24 * 60 * 60);

const LATEST_RELEASE: &str = "https://api.github.com/repos/yt-dlp/yt-dlp/releases/latest";
const VERSION_FILE: &str = "alptra-version.txt";

/// A log line callback, as the application's log takes them.
pub type LogFn = Arc<dyn Fn(&str) + Send + Sync>;

static GATE: Mutex<()> = Mutex::new(());
static BUNDLED_DIRECTORY: RwLock<Option<PathBuf>> = RwLock::new(None);
static UPDATES_DIRECTORY: RwLock<Option<PathBuf>> = RwLock::new(None);

/// What an update check found and did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct YtDlpUpdateResult {
    pub updated: bool,
    pub version: String,
    pub error: Option<String>,
}

/// The copy that came with the application.
pub fn bundled_directory() -> Option<PathBuf> {
    BUNDLED_DIRECTORY.read().unwrap_or_else(|e| e.into_inner()).clone()
}

pub fn set_bundled_directory(folder: Option<PathBuf>) {
    *BUNDLED_DIRECTORY.write().unwrap_or_else(|e| e.into_inner()) = folder;
}

/// Where newer releases are kept, one folder per version.
pub fn updates_directory() -> Option<PathBuf> {
    UPDATES_DIRECTORY.read().unwrap_or_else(|e| e.into_inner()).clone()
}

pub fn set_updates_directory(folder: Option<PathBuf>) {
    *UPDATES_DIRECTORY.write().unwrap_or_else(|e| e.into_inner()) = folder;
}

/// `tools\yt-dlp` in the data folder, where the application keeps fetched releases.
pub fn default_updates_directory() -> PathBuf {
    crate::data_folder::root().join("tools").join("yt-dlp")
}

/// The program's file name.
pub const TOOL: &str = if cfg!(windows) { "yt-dlp.exe" } else { "yt-dlp" };

/// The release asset for this machine: on Windows the folder build, which starts twice as fast
/// as the single file; elsewhere the single file.
fn asset_name() -> &'static str {
    if cfg!(windows) {
        if cfg!(target_arch = "aarch64") { "yt-dlp_win_arm64.zip" } else { "yt-dlp_win.zip" }
    } else if cfg!(target_os = "macos") {
        "yt-dlp_macos"
    } else if cfg!(target_arch = "aarch64") {
        "yt-dlp_linux_aarch64"
    } else {
        "yt-dlp_linux"
    }
}

/// Puts the fetched asset into `folder`: unpacked on Windows, as the program elsewhere.
fn unpack(archive: &Path, folder: &Path) -> Result<()> {
    #[cfg(windows)]
    {
        extract_zip(archive, folder)
    }
    #[cfg(not(windows))]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::create_dir_all(folder)?;
        let tool = folder.join(TOOL);
        fs::copy(archive, &tool)?;
        fs::set_permissions(&tool, fs::Permissions::from_mode(0o755))?;
        Ok(())
    }
}

fn http() -> ureq::Agent {
    // GitHub's API answers nothing without a user agent.
    ureq::AgentBuilder::new()
        .timeout_connect(Duration::from_secs(20))
        .timeout(Duration::from_secs(5 * 60))
        .user_agent("AlptraTV/1.0")
        .build()
}

/// The newest copy there is, bundled or fetched, for the tool directory; older fetched copies are cleared away.
pub fn choose_directory() -> Option<PathBuf> {
    let bundled = bundled_directory().filter(|folder| has_tool(Some(folder)));
    let bundled_version = bundled.as_deref().and_then(read_stamp);

    let copies = fetched_copies();
    let mut newest: Option<(PathBuf, Version)> = None;
    for (folder, version) in &copies {
        if newest.as_ref().is_none_or(|(_, known)| version > known) {
            newest = Some((folder.clone(), *version));
        }
    }

    if let Some((folder, version)) = newest {
        for (other, other_version) in &copies {
            if *other_version < version {
                try_delete(other);
            }
        }
        if bundled_version.is_none_or(|bundled| version > bundled) {
            return Some(folder);
        }
    }
    bundled
}

/// The version of the copy in use, as yt-dlp's release names it; None when there is none.
pub fn current_version() -> Option<String> {
    let folder = youtube::tool_directory();
    if !has_tool(folder.as_deref()) {
        return None;
    }
    read_stamp(folder.as_deref()?).map(|v| v.to_string())
}

/// Whether the copy in use is one fetched here rather than the one the application came with.
pub fn using_fetched_copy() -> bool {
    let (Some(updates), Some(folder)) = (updates_directory(), youtube::tool_directory()) else {
        return false;
    };
    if updates.as_os_str().is_empty() || folder.as_os_str().is_empty() {
        return false;
    }
    let full = |p: &Path| std::path::absolute(p).unwrap_or_else(|_| p.to_owned()).to_string_lossy().to_lowercase();
    full(&folder).starts_with(&full(&updates))
}

/// Asks GitHub for the latest release and, when it is newer than the copy in use, fetches, checks and installs it.
/// Cancelled is the only error; every other failure is in the result.
pub fn check(log: Option<&LogFn>, cancel: &AtomicBool) -> Result<YtDlpUpdateResult, Cancelled> {
    let _gate = GATE.lock().unwrap_or_else(|e| e.into_inner());
    match check_locked(log, cancel) {
        Ok(result) => Ok(result),
        Err(e) if e.is::<Cancelled>() && cancel.load(Ordering::SeqCst) => Err(Cancelled),
        Err(e) => {
            let message = e.to_string();
            if let Some(log) = log {
                log(&format!("yt-dlp update failed: {message}"));
            }
            let version = current_version().unwrap_or_default();
            Ok(YtDlpUpdateResult { updated: false, version, error: Some(message) })
        }
    }
}

fn check_locked(log: Option<&LogFn>, cancel: &AtomicBool) -> Result<YtDlpUpdateResult> {
    let Some(updates) = updates_directory().filter(|u| !u.as_os_str().is_empty()) else {
        return Ok(YtDlpUpdateResult {
            updated: false,
            version: current_version().unwrap_or_default(),
            error: Some("no folder for updates".into()),
        });
    };
    let say = |line: String| {
        if let Some(log) = log {
            log(&line);
        }
    };

    let agent = http();
    let release: Value = serde_json::from_str(&get_string(&agent, LATEST_RELEASE)?)?;
    let tag = release
        .get("tag_name")
        .ok_or_else(|| anyhow!("The given key 'tag_name' was not present in the release."))?
        .as_str()
        .unwrap_or_default()
        .to_owned();
    let latest = Version::parse(&tag).ok_or_else(|| anyhow!("the latest release is named '{tag}'"))?;

    let current = current_version();
    if let Some(in_use) = current.as_deref().and_then(Version::parse) {
        if in_use >= latest {
            let current = current.unwrap_or_default();
            say(format!("yt-dlp {current} is the latest"));
            return Ok(YtDlpUpdateResult { updated: false, version: current, error: None });
        }
    }

    let asset = asset_name();
    let (mut archive_url, mut sums_url) = (None, None);
    let assets = release.get("assets").and_then(Value::as_array).ok_or_else(|| anyhow!("release {tag} has no assets"))?;
    for item in assets {
        let name = item.get("name").and_then(Value::as_str).unwrap_or_default();
        let url = item.get("browser_download_url").and_then(Value::as_str).unwrap_or_default().to_owned();
        if name == asset {
            archive_url = Some(url);
        } else if name == "SHA2-256SUMS" {
            sums_url = Some(url);
        }
    }
    let (Some(archive_url), Some(sums_url)) = (archive_url, sums_url) else {
        bail!("release {tag} has no {asset} or no checksums");
    };
    check_cancel(cancel)?;

    let sums = get_string(&agent, &sums_url)?;
    let expected =
        expected_hash(&sums, asset).ok_or_else(|| anyhow!("release {tag} lists no checksum for {asset}"))?;

    say(format!("yt-dlp {} -> {tag}: fetching {asset}", current.as_deref().unwrap_or("(none)")));
    fs::create_dir_all(&updates)?;
    let archive = updates.join(format!("{tag}.zip.partial"));
    let staging = updates.join(format!("{tag}.partial"));
    let target = updates.join(&tag);
    let outcome = (|| -> Result<()> {
        download(&agent, &archive_url, &archive, cancel)?;
        let actual = hex(&Sha256::digest(fs::read(&archive)?));
        if !actual.eq_ignore_ascii_case(&expected) {
            bail!("{asset} of {tag} does not match its published checksum");
        }

        try_delete(&staging);
        unpack(&archive, &staging)?;
        if !has_tool(Some(&staging)) {
            bail!("{asset} of {tag} holds no {TOOL}");
        }

        // It has to run before it is used.
        let said = run_version(&staging.join(TOOL), cancel)?;
        if Version::parse(&said) != Some(latest) {
            bail!("yt-dlp of {tag} says it is '{said}'");
        }

        fs::write(staging.join(VERSION_FILE), &tag)?;
        try_delete(&target);
        fs::rename(&staging, &target)?;
        Ok(())
    })();
    try_delete(&archive);
    try_delete(&staging);
    outcome?;

    youtube::set_tool_directory(Some(target));
    say(format!("yt-dlp updated to {tag}"));
    Ok(YtDlpUpdateResult { updated: true, version: tag, error: None })
}

fn get_string(agent: &ureq::Agent, url: &str) -> Result<String> {
    match agent.get(url).call() {
        Ok(response) => Ok(response.into_string()?),
        Err(ureq::Error::Status(code, response)) => {
            bail!("Response status code does not indicate success: {code} ({}).", response.status_text())
        }
        Err(e) => Err(e.into()),
    }
}

/// Fetched to a file beside the target and renamed into place once whole.
fn download(agent: &ureq::Agent, url: &str, file: &Path, cancel: &AtomicBool) -> Result<()> {
    let response = match agent.get(url).call() {
        Ok(response) => response,
        Err(ureq::Error::Status(code, response)) => {
            bail!("Response status code does not indicate success: {code} ({}).", response.status_text())
        }
        Err(e) => return Err(e.into()),
    };
    copy_to_file(response.into_reader(), file, cancel)
}

pub(crate) fn copy_to_file(mut body: impl Read, file: &Path, cancel: &AtomicBool) -> Result<()> {
    let temporary = with_suffix(file, ".tmp");
    let result = (|| -> Result<()> {
        let mut output = fs::File::create(&temporary)?;
        let mut buffer = vec![0u8; 64 * 1024];
        loop {
            check_cancel(cancel)?;
            let read = body.read(&mut buffer)?;
            if read == 0 {
                break;
            }
            output.write_all(&buffer[..read])?;
        }
        output.sync_all()?;
        drop(output);
        fs::rename(&temporary, file)?;
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    result
}

pub(crate) fn with_suffix(file: &Path, suffix: &str) -> PathBuf {
    let mut name = file.as_os_str().to_owned();
    name.push(suffix);
    PathBuf::from(name)
}

pub(crate) fn expected_hash(sums: &str, asset: &str) -> Option<String> {
    for line in sums.split('\n').map(str::trim).filter(|l| !l.is_empty()) {
        let Some((hash, name)) = line.split_once(' ') else {
            continue;
        };
        let (hash, name) = (hash.trim(), name.trim());
        if !hash.is_empty() && !name.is_empty() && name.trim_start_matches('*') == asset {
            return Some(hash.to_owned());
        }
    }
    None
}

/// A version as yt-dlp's releases are named: dates, 2026.08.19, sometimes with a fourth part.
/// Compared as .NET compares them: a missing fourth part is lower than any.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Version {
    pub major: i32,
    pub minor: i32,
    pub build: i32,
    pub revision: i32,
}

impl Version {
    pub fn parse(text: &str) -> Option<Self> {
        let parts: Vec<&str> = text.trim().split('.').collect();
        if !(3..=4).contains(&parts.len()) {
            return None;
        }
        let mut numbers = [-1i32; 4];
        for (i, part) in parts.iter().enumerate() {
            let part = part.trim();
            let digits = part.strip_prefix('+').unwrap_or(part);
            if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            numbers[i] = digits.parse().ok()?;
        }
        Some(Self { major: numbers[0], minor: numbers[1], build: numbers[2], revision: numbers[3] })
    }
}

impl fmt::Display for Version {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:04}.{:02}.{:02}", self.major, self.minor, self.build)?;
        if self.revision > 0 {
            write!(f, ".{}", self.revision)?;
        }
        Ok(())
    }
}

fn fetched_copies() -> Vec<(PathBuf, Version)> {
    let Some(updates) = updates_directory().filter(|u| u.is_dir()) else {
        return Vec::new();
    };
    let Ok(entries) = fs::read_dir(&updates) else {
        return Vec::new();
    };
    entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.is_dir())
        .filter_map(|folder| {
            let version = Version::parse(&folder.file_name()?.to_string_lossy())?;
            has_tool(Some(&folder)).then_some((folder, version))
        })
        .collect()
}

/// The version a copy was stamped with: by the build for the bundled one, here for fetched ones.
/// A copy without a stamp is asked.
fn read_stamp(folder: &Path) -> Option<Version> {
    let stamp = folder.join(VERSION_FILE);
    if stamp.is_file() {
        return Version::parse(&fs::read_to_string(stamp).ok()?);
    }
    let never = AtomicBool::new(false);
    Version::parse(&run_version(&folder.join(TOOL), &never).ok()?)
}

fn run_version(executable: &Path, cancel: &AtomicBool) -> Result<String> {
    let mut command = hidden_command(executable);
    command.arg("--version");
    match run_captured(&mut command, Duration::from_secs(30), &[cancel]).context("yt-dlp could not be started")? {
        Waited::Exited { stdout, .. } => Ok(stdout.trim().to_owned()),
        Waited::Cancelled => Err(Cancelled.into()),
        Waited::TimedOut => bail!("A task was canceled."),
    }
}

fn has_tool(folder: Option<&Path>) -> bool {
    folder.is_some_and(|f| !f.as_os_str().is_empty() && f.join(TOOL).is_file())
}

/// In use or already gone: the next start clears it.
pub(crate) fn try_delete(path: &Path) {
    if path.is_dir() {
        let _ = fs::remove_dir_all(path);
    } else if path.is_file() {
        let _ = fs::remove_file(path);
    }
}

pub(crate) fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

// --- cancellation and hidden processes ---

/// The caller asked for the work to stop.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Cancelled;

impl fmt::Display for Cancelled {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("The operation was canceled.")
    }
}

impl std::error::Error for Cancelled {}

pub(crate) fn check_cancel(cancel: &AtomicBool) -> Result<()> {
    if cancel.load(Ordering::SeqCst) {
        Err(Cancelled.into())
    } else {
        Ok(())
    }
}

/// Sleeps, waking early when any flag is raised; false if one was.
pub(crate) fn sleep_unless(duration: Duration, stops: &[&AtomicBool]) -> bool {
    let until = Instant::now() + duration;
    loop {
        if stops.iter().any(|s| s.load(Ordering::SeqCst)) {
            return false;
        }
        let now = Instant::now();
        if now >= until {
            return true;
        }
        thread::sleep((until - now).min(Duration::from_millis(50)));
    }
}

/// A command that never shows a console window.
pub(crate) fn hidden_command(program: impl AsRef<std::ffi::OsStr>) -> Command {
    #[cfg_attr(not(windows), allow(unused_mut))]
    let mut command = Command::new(program);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    command
}

pub(crate) enum Waited {
    Exited { code: i32, stdout: String, stderr: String },
    TimedOut,
    Cancelled,
}

/// Runs a command to its end, capturing both outputs as UTF-8. On timeout or a raised flag the process
/// and everything it started are killed.
pub(crate) fn run_captured(command: &mut Command, timeout: Duration, stops: &[&AtomicBool]) -> io::Result<Waited> {
    command.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = command.spawn()?;
    let stdout = drain(child.stdout.take());
    let stderr = drain(child.stderr.take());
    let deadline = Instant::now() + timeout;
    loop {
        if let Some(status) = child.try_wait()? {
            let code = status.code().unwrap_or(-1);
            return Ok(Waited::Exited {
                code,
                stdout: stdout.join().unwrap_or_default(),
                stderr: stderr.join().unwrap_or_default(),
            });
        }
        let cancelled = stops.iter().any(|s| s.load(Ordering::SeqCst));
        if cancelled || Instant::now() >= deadline {
            kill_tree(&mut child);
            return Ok(if cancelled { Waited::Cancelled } else { Waited::TimedOut });
        }
        thread::sleep(Duration::from_millis(25));
    }
}

fn drain(pipe: Option<impl Read + Send + 'static>) -> thread::JoinHandle<String> {
    thread::spawn(move || {
        let mut bytes = Vec::new();
        if let Some(mut pipe) = pipe {
            let _ = pipe.read_to_end(&mut bytes);
        }
        String::from_utf8_lossy(&bytes).into_owned()
    })
}

/// Kills a child and every process it started.
pub(crate) fn kill_tree(child: &mut Child) {
    kill_tree_pid(child.id());
    let _ = child.kill();
    let _ = child.wait();
}

/// Kills a process by id and every process it started, descendants first.
pub(crate) fn kill_tree_pid(pid: u32) {
    #[cfg(windows)]
    {
        let mut order = descendants(pid);
        order.reverse();
        for each in order {
            crate::os::terminate(each, Duration::from_secs(1));
        }
        crate::os::terminate(pid, Duration::from_secs(3));
    }
    #[cfg(not(windows))]
    {
        let _ = Command::new("kill").arg("-9").arg(pid.to_string()).status();
    }
}

#[cfg(windows)]
fn descendants(root: u32) -> Vec<u32> {
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS,
    };

    let mut pairs = Vec::new();
    unsafe {
        let Ok(snapshot) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else {
            return Vec::new();
        };
        let mut entry = PROCESSENTRY32W { dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
        let mut ok = Process32FirstW(snapshot, &mut entry).is_ok();
        while ok {
            pairs.push((entry.th32ProcessID, entry.th32ParentProcessID));
            ok = Process32NextW(snapshot, &mut entry).is_ok();
        }
        let _ = CloseHandle(snapshot);
    }
    let mut found = Vec::new();
    let mut queue = vec![root];
    while let Some(parent) = queue.pop() {
        for &(pid, of) in &pairs {
            if of == parent && pid != root && pid != 0 && !found.contains(&pid) {
                found.push(pid);
                queue.push(pid);
            }
        }
    }
    found
}

/// Whether a process with this id is running.
pub(crate) fn process_alive(pid: u32) -> bool {
    #[cfg(windows)]
    unsafe {
        use windows::Win32::Foundation::{CloseHandle, WAIT_TIMEOUT};
        use windows::Win32::System::Threading::{OpenProcess, WaitForSingleObject, PROCESS_SYNCHRONIZE};
        let Ok(process) = OpenProcess(PROCESS_SYNCHRONIZE, false, pid) else {
            return false;
        };
        let running = WaitForSingleObject(process, 0) == WAIT_TIMEOUT;
        let _ = CloseHandle(process);
        running
    }
    #[cfg(not(windows))]
    {
        Path::new(&format!("/proc/{pid}")).exists()
    }
}

// --- zip ---

/// One file of a zip archive, as its central directory lists it.
pub(crate) struct ZipEntry {
    pub name: String,
    method: u16,
    crc: u32,
    compressed: u64,
    size: u64,
    local_offset: u64,
}

impl ZipEntry {
    pub fn is_directory(&self) -> bool {
        self.name.ends_with('/')
    }
}

/// The central directory of an archive. Zip64 is not read; the archives here are far below its sizes.
pub(crate) fn zip_entries(data: &[u8]) -> Result<Vec<ZipEntry>> {
    let floor = data.len().saturating_sub(22 + 65535);
    let end = (floor..=data.len().saturating_sub(22))
        .rev()
        .find(|&at| data[at..].starts_with(&[0x50, 0x4B, 0x05, 0x06]))
        .ok_or_else(|| anyhow!("not a zip archive"))?;
    let count = u16le(data, end + 10)? as usize;
    let mut at = u32le(data, end + 16)? as usize;
    let mut entries = Vec::with_capacity(count);
    for _ in 0..count {
        if u32le(data, at)? != 0x0201_4B50 {
            bail!("the zip archive's directory is damaged");
        }
        let method = u16le(data, at + 10)?;
        let crc = u32le(data, at + 16)?;
        let compressed = u32le(data, at + 20)? as u64;
        let size = u32le(data, at + 24)? as u64;
        let name_length = u16le(data, at + 28)? as usize;
        let extra_length = u16le(data, at + 30)? as usize;
        let comment_length = u16le(data, at + 32)? as usize;
        let local_offset = u32le(data, at + 42)? as u64;
        let name = data.get(at + 46..at + 46 + name_length).ok_or_else(|| anyhow!("the zip archive is cut short"))?;
        entries.push(ZipEntry {
            name: String::from_utf8_lossy(name).replace('\\', "/"),
            method,
            crc,
            compressed,
            size,
            local_offset,
        });
        at += 46 + name_length + extra_length + comment_length;
    }
    Ok(entries)
}

/// An entry's bytes, its checksum checked.
pub(crate) fn zip_read(data: &[u8], entry: &ZipEntry) -> Result<Vec<u8>> {
    let at = entry.local_offset as usize;
    if u32le(data, at)? != 0x0403_4B50 {
        bail!("the zip archive's entry {} is damaged", entry.name);
    }
    let start = at + 30 + u16le(data, at + 26)? as usize + u16le(data, at + 28)? as usize;
    let packed = data
        .get(start..start + entry.compressed as usize)
        .ok_or_else(|| anyhow!("the zip archive is cut short"))?;
    let bytes = match entry.method {
        0 => packed.to_vec(),
        8 => {
            let mut out = Vec::with_capacity(entry.size as usize);
            flate2::read::DeflateDecoder::new(packed).read_to_end(&mut out)?;
            out
        }
        other => bail!("the zip archive's entry {} is packed with method {other}", entry.name),
    };
    let mut crc = flate2::Crc::new();
    crc.update(&bytes);
    if bytes.len() as u64 != entry.size || crc.sum() != entry.crc {
        bail!("the zip archive's entry {} is damaged", entry.name);
    }
    Ok(bytes)
}

/// A relative path inside `root` for an entry's name; None for one that would land outside it.
pub(crate) fn zip_target(root: &Path, name: &str) -> Option<PathBuf> {
    let relative = Path::new(name);
    if relative.components().any(|c| !matches!(c, Component::Normal(_))) {
        return None;
    }
    Some(root.join(relative))
}

/// Every entry of an archive into a folder.
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn extract_zip(archive: &Path, folder: &Path) -> Result<()> {
    let data = fs::read(archive)?;
    fs::create_dir_all(folder)?;
    for entry in zip_entries(&data)? {
        let target = zip_target(folder, entry.name.trim_end_matches('/'))
            .ok_or_else(|| anyhow!("the zip archive's entry {} is outside the folder", entry.name))?;
        if entry.is_directory() {
            fs::create_dir_all(&target)?;
            continue;
        }
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::write(&target, zip_read(&data, &entry)?)?;
    }
    Ok(())
}

fn u16le(data: &[u8], at: usize) -> Result<u16> {
    data.get(at..at + 2)
        .map(|b| u16::from_le_bytes([b[0], b[1]]))
        .ok_or_else(|| anyhow!("the zip archive is cut short"))
}

fn u32le(data: &[u8], at: usize) -> Result<u32> {
    data.get(at..at + 4)
        .map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
        .ok_or_else(|| anyhow!("the zip archive is cut short"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions_compare_as_dates() {
        let a = Version::parse("2026.08.19").unwrap();
        let b = Version::parse(" 2026.08.19.1 ").unwrap();
        assert!(b > a);
        assert!(Version::parse("2026.10.01").unwrap() > b);
        assert_eq!(a.to_string(), "2026.08.19");
        assert_eq!(b.to_string(), "2026.08.19.1");
        assert_eq!(Version::parse("2026.08"), None);
        assert_eq!(Version::parse("2026.08.19.partial"), None);
        assert_eq!(Version::parse("nightly"), None);
    }

    #[test]
    fn finds_the_checksum_line() {
        let sums = "abc  yt-dlp\n0123  yt-dlp_win.zip\r\ndef *yt-dlp_win_arm64.zip\n";
        assert_eq!(expected_hash(sums, "yt-dlp_win.zip").as_deref(), Some("0123"));
        assert_eq!(expected_hash(sums, "yt-dlp_win_arm64.zip").as_deref(), Some("def"));
        assert_eq!(expected_hash(sums, "missing"), None);
    }

    #[test]
    fn reads_stored_and_deflated_entries() {
        use flate2::write::DeflateEncoder;
        use flate2::Compression;

        let files: [(&str, &[u8], u16); 3] =
            [("a/", b"", 0), ("a/one.txt", b"hello hello hello", 8), ("two.bin", b"\x00\x01\x02", 0)];
        let mut zip = Vec::new();
        let mut directory = Vec::new();
        for (name, content, method) in files {
            let packed = if method == 8 {
                let mut encoder = DeflateEncoder::new(Vec::new(), Compression::default());
                encoder.write_all(content).unwrap();
                encoder.finish().unwrap()
            } else {
                content.to_vec()
            };
            let mut crc = flate2::Crc::new();
            crc.update(content);
            let offset = zip.len() as u32;
            zip.extend_from_slice(&0x0403_4B50u32.to_le_bytes());
            zip.extend_from_slice(&[20, 0, 0, 0]);
            zip.extend_from_slice(&method.to_le_bytes());
            zip.extend_from_slice(&[0; 4]);
            zip.extend_from_slice(&crc.sum().to_le_bytes());
            zip.extend_from_slice(&(packed.len() as u32).to_le_bytes());
            zip.extend_from_slice(&(content.len() as u32).to_le_bytes());
            zip.extend_from_slice(&(name.len() as u16).to_le_bytes());
            zip.extend_from_slice(&[0, 0]);
            zip.extend_from_slice(name.as_bytes());
            zip.extend_from_slice(&packed);

            directory.extend_from_slice(&0x0201_4B50u32.to_le_bytes());
            directory.extend_from_slice(&[20, 0, 20, 0, 0, 0]);
            directory.extend_from_slice(&method.to_le_bytes());
            directory.extend_from_slice(&[0; 4]);
            directory.extend_from_slice(&crc.sum().to_le_bytes());
            directory.extend_from_slice(&(packed.len() as u32).to_le_bytes());
            directory.extend_from_slice(&(content.len() as u32).to_le_bytes());
            directory.extend_from_slice(&(name.len() as u16).to_le_bytes());
            directory.extend_from_slice(&[0; 12]);
            directory.extend_from_slice(&offset.to_le_bytes());
            directory.extend_from_slice(name.as_bytes());
        }
        let directory_offset = zip.len() as u32;
        zip.extend_from_slice(&directory);
        zip.extend_from_slice(&0x0605_4B50u32.to_le_bytes());
        zip.extend_from_slice(&[0, 0, 0, 0, 3, 0, 3, 0]);
        zip.extend_from_slice(&(directory.len() as u32).to_le_bytes());
        zip.extend_from_slice(&directory_offset.to_le_bytes());
        zip.extend_from_slice(&[0, 0]);

        let dir = tempfile::tempdir().unwrap();
        let archive = dir.path().join("x.zip");
        fs::write(&archive, &zip).unwrap();
        let out = dir.path().join("out");
        extract_zip(&archive, &out).unwrap();
        assert_eq!(fs::read(out.join("a").join("one.txt")).unwrap(), b"hello hello hello");
        assert_eq!(fs::read(out.join("two.bin")).unwrap(), b"\x00\x01\x02");
        assert!(zip_target(&out, "../evil").is_none());
        assert!(zip_target(&out, "/abs").is_none());
    }
}
