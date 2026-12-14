//! The server's and the client's stored state (sections 4, 6 and 9): ids, paired
//! devices, settings and the channel lists, each in one sealed JSON file.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use anyhow::Result;
use base64::Engine;
use serde_json::{Map, Value};

use super::share_backend::cut_utf16;
use super::share_frames::{json, JsonObject};
use super::share_networks::ShareNetworkSettings;
use super::share_protocol::{self, MAX_CHANNELS};
use super::{lock, Log};

/// The application's files, in the data folder.
pub fn share_folder() -> PathBuf {
    crate::data_folder::root().join("share")
}

pub fn server_store_file() -> PathBuf {
    share_folder().join("server.dat")
}

pub fn client_store_file() -> PathBuf {
    share_folder().join("client.dat")
}

pub fn certificate_file() -> PathBuf {
    share_folder().join("server.cer")
}

type Transform = Arc<dyn Fn(&[u8]) -> Result<Vec<u8>> + Send + Sync>;

/// How a store's file is sealed on disk: the application uses DPAPI (current
/// user); the tests use nothing. Tokens live in these files.
#[derive(Clone)]
pub struct ShareSealing {
    pub seal: Transform,
    pub open: Transform,
}

impl ShareSealing {
    pub fn none() -> Self {
        Self { seal: Arc::new(|b| Ok(b.to_vec())), open: Arc::new(|b| Ok(b.to_vec())) }
    }

    /// Sealed for the current user (DPAPI on Windows), with the application's fixed entropy.
    #[cfg(windows)]
    pub fn user() -> Self {
        Self { seal: Arc::new(|b| dpapi::protect(b, ENTROPY)), open: Arc::new(|b| dpapi::unprotect(b, ENTROPY)) }
    }

    /// Sealed for the current user, under a key only they can read.
    #[cfg(unix)]
    pub fn user() -> Self {
        use crate::user_seal::{protect, unprotect};
        Self { seal: Arc::new(|b| protect(b, ENTROPY)), open: Arc::new(|b| unprotect(b, ENTROPY)) }
    }
}

const ENTROPY: &[u8] = b"Alptra TV tuner sharing v1";

#[cfg(windows)]
mod dpapi {
    use anyhow::{anyhow, Result};
    use windows::Win32::Foundation::{LocalFree, HLOCAL};
    use windows::Win32::Security::Cryptography::{
        CryptProtectData, CryptUnprotectData, CRYPTPROTECT_UI_FORBIDDEN, CRYPT_INTEGER_BLOB,
    };

    fn blob(bytes: &[u8]) -> CRYPT_INTEGER_BLOB {
        CRYPT_INTEGER_BLOB { cbData: bytes.len() as u32, pbData: bytes.as_ptr() as *mut u8 }
    }

    fn take(out: CRYPT_INTEGER_BLOB) -> Vec<u8> {
        unsafe {
            let bytes = std::slice::from_raw_parts(out.pbData, out.cbData as usize).to_vec();
            let _ = LocalFree(Some(HLOCAL(out.pbData as _)));
            bytes
        }
    }

    pub fn protect(plain: &[u8], entropy: &[u8]) -> Result<Vec<u8>> {
        let mut out = CRYPT_INTEGER_BLOB::default();
        let entropy = blob(entropy);
        unsafe {
            CryptProtectData(&blob(plain), None, Some(&entropy), None, None, CRYPTPROTECT_UI_FORBIDDEN, &mut out)
                .map_err(|e| anyhow!("DPAPI could not seal: {e}"))?;
        }
        Ok(take(out))
    }

    pub fn unprotect(sealed: &[u8], entropy: &[u8]) -> Result<Vec<u8>> {
        let mut out = CRYPT_INTEGER_BLOB::default();
        let entropy = blob(entropy);
        unsafe {
            CryptUnprotectData(&blob(sealed), None, Some(&entropy), None, None, CRYPTPROTECT_UI_FORBIDDEN, &mut out)
                .map_err(|e| anyhow!("DPAPI could not open: {e}"))?;
        }
        Ok(take(out))
    }
}

mod store_file {
    use super::*;

