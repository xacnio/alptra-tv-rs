//! Updates page and service: version, check now, release notes, and the auto-check/auto-install choices.
//! Reads the public repository's releases: each release.json is validated against the release's assets, and
//! the installer against the manifest's size and SHA-256 before running. No user data is sent; download URLs
//! are built from the version and file name, never read from the manifest.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::io::{Read, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use chrono::{DateTime, Utc};
use gpui::{div, prelude::*, px, AnyElement, Context, FontWeight, Window};
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};
use url::Url;

use super::about::{program_folder, short_date_time};
use super::widgets;
use super::{SettingsView, UPDATES_GROUP};
use crate::i18n::{f, t};
use crate::theme::Palette;

// --- model: GitHub listings and release.json; no network ---

pub const REPOSITORY: &str = "xacnio/alptra-tv-desktop";
pub const RELEASES_URL: &str = "https://api.github.com/repos/xacnio/alptra-tv-desktop/releases?per_page=30";
pub const DOWNLOAD_PAGE: &str = "https://github.com/xacnio/alptra-tv-desktop/releases/latest";

/// Platforms a release has files for, each with its own manifest. release.json stays the Windows one, since
/// released versions read it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Platform {
    Windows,
    Linux,
    MacOs,
}

impl Platform {
    /// The platform this program was built for.
    pub const OWN: Platform = if cfg!(target_os = "macos") {
        Platform::MacOs
    } else if cfg!(target_os = "linux") {
        Platform::Linux
    } else {
        Platform::Windows
    };

    pub fn manifest(self) -> &'static str {
        match self {
            Platform::Windows => "release.json",
            Platform::Linux => "release-linux.json",
            Platform::MacOs => "release-macos.json",
        }
    }

    /// The manifest's platform field.
    fn field(self) -> &'static str {
        match self {
            Platform::Windows => "windows",
            Platform::Linux => "linux",
            Platform::MacOs => "macos",
        }
    }

    /// The keys under the manifest's files.
    fn architectures(self) -> &'static [&'static str] {
        match self {
            Platform::Windows | Platform::Linux => &["x64", "arm64"],
            Platform::MacOs => &["universal"],
        }
    }

    /// Extension of the update installer file.
    pub fn package_extension(self) -> &'static str {
        match self {
            Platform::Windows => "exe",
            Platform::Linux => "AppImage",
            Platform::MacOs => "dmg",
        }
    }
}

const MAX_SIZE: u64 = 800 * 1024 * 1024;
const MAX_NOTES: usize = 4000;
const MAX_MANIFEST_BYTES: usize = 64 * 1024;
const MAX_LIST_BYTES: usize = 2 * 1024 * 1024;
const MAX_CANDIDATES: usize = 20;
const MAX_DEPTH: usize = 8;

/// The languages of a release's notes.
const LANGUAGES: &[&str] = &["tr", "en", "de"];

/// One file of a release: its name, where it is, its SHA-256 (lower-case hex) and its size.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UpdateFile {
    pub name: String,
    pub url: String,
    pub sha256: String,
    pub size: u64,
}

/// One architecture's files: the installer (setup, AppImage or disk image) and, on Windows, the portable zip.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UpdateFiles {
    pub setup: Option<UpdateFile>,
    pub zip: Option<UpdateFile>,
}

/// A release as described by its validated release.json.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UpdateInfo {
    pub code: i32,
    pub name: String,
    pub files: BTreeMap<String, UpdateFiles>,
    pub notes: BTreeMap<String, String>,
    pub date: i64,
}

/// A release in the changelog since this version.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UpdateRelease {
    #[allow(dead_code)] // kept as the manifest gives it
    pub code: i32,
    pub name: String,
    #[allow(dead_code)] // kept as the manifest gives it
    pub date: i64,
    pub notes: BTreeMap<String, String>,
}

impl UpdateRelease {
    /// The notes in `language`, else English, else Turkish.
    pub fn notes_in(&self, language: &str) -> &str {
        [language, "en", "tr"].iter().find_map(|key| self.notes.get(*key)).map_or("", String::as_str)
    }
}

/// An asset of a published GitHub release.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GitAsset {
    pub name: String,
    pub size: i64,
    pub digest: Option<String>,
}

/// A published (not draft, not pre-release) GitHub release and its uploaded assets.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GitRelease {
    pub tag: String,
    pub assets: Vec<GitAsset>,
}

/// Digits as a version part: "0", or no leading zero.
fn plain_number(text: &str) -> bool {
    !text.is_empty() && text.bytes().all(|b| b.is_ascii_digit()) && (text == "0" || !text.starts_with('0'))
}

/// The code of a version name 1.5.7 (major*10000 + minor*100 + patch, minor and patch below 100).
fn code_of_name(name: &str) -> Option<i32> {
    let parts: Vec<&str> = name.split('.').collect();
    if parts.len() != 3 || !parts.iter().all(|part| plain_number(part)) {
        return None;
    }
    let number = |text: &str, max: u64| text.parse::<u64>().ok().filter(|&value| value <= max);
    let (a, b, c) = (number(parts[0], 99_999)?, number(parts[1], 99)?, number(parts[2], 99)?);
    Some((a * 10_000 + b * 100 + c) as i32)
}

/// The code of a release tag v1.5.7; none for any other tag.
pub fn code_of_tag(tag: &str) -> Option<i32> {
    code_of_name(tag.strip_prefix('v')?)
}

/// Release architecture name for this process: x64 or arm64; universal on macOS.
pub fn architecture() -> Option<&'static str> {
    if Platform::OWN == Platform::MacOs {
        Some("universal")
    } else if cfg!(target_arch = "x86_64") {
        Some("x64")
    } else if cfg!(target_arch = "aarch64") {
        Some("arm64")
    } else {
        None
    }
}

/// A release asset URL, built from the version name and file name.
pub fn asset_url(name: &str, file: &str) -> String {
    format!("https://github.com/{REPOSITORY}/releases/download/v{name}/{file}")
}

/// Setup or zip file name for a version and architecture.
pub fn file_name(name: &str, architecture: &str, setup: bool) -> String {
    format!("AlptraTV_{name}_{architecture}{}", if setup { "_setup.exe" } else { ".zip" })
}

/// AppImage or disk image file name, as the build names it.
pub fn package_name(platform: Platform, name: &str, architecture: &str) -> Option<String> {
    match (platform, architecture) {
        (Platform::Linux, "x64") => Some(format!("AlptraTV_{name}_x86_64.AppImage")),
        (Platform::Linux, "arm64") => Some(format!("AlptraTV_{name}_aarch64.AppImage")),
        (Platform::MacOs, "universal") => Some(format!("AlptraTV_{name}_universal.dmg")),
        _ => None,
    }
}

/// A file's address: https, at most 2048 characters, on github.com, with no user, port or fragment.
pub fn url_allowed(url: &str) -> bool {
    if url.is_empty() || url.len() > 2048 {
        return false;
    }
    let Ok(parsed) = Url::parse(url) else { return false };
    parsed.scheme() == "https"
        && parsed.host_str().is_some_and(|host| host.eq_ignore_ascii_case("github.com"))
        && parsed.port().is_none()
        && parsed.username().is_empty()
        && parsed.password().is_none()
        && parsed.fragment().is_none()
}

/// Where a download may be redirected to: GitHub and its release asset hosts, over https.
pub fn download_host_allowed(url: &Url) -> bool {
    const HOSTS: &[&str] = &["github.com", "objects.githubusercontent.com", "release-assets.githubusercontent.com"];
    url.scheme() == "https"
        && url.port().is_none()
        && url.username().is_empty()
        && url.password().is_none()
        && url.host_str().is_some_and(|host| HOSTS.iter().any(|allowed| host.eq_ignore_ascii_case(allowed)))
}

fn text_of(value: &Value) -> Option<&str> {
    value.as_str()
}

fn text_field(object: &Map<String, Value>, name: &str) -> Option<String> {
    object.get(name).and_then(text_of).map(str::to_owned)
}

/// A whole number, as an integer or a float with nothing after the point.
fn whole(value: &Value) -> Option<i64> {
    let number = value.as_number()?;
    if let Some(whole) = number.as_i64() {
        return Some(whole);
    }
    number.as_f64().filter(|d| d.floor() == *d && d.abs() < 9.0e15).map(|d| d as i64)
}

/// Published releases from the API, in order; drafts, pre-releases and assets not uploaded are omitted.
pub fn parse_releases(text: &str) -> Option<Vec<GitRelease>> {
    if text.is_empty() || text.len() > MAX_LIST_BYTES {
        return None;
    }
    let Value::Array(items) = serde_json::from_str::<Value>(text).ok()? else { return None };
    let mut releases = Vec::new();
    for item in &items {
        let Some(item) = item.as_object() else { continue };
        let flag = |name: &str| item.get(name).and_then(Value::as_bool);
        if flag("draft") != Some(false) || flag("prerelease") != Some(false) {
            continue;
        }
        let Some(tag) = text_field(item, "tag_name").filter(|tag| (1..=64).contains(&tag.encode_utf16().count())) else {
            continue;
        };
        let mut assets = Vec::new();
        for asset in item.get("assets").and_then(Value::as_array).into_iter().flatten() {
            let Some(asset) = asset.as_object() else { continue };
            let (Some(name), Some(size)) = (text_field(asset, "name").filter(|n| !n.is_empty()), asset.get("size").and_then(whole))
            else {
                continue;
            };
            if text_field(asset, "state").is_some_and(|state| state != "uploaded") {
                continue;
            }
            assets.push(GitAsset { name, size, digest: text_field(asset, "digest") });
        }
        releases.push(GitRelease { tag, assets });
    }
    Some(releases)
}

/// Releases worth fetching the manifest of: a plain tag above `own_code` with a reasonably sized release.json;
/// one per version, newest first, at most MAX_CANDIDATES.
pub fn candidates(releases: &[GitRelease], own_code: i32, manifest: &str) -> Vec<(GitRelease, i32)> {
    let mut seen = HashSet::new();
    let mut out: Vec<(GitRelease, i32)> = releases
        .iter()
        .filter_map(|release| code_of_tag(&release.tag).map(|code| (release, code)))
        .filter(|(release, code)| {
            *code > own_code
                && release
                    .assets
                    .iter()
                    .any(|asset| asset.name == manifest && asset.size > 0 && asset.size <= MAX_MANIFEST_BYTES as i64)
        })
        .filter(|(_, code)| seen.insert(*code))
        .map(|(release, code)| (release.clone(), code))
        .collect();
    out.sort_by_key(|pair| std::cmp::Reverse(pair.1));
    out.truncate(MAX_CANDIDATES);
    out
}

/// Validates the manifest against the release's assets: every named file exists with the stated size and,
/// where GitHub provides one, SHA-256. A release whose files disagree is rejected entirely.
pub fn cross_check(info: &UpdateInfo, release: &GitRelease) -> bool {
    if release.tag != format!("v{}", info.name) {
        return false;
    }
    let files = info.files.values().flat_map(|files| [files.setup.as_ref(), files.zip.as_ref()]).flatten();
    for file in files {
        let Some(asset) = release.assets.iter().find(|asset| asset.name == file.name) else { return false };
        if asset.size < 0 || asset.size as u64 != file.size {
            return false;
        }
        if let Some(digest) = &asset.digest {
            let sha = digest.get(..7).filter(|head| head.eq_ignore_ascii_case("sha256:")).map(|_| &digest[7..]);
            if sha.is_some_and(|sha| !sha.eq_ignore_ascii_case(&file.sha256)) {
                return false;
            }
        }
    }
    true
}

/// Deepest nesting of the text, or None when an object has a duplicate key. Only keys are checked here;
/// JSON validity is left to the parser.
fn nesting_without_twins(text: &str) -> Option<usize> {
    let bytes = text.as_bytes();
    let mut stack: Vec<Option<HashSet<String>>> = Vec::new();
    let mut deepest = 0;
    let mut at = 0;
    while at < bytes.len() {
        match bytes[at] {
            b'{' => stack.push(Some(HashSet::new())),
            b'[' => stack.push(None),
            b'}' | b']' => {
                stack.pop();
            }
            b'"' => {
                let start = at;
                at += 1;
                while at < bytes.len() && bytes[at] != b'"' {
                    at += if bytes[at] == b'\\' { 2 } else { 1 };
                }
                let raw = text.get(start..=at.min(bytes.len() - 1))?;
                let mut next = at + 1;
                while next < bytes.len() && bytes[next].is_ascii_whitespace() {
                    next += 1;
                }
                if next < bytes.len() && bytes[next] == b':' {
                    if let Some(Some(keys)) = stack.last_mut() {
                        let key: String = serde_json::from_str(raw).ok()?;
                        if !keys.insert(key) {
                            return None;
                        }
                    }
                }
            }
            _ => {}
        }
        deepest = deepest.max(stack.len());
        at += 1;
    }
    Some(deepest)
}

/// An object's fields; None when not an object or a field is not allowed.
fn fields<'a>(value: &'a Value, allowed: &[&str]) -> Option<&'a Map<String, Value>> {
    let object = value.as_object()?;
    object.keys().all(|key| allowed.contains(&key.as_str())).then_some(object)
}

fn lower_hex(text: &str, length: usize) -> bool {
    text.len() == length && text.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// 2026-01-02T03:04:05, a fraction maybe, and Z or an offset.
fn date_shaped(text: &str) -> bool {
    let b = text.as_bytes();
    let digits = |range: std::ops::Range<usize>| b.get(range).is_some_and(|part| part.iter().all(u8::is_ascii_digit));
    if b.len() < 20
        || !digits(0..4)
        || b[4] != b'-'
        || !digits(5..7)
        || b[7] != b'-'
        || !digits(8..10)
        || b[10] != b'T'
        || !digits(11..13)
        || b[13] != b':'
        || !digits(14..16)
        || b[16] != b':'
        || !digits(17..19)
    {
        return false;
    }
    let mut rest = &text[19..];
    if let Some(fraction) = rest.strip_prefix('.') {
        let count = fraction.bytes().take_while(u8::is_ascii_digit).count();
        if count == 0 {
            return false;
        }
        rest = &fraction[count..];
    }
    let r = rest.as_bytes();
    rest == "Z"
        || (r.len() == 6
            && (r[0] == b'+' || r[0] == b'-')
            && r[1..3].iter().all(u8::is_ascii_digit)
            && r[3] == b':'
            && r[4..6].iter().all(u8::is_ascii_digit))
}

/// One notes text: non-empty, at most MAX_NOTES bytes, no control characters except line feed.
pub fn notes_valid(text: &str) -> bool {
    !text.trim().is_empty() && text.len() <= MAX_NOTES && text.chars().all(|c| c == '\n' || !c.is_control())
}

fn file_of(value: &Value, name: &str, expected: String) -> Option<UpdateFile> {
    let f = fields(value, &["file", "sha256", "size"]).filter(|f| f.len() == 3)?;
    if text_of(&f["file"]) != Some(expected.as_str()) {
        return None;
    }
    let sha = text_of(&f["sha256"]).filter(|sha| lower_hex(sha, 64))?;
    let size = whole(&f["size"]).filter(|&size| size >= 1 && size as u64 <= MAX_SIZE)?;
    Some(UpdateFile { url: asset_url(name, &expected), name: expected, sha256: sha.to_owned(), size: size as u64 })
}

/// Strict manifest parse: all fields present, none unknown, no duplicate keys, code/name/tag consistent with
/// `tag` (the release's), file names exactly as built, hashes and sizes well-formed. Windows lists a setup and
/// a zip per architecture; Linux and macOS one package each.
pub fn parse_manifest(text: &str, tag: &str, platform: Platform) -> Option<UpdateInfo> {
    if text.len() > MAX_MANIFEST_BYTES {
        return None;
    }
    let tag_code = code_of_tag(tag)?;
    if nesting_without_twins(text)? > MAX_DEPTH {
        return None;
    }
    let root: Value = serde_json::from_str(text).ok()?;
    let top = fields(&root, &["v", "platform", "code", "name", "commit", "date", "files", "notes"]).filter(|f| f.len() == 8)?;
    if whole(&top["v"]) != Some(1) || text_of(&top["platform"]) != Some(platform.field()) {
        return None;
    }
    let name = text_of(&top["name"]).filter(|name| code_of_name(name).is_some())?;
    if format!("v{name}") != tag || whole(&top["code"]) != Some(tag_code as i64) {
        return None;
    }
    text_of(&top["commit"]).filter(|commit| lower_hex(commit, 40))?;
    let date = text_of(&top["date"]).filter(|date| date_shaped(date))?;
    let date = DateTime::parse_from_rfc3339(date).ok()?.timestamp();

    let first = platform.architectures()[0];
    let architectures = fields(&top["files"], platform.architectures()).filter(|f| f.contains_key(first))?;
    let mut files = BTreeMap::new();
    for (architecture, entry) in architectures {
        let entry = if platform == Platform::Windows {
            let pair = fields(entry, &["setup", "zip"]).filter(|f| f.len() == 2)?;
            let setup = file_of(&pair["setup"], name, file_name(name, architecture, true))?;
            let zip = file_of(&pair["zip"], name, file_name(name, architecture, false))?;
            UpdateFiles { setup: Some(setup), zip: Some(zip) }
        } else {
            let one = fields(entry, &["package"]).filter(|f| f.len() == 1)?;
            let package = file_of(&one["package"], name, package_name(platform, name, architecture)?)?;
            UpdateFiles { setup: Some(package), zip: None }
        };
        files.insert(architecture.clone(), entry);
    }

    let notes_fields = fields(&top["notes"], LANGUAGES).filter(|f| f.contains_key("tr") && f.contains_key("en"))?;
    let mut notes = BTreeMap::new();
    for language in LANGUAGES {
        let Some(element) = notes_fields.get(*language) else { continue };
        let value = text_of(element).filter(|value| notes_valid(value))?;
        notes.insert((*language).to_owned(), value.to_owned());
    }
    Some(UpdateInfo { code: tag_code, name: name.to_owned(), files, notes, date })
}

/// Newest validated release above `own_code`, and every one from this version up to it, newest first.
pub fn offer(checked: Vec<UpdateInfo>, own_code: i32) -> (Option<UpdateInfo>, Vec<UpdateRelease>) {
    let mut newer: Vec<UpdateInfo> = checked.into_iter().filter(|info| info.code > own_code).collect();
    newer.sort_by_key(|info| std::cmp::Reverse(info.code));
    let mut seen = HashSet::new();
    newer.retain(|info| seen.insert(info.code));
    let notes = newer
        .iter()
        .map(|info| UpdateRelease { code: info.code, name: info.name.clone(), date: info.date, notes: info.notes.clone() })
        .collect();
    (newer.into_iter().next(), notes)
}

/// A note's lines, bullets stripped.
pub fn items(notes: &str) -> Vec<String> {
    notes
        .split('\n')
        .map(|line| {
            let line = line.trim();
            if let Some(rest) = line.strip_prefix('•') {
                rest.trim()
            } else if line == "-" || line.starts_with("- ") {
                line[1..].trim()
            } else {
                line
            }
        })
        .filter(|line| !line.is_empty())
        .map(str::to_owned)
        .collect()
}

// --- service: checking, downloading, and the installer pending until close ---

/// This program's version as major.minor.patch.
pub fn own_name() -> &'static str {
    static NAME: OnceLock<String> = OnceLock::new();
    NAME.get_or_init(|| {
        let version = env!("CARGO_PKG_VERSION").split(['+', '-']).next().unwrap_or_default();
        let mut parts: Vec<&str> = version.split('.').take(3).collect();
        parts.resize(3, "0");
        parts.join(".")
    })
}