    /// The file's object; empty when there is none. An unreadable file is moved
    /// aside (`.unreadable`) so the empty state written next never replaces it.
    pub fn read(path: &Path, sealing: &ShareSealing, log: &Log) -> JsonObject {
        if !path.exists() {
            return JsonObject::new();
        }
        let result = fs::read(path)
            .map_err(anyhow::Error::from)
            .and_then(|bytes| (sealing.open)(&bytes))
            .and_then(|plain| Ok(serde_json::from_slice::<Value>(&plain)?));
        let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        match result {
            Ok(Value::Object(root)) => root,
            other => {
                let why = match other {
                    Err(e) => e.to_string(),
                    Ok(_) => "not an object".into(),
                };
                let aside = PathBuf::from(format!("{}.unreadable", path.display()));
                let moved = fs::rename(path, &aside).is_ok();
                log(&format!(
                    "share: {name} unreadable ({why}); starting empty{}",
                    if moved { ", the old file kept beside it" } else { "" }
                ));
                JsonObject::new()
            }
        }
    }

    pub fn write(path: &Path, root: &JsonObject, sealing: &ShareSealing) -> Result<()> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let sealed = (sealing.seal)(&serde_json::to_vec(root)?)?;
        let temporary = PathBuf::from(format!("{}.tmp", path.display()));
        fs::write(&temporary, sealed)?;
        fs::rename(&temporary, path)?;
        Ok(())
    }

    /// A value that is there and not JSON null.
    pub fn present<'a>(node: &'a JsonObject, name: &str) -> Option<&'a Value> {
        node.get(name).filter(|v| !v.is_null())
    }

    pub fn text(node: &Value, name: &str) -> String {
        match node.get(name) {
            Some(Value::String(s)) => s.clone(),
            _ => String::new(),
        }
    }

    pub fn number(node: &Value, name: &str) -> i64 {
        node.get(name).and_then(Value::as_i64).unwrap_or(0)
    }

    pub fn flag(node: &Value, name: &str) -> bool {
        matches!(node.get(name), Some(Value::Bool(true)))
    }

    /// A whole number in range, or None where it is missing or not one.
    pub fn optional_number(node: &Value, name: &str, min: i64, max: i64) -> Option<i32> {
        node.get(name).and_then(Value::as_i64).filter(|n| (min..=max).contains(n)).map(|n| n as i32)
    }
}

/// What closing the window does while this PC shares its receiver.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShareCloseAction {
    Ask = 0,
    KeepInBackground = 1,
    Quit = 2,
}

/// A client the server has paired: never its token, only SHA-256 of it. Times in Unix seconds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PairedClient {
    pub id: String,
    pub name: String,
    pub token_hash: Vec<u8>,
    pub paired_at: i64,
    pub last_seen: i64,
    pub allow_outside: bool,
}

/// Unix seconds a date can hold: 0001 to 9999.
const FIRST_SECOND: i64 = -62_135_596_800;
const LAST_SECOND: i64 = 253_402_300_799;

fn now_seconds() -> i64 {
    chrono::Utc::now().timestamp()
}

struct ServerState {
    sharing_on: bool,
    close_action: ShareCloseAction,
    networks: ShareNetworkSettings,
    max_viewers: i32,
    clients: Vec<PairedClient>,
}

/// The server's side: its id, whether sharing is on, the
/// close action, the networks it shares on, and the paired clients.
pub struct ShareServerStore {
    path: PathBuf,
    sealing: ShareSealing,
    log: Log,
    server_id: String,
    state: Mutex<ServerState>,
    save_lock: Mutex<()>,
}