/// This program's version code (major*10000 + minor*100 + patch).
pub fn own_code() -> i32 {
    let parts: Vec<i32> = own_name().split('.').map(|part| part.parse().unwrap_or(0)).collect();
    parts[0] * 10_000 + parts[1] * 100 + parts[2]
}

/// Installed by the setup: its uninstaller sits next to it. A copy from the zip has none.
pub fn installed_by_setup() -> bool {
    static INSTALLED: OnceLock<bool> = OnceLock::new();
    *INSTALLED.get_or_init(|| program_folder().join("unins000.exe").is_file())
}

/// Microsoft Store install: the Store updates it; GitHub is never queried.
pub fn store_managed() -> bool {
    #[cfg(windows)]
    {
        crate::autostart::is_packaged()
    }
    #[cfg(not(windows))]
    {
        false
    }
}

/// The AppImage this process runs from, per its runtime.
pub fn appimage_path() -> Option<PathBuf> {
    if Platform::OWN != Platform::Linux {
        return None;
    }
    std::env::var_os("APPIMAGE").map(PathBuf::from).filter(|path| path.is_absolute() && path.is_file())
}

/// The .app bundle this process runs from.
pub fn bundle_path() -> Option<PathBuf> {
    if Platform::OWN != Platform::MacOs {
        return None;
    }
    let program = std::env::current_exe().ok()?;
    let bundle = program.parent()?.parent()?.parent()?.to_path_buf();
    bundle.extension().is_some_and(|extension| extension.eq_ignore_ascii_case("app")).then_some(bundle)
}

/// What restarts this program: the AppImage itself, not its mounted copy, which ends with this process.
pub fn launcher() -> Option<PathBuf> {
    appimage_path().or_else(|| std::env::current_exe().ok())
}

/// Whether a file can be created in the folder.
fn folder_writable(folder: &std::path::Path) -> bool {
    let probe = folder.join(format!(".alptra-write-{}", std::process::id()));
    let made = std::fs::OpenOptions::new().write(true).create_new(true).open(&probe).is_ok();
    let _ = std::fs::remove_file(&probe);
    made
}

/// Whether this copy can update itself in place: setup-installed on Windows, or an AppImage or bundle in a
/// user-writable folder elsewhere; never a Store install.
pub fn can_install_itself() -> bool {
    static CAN: OnceLock<bool> = OnceLock::new();
    *CAN.get_or_init(|| {
        if store_managed() {
            return false;
        }
        match Platform::OWN {
            Platform::Windows => installed_by_setup(),
            Platform::Linux => appimage_path().and_then(|path| path.parent().map(folder_writable)).unwrap_or(false),
            Platform::MacOs => bundle_path().and_then(|path| path.parent().map(folder_writable)).unwrap_or(false),
        }
    })
}

/// Installer download location: the program's data folder, writable only by this user.
fn updates_folder() -> PathBuf {
    alptra_engine::data_folder::root().join("updates")
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    UpToDate,
    Available,
    Failed,
}

/// Result of one check: an update with the notes in between, or the reason there is none.
#[derive(Clone, Debug)]
pub struct Outcome {
    pub kind: Kind,
    pub update: Option<UpdateInfo>,
    pub notes: Vec<UpdateRelease>,
    pub at: DateTime<Utc>,
}

impl Outcome {
    fn new(kind: Kind, update: Option<UpdateInfo>, notes: Vec<UpdateRelease>) -> Self {
        Self { kind, update, notes, at: Utc::now() }
    }

    /// Files for this process's architecture.
    pub fn files(&self) -> Option<&UpdateFiles> {
        self.update.as_ref()?.files.get(architecture()?)
    }
}

#[derive(Default)]
struct Service {
    /// Latest result, kept for the settings page.
    latest: Option<Outcome>,
    /// Latest release list with its ETag: re-requesting with it costs no rate limit when unchanged.
    etag: Option<String>,
    releases: Option<Vec<GitRelease>>,
    /// Validated manifests so far, by tag; each is read once per run.
    manifests: HashMap<String, Option<UpdateInfo>>,
    /// Installer ready and waiting for the program to close: its path and SHA-256.
    pending: Option<(PathBuf, String)>,
}

fn service() -> std::sync::MutexGuard<'static, Service> {
    static SERVICE: OnceLock<Mutex<Service>> = OnceLock::new();
    SERVICE.get_or_init(Default::default).lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// One check at a time.
static BUSY: Mutex<()> = Mutex::new(());

pub fn latest() -> Option<Outcome> {
    service().latest.clone()
}

/// Marks a downloaded, verified installer to run when the program closes.
pub fn schedule(path: PathBuf, sha256: String) {
    service().pending = Some((path, sha256));
}

/// The installer pending for close, taken once.
pub fn take_pending_install() -> Option<(PathBuf, String)> {
    service().pending.take()
}

/// Restart the program after the update (the user chose to install now). The Windows setup restarts it itself.
static RESTART_AFTER: AtomicBool = AtomicBool::new(false);

pub fn restart_after_install() {
    RESTART_AFTER.store(true, Ordering::Relaxed);
}

/// Setup switches: silent, no reboot, close the program and restart it afterwards.
pub const INSTALLER_ARGUMENTS: &str = "/SILENT /SUPPRESSMSGBOXES /NORESTART /CLOSEAPPLICATIONS /LAUNCH=1";

/// Command line of the helper that runs the installer after this process exits: this executable started again.
pub fn helper_arguments(process_id: u32, path: &std::path::Path, sha256: &str) -> Vec<String> {
    vec![
        "--after-pid".into(),
        process_id.to_string(),
        "--install-update".into(),
        path.to_string_lossy().into_owned(),
        "--update-sha256".into(),
        sha256.to_owned(),
    ]
}

/// When the window has closed: starts the helper to wait for this process, re-verify the installer and run it.
pub fn start_pending_installer() {
    let Some((path, sha256)) = take_pending_install() else { return };
    if Platform::OWN != Platform::Windows {
        install_in_place(&path, &sha256);
        return;
    }
    let Ok(own) = std::env::current_exe() else { return };
    let mut command = std::process::Command::new(&own);
    command.args(helper_arguments(std::process::id(), &path, &sha256));
    if let Some(folder) = own.parent() {
        command.current_dir(folder);
    }
    if let Err(e) = command.spawn() {
        log::info!("update: the installer helper did not start: {e}");
    }
}

/// What the helper finds about its installer.
#[derive(Debug, PartialEq, Eq)]
pub enum InstallerCheck {
    /// Not a file in the downloads folder, or not an .exe: never run.
    Elsewhere,
    /// No longer the verified file: deleted, not run.
    Changed,
    Ready(PathBuf),
}

/// Linux and macOS, on exit: the AppImage or bundle is replaced in place (the running one keeps its open
/// files), and the new one starts if the user chose to install now.
fn install_in_place(path: &std::path::Path, sha256: &str) {
    let checked = check_installer(&path.to_string_lossy(), sha256, &updates_folder(), Platform::OWN.package_extension());
    let InstallerCheck::Ready(package) = checked else {
        log::info!("update: the package is not the one that was checked; not installed");
        return;
    };
    let done = match Platform::OWN {
        Platform::Linux => appimage_path().ok_or_else(|| anyhow::anyhow!("not an AppImage")).and_then(|target| replace_appimage(&package, &target)),
        Platform::MacOs => bundle_path().ok_or_else(|| anyhow::anyhow!("not a bundle")).and_then(|target| replace_bundle(&package, &target)),
        Platform::Windows => return,
    };
    let _ = std::fs::remove_file(&package);
    match done {
        Ok(()) => log::info!("update: installed"),
        Err(e) => log::warn!("update: not installed: {e}"),
    }
    if RESTART_AFTER.load(Ordering::Relaxed) {
        let Some(program) = launcher() else { return };
        let started = std::process::Command::new(&program).args(["--after-pid", &std::process::id().to_string()]).spawn();
        if let Err(e) = started {
            log::warn!("update: the program did not start again: {e}");
        }
    }
}

/// Copies the new AppImage next to the old one, makes it executable and renames it over: the file keeps its
/// name, so launchers still work.
fn replace_appimage(package: &std::path::Path, target: &std::path::Path) -> anyhow::Result<()> {
    let folder = target.parent().ok_or_else(|| anyhow::anyhow!("no folder"))?;
    let name = target.file_name().ok_or_else(|| anyhow::anyhow!("no name"))?.to_string_lossy();
    let staging = folder.join(format!(".{name}.new"));
    let result = (|| -> anyhow::Result<()> {
        std::fs::copy(package, &staging)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&staging, std::fs::Permissions::from_mode(0o755))?;
        }
        std::fs::rename(&staging, target)?;
        Ok(())
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&staging);
    }
    result
}

/// Attaches the disk image, copies its bundle next to the old one and swaps them with two renames; the old
/// one is restored if the second fails.
fn replace_bundle(image: &std::path::Path, target: &std::path::Path) -> anyhow::Result<()> {
    let run = |program: &str, args: &[&std::ffi::OsStr]| -> anyhow::Result<()> {
        let status = std::process::Command::new(program).args(args).stdout(std::process::Stdio::null()).status()?;
        anyhow::ensure!(status.success(), "{program} failed: {status}");
        Ok(())
    };
    let mount = updates_folder().join("mount");
    let _ = run("hdiutil", &["detach".as_ref(), mount.as_os_str(), "-force".as_ref()]);
    std::fs::create_dir_all(&mount)?;
    run(
        "hdiutil",
        &["attach".as_ref(), "-nobrowse".as_ref(), "-readonly".as_ref(), "-noautoopen".as_ref(), "-mountpoint".as_ref(), mount.as_os_str(), image.as_os_str()],
    )?;
    let result = (|| -> anyhow::Result<()> {
        let source = std::fs::read_dir(&mount)?
            .flatten()
            .map(|entry| entry.path())
            .find(|path| path.is_dir() && path.extension().is_some_and(|extension| extension.eq_ignore_ascii_case("app")))
            .ok_or_else(|| anyhow::anyhow!("no bundle in the image"))?;
        let folder = target.parent().ok_or_else(|| anyhow::anyhow!("no folder"))?;
        let name = target.file_name().ok_or_else(|| anyhow::anyhow!("no name"))?.to_string_lossy().into_owned();
        let staging = folder.join(format!(".{name}.new"));
        let old = folder.join(format!(".{name}.old"));
        let _ = std::fs::remove_dir_all(&staging);
        let _ = std::fs::remove_dir_all(&old);
        if let Err(e) = run("ditto", &[source.as_os_str(), staging.as_os_str()]) {
            let _ = std::fs::remove_dir_all(&staging);
            return Err(e);
        }
        std::fs::rename(target, &old)?;
        if let Err(e) = std::fs::rename(&staging, target) {
            let _ = std::fs::rename(&old, target);
            let _ = std::fs::remove_dir_all(&staging);
            return Err(e.into());
        }
        let _ = std::fs::remove_dir_all(&old);
        Ok(())
    })();
    let _ = run("hdiutil", &["detach".as_ref(), mount.as_os_str(), "-quiet".as_ref()]);
    let _ = std::fs::remove_dir(&mount);
    result
}

/// The installer is in the downloads folder, of the platform's type, and still matches the verified SHA-256.
pub fn check_installer(path: &str, expected: &str, folder: &std::path::Path, kind: &str) -> InstallerCheck {
    let full = std::path::absolute(path).unwrap_or_else(|_| PathBuf::from(path));
    let folder = std::path::absolute(folder).unwrap_or_else(|_| folder.to_path_buf());
    let inside = {
        let folder = folder.to_string_lossy().trim_end_matches(['\\', '/']).to_lowercase();
        full.to_string_lossy().to_lowercase().starts_with(&format!("{folder}{}", std::path::MAIN_SEPARATOR))
    };
    let exe = full.extension().is_some_and(|extension| extension.eq_ignore_ascii_case(kind));
    if !inside || !exe || !full.is_file() {
        return InstallerCheck::Elsewhere;
    }
    let digest = std::fs::File::open(&full).and_then(|mut file| {
        let mut sha = Sha256::new();
        std::io::copy(&mut file, &mut sha)?;
        Ok(format!("{:x}", sha.finalize()))
    });
    match digest {
        Ok(digest) if digest.eq_ignore_ascii_case(expected) => InstallerCheck::Ready(full),
        _ => {
            let _ = std::fs::remove_file(&full);
            InstallerCheck::Changed
        }
    }
}

/// Helper side, at program start: true when this process was started to run an installer, which it does
/// once the file verifies. The caller exits afterwards.
pub fn run_installer_helper(args: &crate::args::Args) -> bool {
    let (Some(path), Some(expected)) = (args.value("--install-update"), args.value("--update-sha256")) else {
        return false;
    };
    if path.is_empty() || expected.len() != 64 {
        return false;
    }
    match check_installer(path, expected, &updates_folder(), "exe") {
        InstallerCheck::Elsewhere => log::info!("update: the installer is not where downloads go; not run"),
        InstallerCheck::Changed => log::info!("update: the installer changed after it was checked; not run"),
        InstallerCheck::Ready(full) => {
            if let Err(e) = shell_run(&full, INSTALLER_ARGUMENTS, &updates_folder()) {
                log::info!("update: the installer did not start: {e}");
            }
        }
    }
    true
}

/// Started through the shell, so the setup can request elevation.
#[cfg(windows)]
fn shell_run(file: &std::path::Path, arguments: &str, directory: &std::path::Path) -> anyhow::Result<()> {
    use windows::core::{w, PCWSTR};
    use windows::Win32::UI::Shell::{ShellExecuteExW, SEE_MASK_NOASYNC, SHELLEXECUTEINFOW};
    use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

    let wide = |text: &str| -> Vec<u16> { text.encode_utf16().chain(std::iter::once(0)).collect() };
    let (file, parameters, directory) =
        (wide(&file.to_string_lossy()), wide(arguments), wide(&directory.to_string_lossy()));
    let mut info = SHELLEXECUTEINFOW {
        cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOASYNC,
        lpVerb: w!("open"),
        lpFile: PCWSTR(file.as_ptr()),
        lpParameters: PCWSTR(parameters.as_ptr()),
        lpDirectory: PCWSTR(directory.as_ptr()),
        nShow: SW_SHOWNORMAL.0,
        ..Default::default()
    };
    unsafe { ShellExecuteExW(&mut info) }?;
    Ok(())
}

#[cfg(not(windows))]
fn shell_run(_: &std::path::Path, _: &str, _: &std::path::Path) -> anyhow::Result<()> {
    anyhow::bail!("not on Windows")
}

/// Redirects are never followed automatically, and each request has its own agent so no cookies carry over.
fn agent() -> ureq::Agent {
    ureq::AgentBuilder::new()
        .redirects(0)
        .timeout_connect(Duration::from_secs(15))
        .timeout(Duration::from_secs(30 * 60))
        .user_agent(&format!("AlptraTV/{} ({})", own_name(), Platform::OWN.field()))
        .build()
}