impl ShareServerStore {
    pub fn new(path: impl Into<PathBuf>, sealing: ShareSealing, log: Option<Log>) -> Self {
        let path = path.into();
        let log = log.unwrap_or_else(super::no_log);
        let root = store_file::read(&path, &sealing, &log);
        let node = Value::Object(root.clone());
        let mut server_id = store_file::text(&node, "id");
        if !share_protocol::is_server_id(&server_id) {
            server_id = share_protocol::new_id();
        }
        let sharing_on = store_file::flag(&node, "on");
        let close = store_file::number(&node, "close_action");
        // The legacy "server mode" switch maps to Keep in background.
        let close_action = if (0..=2).contains(&close) && store_file::present(&root, "close_action").is_some() {
            [ShareCloseAction::Ask, ShareCloseAction::KeepInBackground, ShareCloseAction::Quit][close as usize]
        } else if store_file::flag(&node, "server_mode") {
            ShareCloseAction::KeepInBackground
        } else {
            ShareCloseAction::Ask
        };

        let mut clients = Vec::new();
        if let Some(Value::Array(list)) = root.get("clients") {
            for entry in list {
                let id = store_file::text(entry, "id");
                let hash = store_file::text(entry, "hash");
                if !share_protocol::is_id(&id) || hash.is_empty() {
                    continue;
                }
                let Ok(token_hash) = base64::engine::general_purpose::STANDARD.decode(hash.as_bytes()) else { continue };
                let paired_at = store_file::number(entry, "paired");
                let last_seen = store_file::number(entry, "seen");
                if ![paired_at, last_seen].iter().all(|t| (FIRST_SECOND..=LAST_SECOND).contains(t)) {
                    continue;
                }
                clients.push(PairedClient {
                    id,
                    name: share_protocol::clean_name(&store_file::text(entry, "name")),
                    token_hash,
                    paired_at,
                    last_seen,
                    allow_outside: store_file::flag(entry, "outside"),
                });
            }
        }

        // Network selection: an on/off per adapter (by id and prefix), and the internet.
        let mut adapters = BTreeMap::new();
        if let Some(Value::Object(chosen)) = root.get("adapters") {
            for (key, value) in chosen {
                let length = key.encode_utf16().count();
                if let (1..=200, Value::Bool(on)) = (length, value) {
                    adapters.insert(key.clone(), *on);
                }
            }
        }

        // The legacy three-way choice (local, also public, overlay network) still gives the defaults it meant
        // for adapters never chosen.
        let migrated = store_file::present(&root, "legacy_local").is_some();
        let networks = ShareNetworkSettings {
            adapters,
            internet: store_file::flag(&node, "net_internet"),
            legacy_local: if migrated {
                store_file::flag(&node, "legacy_local")
            } else {
                store_file::present(&root, "net_local").is_none() || store_file::flag(&node, "net_local")
            },
            legacy_public: store_file::flag(&node, if migrated { "legacy_public" } else { "net_public" }),
            // Legacy key of the overlay-network switch, read once to migrate it.
            legacy_overlay: store_file::flag(&node, if migrated { "legacy_overlay" } else { "net_tailscale" }),
        };
        let viewers = store_file::number(&node, "max_viewers");
        let max_viewers = if (1..=9).contains(&viewers) { viewers as i32 } else { 4 };

        let store = Self {
            path,
            sealing,
            log,
            server_id,
            state: Mutex::new(ServerState { sharing_on, close_action, networks, max_viewers, clients }),
            save_lock: Mutex::new(()),
        };
        store.save();
        store
    }

    pub fn server_id(&self) -> &str {
        &self.server_id
    }

    /// The "Share on" network selection.
    pub fn networks(&self) -> ShareNetworkSettings {
        lock(&self.state).networks.clone()
    }

    /// Clients watching at once (1-9, 4 by default); a further watch is busy.
    pub fn max_viewers(&self) -> i32 {
        lock(&self.state).max_viewers
    }

    pub fn sharing_on(&self) -> bool {
        lock(&self.state).sharing_on
    }

    /// What closing the window does while sharing (ask, the tray, or quit).
    pub fn close_action(&self) -> ShareCloseAction {
        lock(&self.state).close_action
    }

    pub fn clients(&self) -> Vec<PairedClient> {
        lock(&self.state).clients.clone()
    }

    pub fn set_networks(&self, networks: ShareNetworkSettings) {
        lock(&self.state).networks = networks;
        self.save();
    }

    pub fn set_max_viewers(&self, viewers: i32) {
        lock(&self.state).max_viewers = viewers.clamp(1, 9);
        self.save();
    }

    /// "May connect from outside (internet)": only such devices are taken from an internet peer.
    pub fn set_allow_outside(&self, client_id: &str, allow: bool) {
        {
            let mut state = lock(&self.state);
            let Some(client) = state.clients.iter_mut().find(|c| c.id == client_id) else { return };
            client.allow_outside = allow;
        }
        self.save();
    }