/// A GET regardless of status; an error only when no response came.
fn get(url: &str, headers: &[(&str, &str)]) -> Result<ureq::Response, String> {
    let mut request = agent().get(url);
    for (name, value) in headers {
        request = request.set(name, value);
    }
    match request.call() {
        Ok(response) | Err(ureq::Error::Status(_, response)) => Ok(response),
        Err(ureq::Error::Transport(transport)) => Err(transport.kind().to_string()),
    }
}

fn is_redirect(status: u16) -> bool {
    matches!(status, 301 | 302 | 303 | 307 | 308)
}

fn success(status: u16) -> bool {
    (200..300).contains(&status)
}

fn read_limited(response: ureq::Response, limit: usize) -> Result<String, String> {
    if response.header("Content-Length").and_then(|length| length.parse::<u64>().ok()).is_some_and(|l| l > limit as u64) {
        return Err("too long".into());
    }
    let mut buffer = Vec::new();
    response.into_reader().take(limit as u64 + 1).read_to_end(&mut buffer).map_err(|e| e.kind().to_string())?;
    if buffer.len() > limit {
        return Err("too long".into());
    }
    Ok(String::from_utf8_lossy(&buffer).into_owned())
}

/// A GET following redirects only to GitHub hosts over https; the final response, or None when refused.
fn get_following(url: &str) -> Result<Option<ureq::Response>, String> {
    let mut url = Url::parse(url).map_err(|e| e.to_string())?;
    for _ in 0..=5 {
        if !download_host_allowed(&url) {
            log::info!("update: a request to {} was refused", url.host_str().unwrap_or_default());
            return Ok(None);
        }
        let response = get(url.as_str(), &[])?;
        if !is_redirect(response.status()) {
            return Ok(Some(response));
        }
        let Some(next) = response.header("Location").and_then(|location| url.join(location).ok()) else {
            return Ok(None);
        };
        url = next;
    }
    Ok(None)
}

/// The release list from GitHub's public API, unauthenticated. Its rate limit (403 or 429) is a quiet retry.
fn read_releases() -> Result<Option<Vec<GitRelease>>, String> {
    let (etag, cached) = {
        let state = service();
        (state.etag.clone(), state.releases.clone())
    };
    let mut headers = vec![("Accept", "application/vnd.github+json"), ("X-GitHub-Api-Version", "2022-11-28")];
    if let (Some(etag), Some(_)) = (&etag, &cached) {
        headers.push(("If-None-Match", etag.as_str()));
    }
    let response = get(RELEASES_URL, &headers)?;
    if response.status() == 304 {
        if let Some(cached) = cached {
            return Ok(Some(cached));
        }
    }
    if !success(response.status()) {
        log::info!("update: GitHub answered {}", response.status());
        return Ok(None);
    }
    let etag = response.header("ETag").map(str::to_owned);
    let Some(parsed) = parse_releases(&read_limited(response, MAX_LIST_BYTES)?) else { return Ok(None) };
    let mut state = service();
    state.releases = Some(parsed.clone());
    state.etag = etag;
    Ok(Some(parsed))
}

fn read_manifest(release: &GitRelease) -> Result<Option<UpdateInfo>, String> {
    if let Some(known) = service().manifests.get(&release.tag) {
        return Ok(known.clone());
    }
    let name = &release.tag[1..];
    let response = match get_following(&asset_url(name, Platform::OWN.manifest()))? {
        Some(response) if success(response.status()) => response,
        _ => {
            log::info!("update: no manifest for {}", release.tag);
            return Ok(None);
        }
    };
    let info = parse_manifest(&read_limited(response, MAX_MANIFEST_BYTES)?, &release.tag, Platform::OWN);
    if info.is_none() {
        log::info!("update: the manifest of {} is not valid; refused", release.tag);
    }
    service().manifests.insert(release.tag.clone(), info.clone());
    Ok(info)
}

fn check_core() -> Outcome {
    let attempt = || -> Result<Outcome, String> {
        let Some(releases) = read_releases()? else { return Ok(Outcome::new(Kind::Failed, None, Vec::new())) };
        let mut verified = Vec::new();
        for (release, _) in candidates(&releases, own_code(), Platform::OWN.manifest()) {
            let Some(info) = read_manifest(&release)? else { continue };
            if !cross_check(&info, &release) {
                log::info!("update: {} lists other files than its manifest; refused", release.tag);
                continue;
            }
            verified.push(info);
        }
        Ok(match offer(verified, own_code()) {
            (Some(offered), notes) => Outcome::new(Kind::Available, Some(offered), notes),
            (None, _) => Outcome::new(Kind::UpToDate, None, Vec::new()),
        })
    };
    attempt().unwrap_or_else(|e| {
        log::info!("update: check failed: {e}");
        Outcome::new(Kind::Failed, None, Vec::new())
    })
}

/// Fetches published releases and the manifests of newer ones, one check at a time. Automatic checks are
/// skipped within 12 hours of the last. Blocking: off the UI thread only.
pub fn check(automatic: bool) -> Option<Outcome> {
    if automatic && !prefs::due_for_check(chrono::Duration::hours(12)) {
        return None;
    }
    let _busy = BUSY.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    let outcome = check_core();
    // A failure does not count as a check: the next start retries.
    if outcome.kind != Kind::Failed {
        prefs::note_checked(outcome.at);
    }
    service().latest = Some(outcome.clone());
    Some(outcome)
}

/// Downloads the setup to the updates folder and returns its path once size and SHA-256 match the manifest;
/// deletes the file otherwise. `progress` takes the fraction done as f32 bits; `cancel` stops it.
pub fn download(file: &UpdateFile, progress: &AtomicU32, cancel: &AtomicBool) -> Option<PathBuf> {
    if !url_allowed(&file.url) {
        return None;
    }
    let folder = updates_folder();
    if let Err(e) = std::fs::create_dir_all(&folder) {
        log::info!("update: download failed: {e}");
        return None;
    }
    // Leftovers from an earlier attempt.
    for old in std::fs::read_dir(&folder).into_iter().flatten().flatten() {
        if old.path().is_file() {
            let _ = std::fs::remove_file(old.path());
        }
    }
    let part = folder.join(format!("{}.part", file.sha256));
    let done = folder.join(format!("{}.{}", file.sha256, Platform::OWN.package_extension()));
    let result = download_to(file, &part, &done, progress, cancel);
    let _ = std::fs::remove_file(&part);
    result.unwrap_or_else(|e| {
        log::info!("update: download failed: {e}");
        None
    })
}

fn download_to(
    file: &UpdateFile,
    part: &std::path::Path,
    done: &std::path::Path,
    progress: &AtomicU32,
    cancel: &AtomicBool,
) -> Result<Option<PathBuf>, String> {
    let mut url = Url::parse(&file.url).map_err(|e| e.to_string())?;
    let mut hop = 0;
    let response = loop {
        let response = get(url.as_str(), &[])?;
        if !is_redirect(response.status()) {
            break response;
        }
        let next = response.header("Location").and_then(|location| url.join(location).ok());
        let Some(next) = next.filter(|_| hop < 5) else { return Ok(None) };
        if !download_host_allowed(&next) {
            log::info!("update: a redirect to {} was refused", next.host_str().unwrap_or_default());
            return Ok(None);
        }
        url = next;
        hop += 1;
    };
    if !success(response.status()) {
        return Ok(None);
    }
    if response.header("Content-Length").and_then(|length| length.parse::<u64>().ok()).is_some_and(|l| l != file.size) {
        return Ok(None);
    }

    let mut sha = Sha256::new();
    let mut total: u64 = 0;
    {
        let mut input = response.into_reader();
        let mut output = std::fs::File::create(part).map_err(|e| e.kind().to_string())?;
        let mut block = vec![0u8; 81920];
        loop {
            if cancel.load(Ordering::Relaxed) {
                return Ok(None);
            }
            let read = input.read(&mut block).map_err(|e| e.kind().to_string())?;
            if read == 0 {
                break;
            }
            total += read as u64;
            if total > file.size {
                break;
            }
            sha.update(&block[..read]);
            output.write_all(&block[..read]).map_err(|e| e.kind().to_string())?;
            progress.store((total as f32 / file.size as f32).to_bits(), Ordering::Relaxed);
        }
        output.flush().map_err(|e| e.kind().to_string())?;
    }
    if total != file.size {
        log::info!("update: the download was not the size the manifest gives");
        return Ok(None);
    }
    if !format!("{:x}", sha.finalize()).eq_ignore_ascii_case(&file.sha256) {
        log::info!("update: the download did not match the manifest's SHA-256");
        return Ok(None);
    }
    std::fs::rename(part, done).map_err(|e| e.kind().to_string())?;
    Ok(Some(done.to_path_buf()))
}

/// Update preferences and last check time, in the program's settings store.
pub(in crate::app) mod prefs {
    use alptra_engine::iptv::store::IptvStore;
    use chrono::{DateTime, Utc};

    pub const AUTO_CHECK_KEY: &str = "update_auto_check";
    pub const AUTO_INSTALL_KEY: &str = "update_auto_install";
    const LAST_CHECK_KEY: &str = "update_last_check";

    pub fn read(key: &str, fallback: i32) -> i32 {
        IptvStore::open(None).and_then(|store| store.get_int(key, fallback)).unwrap_or(fallback)
    }

    pub fn write(key: &str, value: i32) -> anyhow::Result<()> {
        IptvStore::open(None)?.set_int(key, value)
    }

    pub fn due_for_check(gap: chrono::Duration) -> bool {
        let last = match IptvStore::open(None).and_then(|store| store.get_text(LAST_CHECK_KEY, "")) {
            Ok(text) => text,
            Err(e) => {
                log::info!("update: settings unreadable: {e}");
                return true;
            }
        };
        let now = Utc::now();
        match DateTime::parse_from_rfc3339(&last) {
            Ok(last) => now - last.with_timezone(&Utc) >= gap || last > now + chrono::Duration::minutes(5),
            Err(_) => true,
        }
    }

    /// Written in .NET's round-trip ("O") format.
    pub fn note_checked(when: DateTime<Utc>) {
        let text =
            format!("{}.{:07}+00:00", when.format("%Y-%m-%dT%H:%M:%S"), when.timestamp_subsec_nanos() / 100);
        if let Err(e) = IptvStore::open(None).and_then(|store| store.set_text(LAST_CHECK_KEY, &text)) {
            log::info!("update: settings not written: {e}");
        }
    }
}

// --- page ---

#[derive(Default)]
pub struct UpdatesState {
    checking: bool,
    downloading: bool,
    progress: Arc<AtomicU32>,
    cancel: Option<Arc<AtomicBool>>,
    failure: Option<String>,
    /// The downloaded, verified installer: its path and SHA-256.
    ready: Option<(PathBuf, String)>,
    /// The two choices, once loaded.
    auto_check: Option<bool>,
    auto_install: Option<bool>,
    /// Results of work started before the page was re-entered are dropped.
    serial: u64,
}

fn notes_language() -> &'static str {
    match crate::i18n::language() {
        crate::i18n::TURKISH => "tr",
        crate::i18n::GERMAN => "de",
        _ => "en",
    }
}

impl SettingsView {
    pub(super) fn enter_updates(&mut self, cx: &mut Context<Self>) {
        if let Some(cancel) = self.updates.cancel.take() {
            cancel.store(true, Ordering::Relaxed);
        }
        let serial = self.updates.serial + 1;
        self.updates = UpdatesState { serial, ..Default::default() };
        self.work(
            cx,
            || (prefs::read(prefs::AUTO_CHECK_KEY, 1) != 0, prefs::read(prefs::AUTO_INSTALL_KEY, 0) != 0),
            move |view, (auto_check, auto_install), cx| {
                if view.updates.serial == serial {
                    view.updates.auto_check = Some(auto_check);
                    view.updates.auto_install = Some(auto_install);
                    cx.notify();
                }
            },
        );
    }

    pub(super) fn render_updates(&mut self, palette: &Palette, _: &mut Window, cx: &mut Context<Self>) -> Vec<AnyElement> {
        if store_managed() {
            let about = widgets::label(
                format!("Alptra TV {}", own_name()),
                t("This copy is from the Microsoft Store, which keeps it up to date."),
                palette,
            );
            return vec![widgets::group(None, None, vec![widgets::item(about, div()).into_any_element()], palette)];
        }
        let latest = latest();
        let state = &self.updates;
        let mut status = if state.checking {
            t("Checking...").to_owned()
        } else {
            match &latest {
                None => t("Not checked yet.").to_owned(),
                Some(outcome) => match (outcome.kind, &outcome.update) {
                    (Kind::UpToDate, _) => t("Alptra TV is up to date.").to_owned(),
                    (Kind::Available, Some(update)) => f("Version {0} is available.", &[&update.name]),
                    _ => t("The update could not be checked. Try again later.").to_owned(),
                },
            }
        };
        if let (Some(outcome), false) = (&latest, state.checking) {
            let at = short_date_time(&outcome.at.with_timezone(&chrono::Local));
            status = format!("{status}  ·  {}", f("Last checked {0}", &[&at]));
        }
        let can_check = !state.checking && !state.downloading && architecture().is_some();
        let check = widgets::accent_button("updates-check", t("Check for updates"), can_check, palette, cx, |view, _, cx| {
            view.check_for_updates(cx)
        });
        let mut out = vec![widgets::group(
            None,
            None,
            vec![widgets::item(widgets::label(format!("Alptra TV {}", own_name()), status, palette), check).into_any_element()],
            palette,
        )];
        if let Some(failure) = &self.updates.failure {
            out.push(widgets::note(failure.clone(), palette).into_any_element());
        }
        if let Some(outcome) = latest.filter(|outcome| outcome.kind == Kind::Available && outcome.update.is_some()) {
            let mut available = Vec::new();
            self.render_available(&outcome, palette, cx, &mut available);
            out.push(widgets::card(palette).pt(px(0.)).gap(px(6.)).children(available).into_any_element());
        }

        let mut rows = Vec::new();
        let auto_check = self.updates.auto_check;
        let toggle = widgets::toggle("updates-auto-check", auto_check.unwrap_or(true), auto_check.is_some(), palette, cx, |view, on, _, cx| {
            view.updates.auto_check = Some(on);
            view.write(move || prefs::write(prefs::AUTO_CHECK_KEY, on as i32), "update: the automatic check");
            cx.notify();
        });
        rows.push(
            widgets::item(
                widgets::label(
                    t("Check for updates automatically"),
                    t("Looks a little after the program starts, at most twice a day, and says so only when there is \
                       something new."),
                    palette,
                ),
                toggle,
            )
            .into_any_element(),
        );
        let installed = can_install_itself();
        let auto_install = self.updates.auto_install;
        let on = auto_install.unwrap_or(false) && installed;
        let toggle = widgets::toggle("updates-auto-install", on, installed && auto_install.is_some(), palette, cx, |view, on, _, cx| {
            view.updates.auto_install = Some(on);
            view.write(move || prefs::write(prefs::AUTO_INSTALL_KEY, on as i32), "update: the automatic install");
            cx.notify();
        });
        let about = if installed {
            t("The update is downloaded and checked in the background, and installed when you close the program.")
        } else {
            match Platform::OWN {
                Platform::Windows => t("Only for a copy installed with the setup; one unpacked from the zip is updated by hand."),
                Platform::Linux => t("Only for the AppImage in a folder you may write to; otherwise it is updated by hand."),
                Platform::MacOs => t(
                    "Only when Alptra TV is in a folder you may write to, such as Applications; otherwise it is \
                     updated by hand.",
                ),
            }
        };
        rows.push(widgets::item(widgets::label(t("Download and install updates automatically"), about, palette), toggle).into_any_element());
        out.push(widgets::group(Some(t("Automatic updates").into()), None, rows, palette));
        out
    }

    fn render_available(&mut self, outcome: &Outcome, palette: &Palette, cx: &mut Context<Self>, out: &mut Vec<AnyElement>) {
        let Some(update) = &outcome.update else { return };
        out.push(widgets::heading(f("What's new in {0}", &[&update.name]), palette).into_any_element());
        for release in &outcome.notes {
            let mut card = div().mb(px(6.)).flex().flex_col().gap(px(4.));
            if outcome.notes.len() > 1 {
                card = card.child(div().text_size(px(14.)).font_weight(FontWeight::SEMIBOLD).child(release.name.clone()));
            }
            for item in items(release.notes_in(notes_language())) {
                card = card.child(widgets::line(format!("•  {item}"), palette));
            }
            out.push(card.into_any_element());
        }

        let setup = outcome.files().and_then(|files| files.setup.clone());
        let Some(setup) = setup.filter(|_| can_install_itself()) else {
            let why = if can_install_itself() {
                t("There is no installer for this computer in this release. The download page has the files.")
            } else {
                match Platform::OWN {
                    Platform::Windows => t(
                        "This copy runs from a folder, so it cannot install an update itself. Download the new version \
                         and unpack it over this folder, or run the setup.",
                    ),
                    Platform::Linux => t(
                        "This copy does not run as an AppImage in a folder you may write to, so it cannot update \
                         itself. Download the new AppImage from the download page.",
                    ),
                    Platform::MacOs => t(
                        "Alptra TV is in a folder you may not write to, so it cannot update itself. Download the new \
                         disk image and drag Alptra TV to Applications.",
                    ),
                }
            };
            out.push(widgets::note(why, palette).into_any_element());
            out.push(
                widgets::hyperlink("updates-page", t("Open the download page"), palette, cx, |_, _, _| {
                    widgets::open_url(DOWNLOAD_PAGE)
                })
                .into_any_element(),
            );
            return;
        };

        if let Some((path, sha)) = self.updates.ready.clone() {
            out.push(
                widgets::note(t("The update is downloaded and checked. It installs when you close the program, or now:"), palette)
                    .into_any_element(),
            );
            out.push(
                div()
                    .flex()
                    .child(widgets::accent_button("updates-restart", t("Restart and install"), true, palette, cx, move |view, _, cx| {
                        let (path, sha) = (path.clone(), sha.clone());
                        view.tell_host(cx, move |app, cx| app.updates_install_now(path, sha, cx));
                    }))
                    .into_any_element(),
            );
            return;
        }

        if self.updates.downloading {
            let value = f32::from_bits(self.updates.progress.load(Ordering::Relaxed));
            out.push(div().my(px(8.)).child(widgets::progress_bar("updates-progress", Some(value), palette)).into_any_element());
            out.push(
                div()
                    .flex()
                    .child(widgets::button("updates-cancel", t("Cancel"), true, palette, cx, |view, _, _| {
                        if let Some(cancel) = &view.updates.cancel {
                            cancel.store(true, Ordering::Relaxed);
                        }
                    }))
                    .into_any_element(),
            );
            return;
        }

        out.push(
            div()
                .flex()
                .child(widgets::accent_button("updates-install", t("Download and install"), true, palette, cx, move |view, _, cx| {
                    view.download_update(setup.clone(), cx)
                }))
                .into_any_element(),
        );
    }