    pub fn set_sharing(&self, on: bool) {
        lock(&self.state).sharing_on = on;
        self.save();
    }

    pub fn set_close_action(&self, action: ShareCloseAction) {
        lock(&self.state).close_action = action;
        self.save();
    }

    pub fn find(&self, client_id: &str) -> Option<PairedClient> {
        lock(&self.state).clients.iter().find(|c| c.id == client_id).cloned()
    }

    pub fn add(&self, client_id: &str, name: &str, token: &str) {
        {
            let mut state = lock(&self.state);
            state.clients.retain(|c| c.id != client_id);
            let now = now_seconds();
            state.clients.push(PairedClient {
                id: client_id.into(),
                name: share_protocol::clean_name(name),
                token_hash: share_protocol::token_hash(token),
                paired_at: now,
                last_seen: now,
                allow_outside: false,
            });
        }
        self.save();
    }

    pub fn remove(&self, client_id: &str) -> bool {
        let removed = {
            let mut state = lock(&self.state);
            let before = state.clients.len();
            state.clients.retain(|c| c.id != client_id);
            state.clients.len() != before
        };
        if removed {
            self.save();
        }
        removed
    }

    pub fn seen(&self, client_id: &str) {
        {
            let mut state = lock(&self.state);
            let Some(client) = state.clients.iter_mut().find(|c| c.id == client_id) else { return };
            client.last_seen = now_seconds();
        }
        self.save();
    }

    /// One save at a time, the snapshot and its write together: two saves at once
    /// could otherwise write the older snapshot last and bring a removed device back.
    fn save(&self) {
        let _saving = lock(&self.save_lock);
        let root = {
            let state = lock(&self.state);
            let clients: Vec<Value> = state
                .clients
                .iter()
                .map(|c| {
                    Value::Object(json! {
                        "id" => c.id.as_str(),
                        "name" => c.name.as_str(),
                        "hash" => base64::engine::general_purpose::STANDARD.encode(&c.token_hash),
                        "paired" => c.paired_at,
                        "seen" => c.last_seen,
                        "outside" => c.allow_outside,
                    })
                })
                .collect();
            let adapters: Map<String, Value> =
                state.networks.adapters.iter().map(|(k, v)| (k.clone(), Value::Bool(*v))).collect();
            json! {
                "v" => 1,
                "id" => self.server_id.as_str(),
                "on" => state.sharing_on,
                "close_action" => state.close_action as i32,
                "adapters" => adapters,
                "net_internet" => state.networks.internet,
                "legacy_local" => state.networks.legacy_local,
                "legacy_public" => state.networks.legacy_public,
                "legacy_overlay" => state.networks.legacy_overlay,
                "max_viewers" => state.max_viewers,
                "clients" => clients,
            }
        };
        if let Err(e) = store_file::write(&self.path, &root, &self.sealing) {
            (self.log)(&format!("share: the server settings could not be saved: {e}"));
        }
    }
}

/// A server this client has paired with; the fingerprint is pinned. Off: never asked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PairedServer {
    pub id: String,
    pub name: String,
    pub fingerprint: String,
    pub token: String,
    pub host: String,
    pub port: u16,
    pub enabled: bool,
    pub typed: Vec<String>,
}

impl PairedServer {
    pub fn new(id: &str, name: &str, fingerprint: &str, token: &str, host: &str, port: u16) -> Self {
        Self {
            id: id.into(),
            name: name.into(),
            fingerprint: fingerprint.into(),
            token: token.into(),
            host: host.into(),
            port,
            enabled: true,
            typed: Vec::new(),
        }
    }

    /// Where to reach it, in order: the LAN address discovery found
    /// last, then the addresses typed in ("host:port", or a name a VPN's own name service gives).
    pub fn endpoints(&self) -> Vec<(String, u16)> {
        let mut all = vec![(self.host.clone(), self.port)];
        for typed in &self.typed {
            if let Some(endpoint) = share_protocol::try_endpoint(typed) {
                if !all.contains(&endpoint) {
                    all.push(endpoint);
                }
            }
        }
        all
    }
}

/// One channel of a server's list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShareChannel {
    pub key: String,
    pub number: i32,
    pub name: String,
    pub radio: bool,
    pub scrambled: bool,
    pub carrier: String,
    pub logo: String,
    /// Tenths of a degree, east positive; with `sid` it names the service the same way on every device.
    pub orbital: Option<i32>,
    pub sid: Option<i32>,
}

impl ShareChannel {
    pub fn new(key: &str, number: i32, name: &str, radio: bool, scrambled: bool, carrier: &str, logo: &str) -> Self {
        Self {
            key: key.into(),
            number,
            name: name.into(),
            radio,
            scrambled,
            carrier: carrier.into(),
            logo: logo.into(),
            orbital: None,
            sid: None,
        }
    }

    pub fn to_json(&self) -> JsonObject {
        let mut entry = json! {
            "key" => self.key.as_str(),
            "number" => self.number,
            "name" => self.name.as_str(),
            "radio" => self.radio,
            "scrambled" => self.scrambled,
            "carrier" => self.carrier.as_str(),
            "logo" => self.logo.as_str(),
        };
        if let Some(orbital) = self.orbital {
            entry.insert("orbital".into(), Value::from(orbital));
        }
        if let Some(sid) = self.sid {
            entry.insert("sid".into(), Value::from(sid));
        }
        entry
    }

    /// A logo from a server's list: an absolute http or https URL of sane length, or
    /// nothing. A malicious server must not hand the client file:, UNC or other schemes.
    pub fn web_logo(logo: &str) -> String {
        let length = logo.encode_utf16().count();
        let ok = (1..=2048).contains(&length)
            && url::Url::parse(logo).is_ok_and(|u| matches!(u.scheme(), "http" | "https") && u.host().is_some());
        if ok {
            logo.into()
        } else {
            String::new()
        }
    }

    pub fn from_json(node: &Value) -> Option<Self> {
        let key = store_file::text(node, "key");
        if !(1..=200).contains(&key.encode_utf16().count()) {
            return None;
        }
        Some(Self {
            key,
            number: store_file::number(node, "number").clamp(0, 1_000_000) as i32,
            name: share_protocol::clean_name(&store_file::text(node, "name")),
            radio: store_file::flag(node, "radio"),
            scrambled: store_file::flag(node, "scrambled"),
            carrier: cut_utf16(&store_file::text(node, "carrier"), 64),
            logo: Self::web_logo(&store_file::text(node, "logo")),
            orbital: store_file::optional_number(node, "orbital", -1800, 1800),
            sid: store_file::optional_number(node, "sid", 0, 65535),
        })
    }
}

/// A list of channels from JSON: the entries that are channels, at most [`MAX_CHANNELS`].
pub(crate) fn channels_from_json(entries: &[Value]) -> Vec<ShareChannel> {
    entries.iter().filter_map(ShareChannel::from_json).take(MAX_CHANNELS).collect()
}

type ChannelList = (String, Arc<Vec<ShareChannel>>);

struct ClientState {
    servers: Vec<PairedServer>,
    favourites: HashMap<String, BTreeSet<String>>,
    lists: HashMap<String, ChannelList>,
}

/// The client's side: its id, paired servers (id, name, fingerprint, token) in the user's order and
/// each on or off, and per server its last channel list and favourites, kept apart from the local satellite lists.
pub struct ShareClientStore {
    path: PathBuf,
    sealing: ShareSealing,
    log: Log,
    client_id: String,
    state: Mutex<ClientState>,
    save_lock: Mutex<()>,
}