    fn check_for_updates(&mut self, cx: &mut Context<Self>) {
        self.updates.checking = true;
        self.updates.failure = None;
        let serial = self.updates.serial;
        self.work(
            cx,
            || check(false),
            move |view, _, cx| {
                if view.updates.serial == serial {
                    view.updates.checking = false;
                }
                cx.notify();
            },
        );
        cx.notify();
    }

    fn download_update(&mut self, setup: UpdateFile, cx: &mut Context<Self>) {
        let state = &mut self.updates;
        state.downloading = true;
        state.failure = None;
        state.progress.store(0f32.to_bits(), Ordering::Relaxed);
        let cancel = Arc::new(AtomicBool::new(false));
        state.cancel = Some(cancel.clone());
        let serial = state.serial;
        let progress = state.progress.clone();
        let stop = cancel.clone();
        let sha = setup.sha256.clone();
        self.work(
            cx,
            move || download(&setup, &progress, &stop),
            move |view, path, cx| {
                if view.updates.serial != serial {
                    return;
                }
                let cancelled = cancel.load(Ordering::Relaxed);
                view.updates.cancel = None;
                view.updates.downloading = false;
                match path {
                    Some(path) => {
                        schedule(path.clone(), sha.clone());
                        view.updates.ready = Some((path, sha));
                    }
                    None if !cancelled => {
                        view.updates.failure = Some(
                            t("The download failed or did not match what the release lists, and was deleted. Try again \
                               later.")
                            .to_owned(),
                        );
                    }
                    None => {}
                }
                cx.notify();
            },
        );
        self.follow_download(serial, cx);
        cx.notify();
    }