impl ShareClientStore {
    pub fn new(path: impl Into<PathBuf>, sealing: ShareSealing, log: Option<Log>) -> Self {
        let path = path.into();
        let log = log.unwrap_or_else(super::no_log);
        let root = store_file::read(&path, &sealing, &log);
        let node = Value::Object(root.clone());
        let mut client_id = store_file::text(&node, "id");
        if !share_protocol::is_id(&client_id) {
            client_id = share_protocol::new_id();
        }

        let mut servers = Vec::new();
        if let Some(Value::Array(list)) = root.get("servers") {
            for entry in list {
                let id = store_file::text(entry, "id");
                let fp = store_file::text(entry, "fp");
                let token = store_file::text(entry, "token");
                if !share_protocol::is_server_id(&id) || fp.encode_utf16().count() != 64 || token.is_empty() {
                    continue;
                }
                let enabled = !matches!(entry.get("enabled"), Some(Value::Bool(false)));
                let typed = match entry.get("typed") {
                    Some(Value::Array(typed)) => {
                        typed.iter().filter_map(|t| t.as_str().map(String::from)).take(8).collect()
                    }
                    _ => Vec::new(),
                };
                servers.push(PairedServer {
                    id,
                    name: share_protocol::clean_name(&store_file::text(entry, "name")),
                    fingerprint: fp,
                    token,
                    host: store_file::text(entry, "host"),
                    port: u16::try_from(store_file::number(entry, "port")).unwrap_or(0),
                    enabled,
                    typed,
                });
            }
        }

        let mut favourites = HashMap::new();
        if let Some(Value::Object(held)) = root.get("favourites") {
            for (server, keys) in held {
                if let Value::Array(keys) = keys {
                    favourites.insert(server.clone(), keys.iter().filter_map(|k| k.as_str().map(String::from)).collect());
                }
            }
        }

        let mut lists = HashMap::new();
        if let Some(Value::Object(held)) = root.get("lists") {
            for (server, list) in held {
                let Some(Value::Array(entries)) = list.get("list") else { continue };
                lists.insert(server.clone(), (store_file::text(list, "version"), Arc::new(channels_from_json(entries))));
            }
        }

        let store = Self {
            path,
            sealing,
            log,
            client_id,
            state: Mutex::new(ClientState { servers, favourites, lists }),
            save_lock: Mutex::new(()),
        };
        store.save();
        store
    }

    pub fn client_id(&self) -> &str {
        &self.client_id
    }

    /// The paired servers in the user's order.
    pub fn servers(&self) -> Vec<PairedServer> {
        lock(&self.state).servers.clone()
    }

    pub fn find(&self, server_id: &str) -> Option<PairedServer> {
        lock(&self.state).servers.iter().find(|s| s.id == server_id).cloned()
    }

    /// The servers that are on, in order: the ones asked.
    pub fn enabled(&self) -> Vec<PairedServer> {
        lock(&self.state).servers.iter().filter(|s| s.enabled).cloned().collect()
    }

    pub fn set_enabled(&self, server_id: &str, on: bool) {
        {
            let mut state = lock(&self.state);
            let Some(server) = state.servers.iter_mut().find(|s| s.id == server_id) else { return };
            server.enabled = on;
        }
        self.save();
    }

    /// Moves a server up (-1) or down (+1) the order.
    pub fn move_by(&self, server_id: &str, by: i32) {
        {
            let mut state = lock(&self.state);
            let Some(at) = state.servers.iter().position(|s| s.id == server_id) else { return };
            let to = at as i64 + by as i64;
            if to < 0 || to >= state.servers.len() as i64 {
                return;
            }
            state.servers.swap(at, to as usize);
        }
        self.save();
    }

    pub fn add(&self, server: PairedServer) {
        {
            let mut state = lock(&self.state);
            // Paired again: its place and its on/off stay; a new one goes last, on.
            match state.servers.iter_mut().find(|s| s.id == server.id) {
                Some(held) => {
                    let enabled = held.enabled;
                    *held = PairedServer { enabled, ..server };
                }
                None => state.servers.push(server),
            }
        }
        self.save();
    }

    /// An address typed in for the server ("host:port"), kept after the LAN one.
    pub fn add_typed_address(&self, server_id: &str, host: &str, port: u16) {
        let entry = if host.contains(':') { format!("[{host}]:{port}") } else { format!("{host}:{port}") };
        {
            let mut state = lock(&self.state);
            let Some(server) = state.servers.iter_mut().find(|s| s.id == server_id) else { return };
            if server.typed.contains(&entry) {
                return;
            }
            server.typed.push(entry);
        }
        self.save();
    }

    /// Where the server answered last; it may move between addresses.
    pub fn update_address(&self, server_id: &str, host: &str, port: u16, name: Option<&str>) {
        {
            let mut state = lock(&self.state);
            let Some(server) = state.servers.iter_mut().find(|s| s.id == server_id) else { return };
            if server.host == host && server.port == port && name.is_none_or(|n| server.name == n) {
                return;
            }
            server.host = host.into();
            server.port = port;
            if let Some(name) = name {
                server.name = share_protocol::clean_name(name);
            }
        }
        self.save();
    }