    /// Redraws the bar during the download; leaving the page, or the page closing, stops it.
    fn follow_download(&mut self, serial: u64, cx: &mut Context<Self>) {
        let Some(cancel) = self.updates.cancel.clone() else { return };
        cx.spawn(async move |this, cx| loop {
            cx.background_executor().timer(Duration::from_millis(150)).await;
            let running = this.update(cx, |view, cx| {
                if view.updates.serial != serial || !view.updates.downloading {
                    return false;
                }
                if view.group() != UPDATES_GROUP {
                    cancel.store(true, Ordering::Relaxed);
                    return false;
                }
                cx.notify();
                true
            });
            match running {
                Ok(true) => {}
                Ok(false) => break,
                Err(_) => {
                    cancel.store(true, Ordering::Relaxed);
                    break;
                }
            }
        })
        .detach();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SHA: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
    const COMMIT: &str = "0123456789abcdef0123456789abcdef01234567";

    fn manifest(extra: &str) -> String {
        format!(
            r#"{{"v":1,"platform":"windows","code":10513,"name":"1.5.13","commit":"{COMMIT}","date":"2026-01-02T03:04:05Z",
            "files":{{"x64":{{"setup":{{"file":"AlptraTV_1.5.13_x64_setup.exe","sha256":"{SHA}","size":100}},
            "zip":{{"file":"AlptraTV_1.5.13_x64.zip","sha256":"{SHA}","size":200}}}}}},
            "notes":{{"tr":"• Bir\n• İki","en":"• One\n- Two"{extra}}}}}"#
        )
    }

    fn package_manifest(platform: &str, architecture: &str, file: &str) -> String {
        format!(
            r#"{{"v":1,"platform":"{platform}","code":20001,"name":"2.0.1","commit":"{COMMIT}","date":"2026-01-02T03:04:05Z",
            "files":{{"{architecture}":{{"package":{{"file":"{file}","sha256":"{SHA}","size":300}}}}}},
            "notes":{{"tr":"• Bir","en":"• One"}}}}"#
        )
    }

    #[test]
    fn updates_linux_and_macos_manifests() {
        assert_eq!(Platform::Windows.manifest(), "release.json");
        assert_eq!(Platform::Linux.manifest(), "release-linux.json");
        assert_eq!(Platform::MacOs.manifest(), "release-macos.json");

        let linux = package_manifest("linux", "x64", "AlptraTV_2.0.1_x86_64.AppImage");
        let info = parse_manifest(&linux, "v2.0.1", Platform::Linux).expect("a valid Linux manifest");
        let package = info.files["x64"].setup.as_ref().unwrap();
        assert_eq!(package.url, "https://github.com/xacnio/alptra-tv-desktop/releases/download/v2.0.1/AlptraTV_2.0.1_x86_64.AppImage");
        assert!(info.files["x64"].zip.is_none());
        assert!(parse_manifest(&linux, "v2.0.1", Platform::Windows).is_none(), "another platform");
        assert!(parse_manifest(&linux, "v2.0.1", Platform::MacOs).is_none(), "another platform");
        let renamed = package_manifest("linux", "x64", "AlptraTV_2.0.1_x64.AppImage");
        assert!(parse_manifest(&renamed, "v2.0.1", Platform::Linux).is_none(), "file name");

        let mac = package_manifest("macos", "universal", "AlptraTV_2.0.1_universal.dmg");
        let info = parse_manifest(&mac, "v2.0.1", Platform::MacOs).expect("a valid macOS manifest");
        assert_eq!(info.files["universal"].setup.as_ref().unwrap().size, 300);
        let mac_x64 = package_manifest("macos", "x64", "AlptraTV_2.0.1_universal.dmg");
        assert!(parse_manifest(&mac_x64, "v2.0.1", Platform::MacOs).is_none(), "no universal entry");

        let release = GitRelease {
            tag: "v2.0.1".into(),
            assets: vec![GitAsset { name: "AlptraTV_2.0.1_universal.dmg".into(), size: 300, digest: None }],
        };
        assert!(cross_check(&info, &release));
    }

    #[test]
    fn updates_package_check_takes_the_platform_kind() {
        let folder = std::env::temp_dir().join(format!("alptra-update-kind-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let body = b"image";
        let sha = format!("{:x}", Sha256::digest(body));
        let image = folder.join("a.dmg");
        std::fs::write(&image, body).unwrap();
        assert_eq!(check_installer(&image.to_string_lossy(), &sha, &folder, "exe"), InstallerCheck::Elsewhere);
        assert_eq!(check_installer(&image.to_string_lossy(), &sha, &folder, "dmg"), InstallerCheck::Ready(std::path::absolute(&image).unwrap()));
        let _ = std::fs::remove_dir_all(&folder);
    }

    #[test]
    fn updates_tags_and_codes() {
        assert_eq!(code_of_tag("v1.5.13"), Some(10513));
        assert_eq!(code_of_tag("v2.0.0"), Some(20000));
        assert_eq!(code_of_tag("1.5.13"), None);
        assert_eq!(code_of_tag("v1.05.1"), None);
        assert_eq!(code_of_tag("v1.100.1"), None);
        assert_eq!(code_of_tag("v1.5"), None);
        assert_eq!(code_of_tag("v1.5.1-beta"), None);
        assert_eq!(file_name("1.5.13", "arm64", false), "AlptraTV_1.5.13_arm64.zip");
    }

    #[test]
    fn updates_addresses_are_github_only() {
        assert!(url_allowed(&asset_url("1.5.13", "AlptraTV_1.5.13_x64_setup.exe")));
        assert!(!url_allowed("http://github.com/a"));
        assert!(!url_allowed("https://github.com:8443/a"));
        assert!(!url_allowed("https://user@github.com/a"));
        assert!(!url_allowed("https://github.com/a#b"));
        assert!(!url_allowed("https://example.com/a"));
        let host = |url: &str| download_host_allowed(&Url::parse(url).unwrap());
        assert!(host("https://objects.githubusercontent.com/x"));
        assert!(host("https://release-assets.githubusercontent.com/x"));
        assert!(!host("http://objects.githubusercontent.com/x"));
        assert!(!host("https://evil.githubusercontent.com/x"));
    }

    #[test]
    fn updates_manifest_is_read_strictly() {
        let info = parse_manifest(&manifest(""), "v1.5.13", Platform::Windows).expect("a valid manifest");
        assert_eq!(info.code, 10513);
        let setup = info.files["x64"].setup.as_ref().unwrap();
        assert_eq!(setup.url, "https://github.com/xacnio/alptra-tv-desktop/releases/download/v1.5.13/AlptraTV_1.5.13_x64_setup.exe");
        assert_eq!(setup.size, 100);
        assert!(parse_manifest(&manifest(""), "v1.5.12", Platform::Windows).is_none(), "another tag");
        assert!(parse_manifest(&manifest(r#","de":"x","de":"y""#), "v1.5.13", Platform::Windows).is_none(), "a key twice");
        assert!(parse_manifest(&manifest(r#","fr":"x""#), "v1.5.13", Platform::Windows).is_none(), "an unknown field");
        assert!(parse_manifest(&manifest("").replace(SHA, &SHA.to_uppercase()), "v1.5.13", Platform::Windows).is_none(), "upper-case hash");
        assert!(parse_manifest(&manifest("").replace("_x64.zip", "_x64.7z"), "v1.5.13", Platform::Windows).is_none(), "file name");
        assert!(parse_manifest(&manifest("").replace("\"size\":100", "\"size\":100.5"), "v1.5.13", Platform::Windows).is_none());
        assert!(parse_manifest(&manifest("").replace("\"size\":100", "\"size\":100.0"), "v1.5.13", Platform::Windows).is_some());
        assert!(parse_manifest(&manifest("").replace("03:04:05Z", "03:04:05"), "v1.5.13", Platform::Windows).is_none(), "no zone");
    }

    #[test]
    fn updates_twins_and_depth_are_found() {
        assert_eq!(nesting_without_twins(r#"{"a":{"b":[1,{"c":2}]}}"#), Some(4));
        assert_eq!(nesting_without_twins(r#"{"a":1,"b":{"a":2}}"#), Some(2));
        assert_eq!(nesting_without_twins(r#"{"a":1,"a":2}"#), None);
        assert_eq!(nesting_without_twins(r#"{"a":"x\"y:","b":"{"}"#), Some(1));
    }

    #[test]
    fn updates_releases_list_and_candidates() {
        let text = r#"[
            {"tag_name":"v1.5.13","draft":false,"prerelease":false,"assets":[
                {"name":"release.json","size":900,"state":"uploaded"},
                {"name":"AlptraTV_1.5.13_x64_setup.exe","size":100,"digest":"sha256:0123"},
                {"name":"half","size":5,"state":"starter"}]},
            {"tag_name":"v1.5.14","draft":true,"prerelease":false,"assets":[]},
            {"tag_name":"v1.5.12","prerelease":false,"assets":[]},
            {"tag_name":"v1.5.11","draft":false,"prerelease":false,"assets":[{"name":"release.json","size":900}]},
            {"tag_name":"v1.5.13","draft":false,"prerelease":false,"assets":[{"name":"release.json","size":900}]}
        ]"#;
        let releases = parse_releases(text).unwrap();
        assert_eq!(releases.iter().map(|r| r.tag.as_str()).collect::<Vec<_>>(), ["v1.5.13", "v1.5.11", "v1.5.13"]);
        assert_eq!(releases[0].assets.len(), 2);
        let chosen = candidates(&releases, 10510, "release.json");
        assert_eq!(chosen.iter().map(|(_, code)| *code).collect::<Vec<_>>(), [10513, 10511]);
        assert_eq!(chosen[0].0.assets.len(), 2, "the first of a version is kept");
        assert!(parse_releases("{}").is_none());
    }

    #[test]
    fn updates_cross_check_against_assets() {
        let info = parse_manifest(&manifest(""), "v1.5.13", Platform::Windows).unwrap();
        let asset = |name: &str, size: i64, digest: Option<&str>| GitAsset {
            name: name.into(),
            size,
            digest: digest.map(str::to_owned),
        };
        let mut release = GitRelease {
            tag: "v1.5.13".into(),
            assets: vec![
                asset("AlptraTV_1.5.13_x64_setup.exe", 100, Some(&format!("SHA256:{SHA}"))),
                asset("AlptraTV_1.5.13_x64.zip", 200, Some("md5:whatever")),
            ],
        };
        assert!(cross_check(&info, &release));
        release.assets[1].size = 201;
        assert!(!cross_check(&info, &release));
        release.assets[1].size = 200;
        release.assets[0].digest = Some(format!("sha256:{}", "f".repeat(64)));
        assert!(!cross_check(&info, &release));
    }

    #[test]
    fn updates_offer_and_notes() {
        let info = parse_manifest(&manifest(""), "v1.5.13", Platform::Windows).unwrap();
        let mut older = info.clone();
        older.code = 10512;
        older.name = "1.5.12".into();
        let (offered, notes) = offer(vec![older.clone(), info.clone(), info.clone()], 10511);
        assert_eq!(offered.unwrap().code, 10513);
        assert_eq!(notes.iter().map(|n| n.code).collect::<Vec<_>>(), [10513, 10512]);
        assert_eq!(notes[0].notes_in("de"), "• One\n- Two");
        assert_eq!(items(notes[0].notes_in("tr")), ["Bir", "İki"]);
        assert_eq!(items("- a\n\n-\n  •b  \nc"), ["a", "b", "c"]);
        assert!(offer(vec![info], 10513).0.is_none());
    }

    #[test]
    fn updates_notes_rules() {
        assert!(notes_valid("a\nb"));
        assert!(!notes_valid("  \n "));
        assert!(!notes_valid("a\tb"));
        assert!(!notes_valid(&"x".repeat(MAX_NOTES + 1)));
        assert!(date_shaped("2026-01-02T03:04:05.123+03:00"));
        assert!(!date_shaped("2026-01-02 03:04:05Z"));
    }

    #[test]
    fn updates_own_version() {
        assert_eq!(own_name().split('.').count(), 3);
        assert_eq!(Some(own_code()), code_of_name(own_name()));
    }

    #[test]
    fn updates_installer_helper_checks_the_file() {
        let folder = std::env::temp_dir().join(format!("alptra-update-test-{}", std::process::id()));
        let downloads = folder.join("updates");
        std::fs::create_dir_all(&downloads).unwrap();
        let body = b"installer";
        let sha = format!("{:x}", Sha256::digest(body));

        let good = downloads.join("setup.exe");
        std::fs::write(&good, body).unwrap();
        let checked = check_installer(&good.to_string_lossy(), &sha.to_uppercase(), &downloads, "exe");
        assert_eq!(checked, InstallerCheck::Ready(std::path::absolute(&good).unwrap()));

        // Outside the downloads folder, or not an .exe: never run, never deleted.
        let outside = folder.join("setup.exe");
        std::fs::write(&outside, body).unwrap();
        assert_eq!(check_installer(&outside.to_string_lossy(), &sha, &downloads, "exe"), InstallerCheck::Elsewhere);
        assert!(outside.is_file());
        let script = downloads.join("setup.cmd");
        std::fs::write(&script, body).unwrap();
        assert_eq!(check_installer(&script.to_string_lossy(), &sha, &downloads, "exe"), InstallerCheck::Elsewhere);
        let sideways = format!(r"{}\..\setup.exe", downloads.display());
        assert_eq!(check_installer(&sideways, &sha, &downloads, "exe"), InstallerCheck::Elsewhere);

        // Changed after it was verified: deleted.
        std::fs::write(&good, b"other").unwrap();
        assert_eq!(check_installer(&good.to_string_lossy(), &sha, &downloads, "exe"), InstallerCheck::Changed);
        assert!(!good.exists());
        let _ = std::fs::remove_dir_all(&folder);
    }

    #[test]
    fn updates_helper_command_line() {
        let path = std::path::Path::new(r"C:\data\updates\a.exe");
        let args = helper_arguments(42, path, SHA);
        assert_eq!(args, ["--after-pid", "42", "--install-update", r"C:\data\updates\a.exe", "--update-sha256", SHA]);
        let parsed = crate::args::Args::new(std::iter::once("app.exe".to_owned()).chain(args).collect());
        assert_eq!(parsed.value("--install-update"), Some(r"C:\data\updates\a.exe"));
        assert_eq!(parsed.int("--after-pid"), Some(42));
    }
}