    pub fn forget(&self, server_id: &str) {
        {
            let mut state = lock(&self.state);
            state.servers.retain(|s| s.id != server_id);
            state.favourites.remove(server_id);
            state.lists.remove(server_id);
        }
        self.save();
    }

    pub fn favourites(&self, server_id: &str) -> BTreeSet<String> {
        lock(&self.state).favourites.get(server_id).cloned().unwrap_or_default()
    }

    pub fn set_favourite(&self, server_id: &str, key: &str, on: bool) {
        {
            let mut state = lock(&self.state);
            let keys = state.favourites.entry(server_id.into()).or_default();
            if on {
                keys.insert(key.into());
            } else {
                keys.remove(key);
            }
        }
        self.save();
    }

    pub fn channels(&self, server_id: &str) -> ChannelList {
        lock(&self.state).lists.get(server_id).cloned().unwrap_or_else(|| (String::new(), Arc::new(Vec::new())))
    }

    pub fn set_channels(&self, server_id: &str, version: &str, list: &[ShareChannel]) {
        let list: Vec<ShareChannel> = list.iter().take(MAX_CHANNELS).cloned().collect();
        lock(&self.state).lists.insert(server_id.into(), (version.into(), Arc::new(list)));
        self.save();
    }

    /// One save at a time, the snapshot and its write together.
    fn save(&self) {
        let _saving = lock(&self.save_lock);
        let root = {
            let state = lock(&self.state);
            let servers: Vec<Value> = state
                .servers
                .iter()
                .map(|s| {
                    Value::Object(json! {
                        "id" => s.id.as_str(),
                        "name" => s.name.as_str(),
                        "fp" => s.fingerprint.as_str(),
                        "token" => s.token.as_str(),
                        "host" => s.host.as_str(),
                        "port" => s.port,
                        "enabled" => s.enabled,
                        "typed" => s.typed.clone(),
                    })
                })
                .collect();
            let favourites: Map<String, Value> = state
                .favourites
                .iter()
                .map(|(server, keys)| (server.clone(), Value::from(keys.iter().cloned().collect::<Vec<_>>())))
                .collect();
            let lists: Map<String, Value> = state
                .lists
                .iter()
                .map(|(server, (version, list))| {
                    let entries: Vec<Value> = list.iter().map(|c| Value::Object(c.to_json())).collect();
                    (server.clone(), Value::Object(json! { "version" => version.as_str(), "list" => entries }))
                })
                .collect();
            json! {
                "v" => 1,
                "id" => self.client_id.as_str(),
                "servers" => servers,
                "favourites" => favourites,
                "lists" => lists,
            }
        };
        if let Err(e) = store_file::write(&self.path, &root, &self.sealing) {
            (self.log)(&format!("share: the paired servers could not be saved: {e}"));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn server_store_round_trip() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("server.json");
        let server = ShareServerStore::new(&path, ShareSealing::none(), None);
        server.add("clientid12345678", "Phone", "secret-token-value");
        server.set_sharing(true);
        server.set_max_viewers(12);
        server.set_allow_outside("clientid12345678", true);
        let text = fs::read_to_string(&path).unwrap();
        assert!(!text.contains("secret-token-value"));
        let again = ShareServerStore::new(&path, ShareSealing::none(), None);
        assert_eq!(again.server_id(), server.server_id());
        assert!(again.sharing_on() && again.max_viewers() == 9);
        let client = again.find("clientid12345678").unwrap();
        assert!(share_protocol::token_matches("secret-token-value", &client.token_hash) && client.allow_outside);
        assert!(again.remove("clientid12345678") && !again.remove("clientid12345678"));
    }

    #[test]
    fn server_store_reads_the_other_implementation() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("server.json");
        let hash = base64::engine::general_purpose::STANDARD.encode(share_protocol::token_hash("t0ken"));
        fs::write(
            &path,
            format!(
                r#"{{"v":1,"id":"abcdefghijklmnopqrstuvwxyz","on":true,"server_mode":true,"net_tailscale":true,
                "clients":[{{"id":"clientid12345678","name":"Ev\u202e PC","hash":"{hash}","paired":1700000000,"seen":1700000001}},
                {{"id":"bad","hash":"x"}}]}}"#
            ),
        )
        .unwrap();
        let store = ShareServerStore::new(&path, ShareSealing::none(), None);
        assert_eq!(store.server_id(), "abcdefghijklmnopqrstuvwxyz");
        assert_eq!(store.close_action(), ShareCloseAction::KeepInBackground);
        let networks = store.networks();
        assert!(networks.legacy_local && networks.legacy_overlay && !networks.legacy_public);
        let clients = store.clients();
        assert!(clients.len() == 1 && clients[0].name == "Ev PC" && clients[0].paired_at == 1_700_000_000);
        // Written back in its own shape, the migration done.
        let root: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        assert_eq!(root["legacy_overlay"], Value::Bool(true));
        assert_eq!(root["close_action"], Value::from(1));
    }

    #[test]
    fn unreadable_files_are_kept() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("client.dat");
        fs::write(&path, b"\x01\x02 sealed for someone else").unwrap();
        let store = ShareClientStore::new(&path, ShareSealing::none(), None);
        assert!(share_protocol::is_id(store.client_id()));
        assert_eq!(fs::read(folder.path().join("client.dat.unreadable")).unwrap(), b"\x01\x02 sealed for someone else");
    }

    #[test]
    fn client_store_round_trip() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("client.json");
        let store = ShareClientStore::new(&path, ShareSealing::none(), None);
        let (a, b) = (share_protocol::new_id(), share_protocol::new_id());
        store.add(PairedServer::new(&a, "A", &"a".repeat(64), "token-a", "192.168.1.2", 47471));
        store.add(PairedServer::new(&b, "B", &"b".repeat(64), "token-b", "192.168.1.3", 47472));
        store.set_enabled(&a, false);
        store.move_by(&b, -1);
        store.set_favourite(&a, "sat:1:2", true);
        let mut channel = ShareChannel::new("sat:1:2", 7, "Seven", false, true, "c", "https://logo.example/7.png");
        channel.orbital = Some(420);
        channel.sid = Some(1234);
        store.set_channels(&a, "v1", std::slice::from_ref(&channel));
        store.add_typed_address(&a, "fd00::1", 47471);
        store.add(PairedServer::new(&a, "A2", &"a".repeat(64), "token-a2", "192.168.1.2", 47471));

        let again = ShareClientStore::new(&path, ShareSealing::none(), None);
        assert_eq!(again.client_id(), store.client_id());
        let servers = again.servers();
        assert!(servers[0].id == b && servers[1].id == a && !servers[1].enabled && servers[1].token == "token-a2");
        assert_eq!(again.enabled().len(), 1);
        assert!(again.favourites(&a).contains("sat:1:2") && again.favourites(&b).is_empty());
        let (version, list) = again.channels(&a);
        assert!(version == "v1" && list[0] == channel);
        again.forget(&a);
        assert!(again.find(&a).is_none() && again.channels(&a).1.is_empty());
    }

    #[test]
    fn hostile_channel_entries() {
        let entry: Value = serde_json::from_str(
            r#"{"key":"k","number":5000000,"name":"N","carrier":"c","logo":"file:///C:/x","orbital":9999,"sid":12}"#,
        )
        .unwrap();
        let channel = ShareChannel::from_json(&entry).unwrap();
        assert!(channel.number == 1_000_000 && channel.logo.is_empty() && channel.orbital.is_none() && channel.sid == Some(12));
        assert_eq!(ShareChannel::web_logo("http://example.com/a.png"), "http://example.com/a.png");
        assert_eq!(ShareChannel::web_logo("\\\\server\\share\\a.png"), "");
        assert!(ShareChannel::from_json(&serde_json::json!({"key": ""})).is_none());
    }

    #[test]
    fn endpoints_in_order() {
        let mut server = PairedServer::new(&share_protocol::new_id(), "TV", &"a".repeat(64), "t", "192.168.1.9", 47471);
        server.typed = vec!["tv.home.example:47471".into(), "192.168.1.9:47471".into()];
        let all: Vec<String> = server.endpoints().iter().map(|(h, p)| format!("{h}:{p}")).collect();
        assert_eq!(all, ["192.168.1.9:47471", "tv.home.example:47471"]);
    }
}
