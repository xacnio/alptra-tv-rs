//! Network selection: the device's networks, which of them the server shares on, and
//! the limits that keep a flood of peers from holding it.

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::fmt;
use std::net::{IpAddr, Ipv6Addr};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use super::lock;
use super::share_protocol::unmap;

/// Where a peer comes from: one of the device's own networks, or the internet.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PeerNetwork {
    /// On the link of one of this device's adapters (its prefixes, or a route through it).
    Local,
    Internet,
}

impl fmt::Display for PeerNetwork {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            PeerNetwork::Local => "Local",
            PeerNetwork::Internet => "Internet",
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AdapterKind {
    WiFi,
    Ethernet,
    /// A virtual adapter (a VPN, a virtual switch): not a hardware interface.
    Virtual,
    Loopback,
    /// Mobile broadband: never listed, always refused.
    Cellular,
}

/// A prefix: a network address and its length -- an adapter's own, or a route's.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct AdapterSubnet {
    pub network: IpAddr,
    pub prefix: i32,
}

fn octets(address: IpAddr) -> Vec<u8> {
    match address {
        IpAddr::V4(v4) => v4.octets().to_vec(),
        IpAddr::V6(v6) => v6.octets().to_vec(),
    }
}

fn mask(bits: i32) -> u8 {
    if bits >= 8 {
        0xff
    } else if bits <= 0 {
        0
    } else {
        ((0xffu32 << (8 - bits)) & 0xff) as u8
    }
}

impl AdapterSubnet {
    pub fn new(network: IpAddr, prefix: i32) -> Self {
        Self { network, prefix }
    }

    /// Whether `address` lies in this prefix.
    pub fn contains(&self, address: IpAddr) -> bool {
        let address = unmap(address);
        if address.is_ipv4() != self.network.is_ipv4() {
            return false;
        }
        let (a, n) = (octets(address), octets(self.network));
        let mut bits = self.prefix.clamp(0, a.len() as i32 * 8);
        for i in 0..a.len() {
            if bits <= 0 {
                break;
            }
            let m = mask(bits);
            if a[i] & m != n[i] & m {
                return false;
            }
            bits -= 8;
        }
        true
    }
}

/// The prefix as written: `192.168.1.0/24`.
impl fmt::Display for AdapterSubnet {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut bytes = octets(self.network);
        let mut bits = self.prefix.clamp(0, bytes.len() as i32 * 8);
        for b in bytes.iter_mut() {
            *b &= mask(bits);
            bits -= 8;
        }
        let network = if bytes.len() == 4 {
            IpAddr::from([bytes[0], bytes[1], bytes[2], bytes[3]])
        } else {
            IpAddr::from(<[u8; 16]>::try_from(bytes).unwrap_or([0; 16]))
        };
        write!(f, "{network}/{}", self.prefix)
    }
}

/// One of the device's adapters as the "Share on" list shows it: its own name, its kind,
/// its prefixes and the routes through it, and its Windows network profile.
/// Its choice is remembered by [`AdapterInfo::key`] (the adapter's id and its first prefix).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AdapterInfo {
    pub name: String,
    pub kind: AdapterKind,
    pub public_profile: bool,
    pub network_name: String,
    pub subnets: Vec<AdapterSubnet>,
    pub id: String,
    pub routes: Vec<AdapterSubnet>,
    pub addresses: Vec<IpAddr>,
}

impl AdapterInfo {
    pub fn new(name: &str, kind: AdapterKind, public_profile: bool, network_name: &str) -> Self {
        Self {
            name: name.into(),
            kind,
            public_profile,
            network_name: network_name.into(),
            subnets: Vec::new(),
            id: String::new(),
            routes: Vec::new(),
            addresses: Vec::new(),
        }
    }

    pub fn loopback() -> Self {
        Self::new("loopback", AdapterKind::Loopback, false, "")
    }

    /// What the choice is kept by: the same adapter on the same network.
    pub fn key(&self) -> String {
        format!("{}|{}", self.id, self.prefix())
    }

    /// The first prefix, IPv4 first, as the list shows it.
    pub fn prefix(&self) -> String {
        if let Some(v4) = self.subnets.iter().find(|s| s.network.is_ipv4()) {
            return v4.to_string();
        }
        // A VPN adapter often has a lone IPv4 host address and a routed range: the address is shown.
        if let Some(v4) = self.addresses.iter().find(|a| a.is_ipv4()) {
            return v4.to_string();
        }
        self.subnets.first().map(|s| s.to_string()).unwrap_or_default()
    }

    /// A broadcast network (discovery is answered there).
    pub fn is_broadcast(&self) -> bool {
        matches!(self.kind, AdapterKind::WiFi | AdapterKind::Ethernet)
    }

    /// Routes through it beyond its own prefixes (a VPN's routed overlay range).
    pub fn has_overlay_route(&self) -> bool {
        self.routes.iter().any(|r| !self.subnets.iter().any(|s| s.contains(r.network) && s.prefix <= r.prefix))
    }

    /// On this adapter's own link: in one of its prefixes, covered by a route
    /// through it, or link-local (which no router forwards).
    pub fn on_link(&self, peer: IpAddr) -> bool {
        let peer = unmap(peer);
        match peer {
            IpAddr::V6(v6) if (v6.segments()[0] & 0xffc0) == 0xfe80 => return true,
            IpAddr::V4(v4) if v4.octets()[..2] == [169, 254] => return true,
            _ => {}
        }
        self.subnets.iter().any(|s| s.contains(peer)) || self.routes.iter().any(|r| r.contains(peer))
    }
}

/// The server's "Share on": on/off per adapter, kept by [`AdapterInfo::key`], plus the internet.
/// Defaults for an adapter never chosen: private Wi-Fi/Ethernet on, Public (or unknown) off, virtual off.
/// Settings from the earlier three-way choice still map to the defaults they meant.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShareNetworkSettings {
    pub adapters: BTreeMap<String, bool>,
    pub internet: bool,
    pub legacy_local: bool,
    pub legacy_public: bool,
    pub legacy_overlay: bool,
}

impl Default for ShareNetworkSettings {
    fn default() -> Self {
        Self { adapters: BTreeMap::new(), internet: false, legacy_local: true, legacy_public: false, legacy_overlay: false }
    }
}

impl ShareNetworkSettings {
    pub fn is_on(&self, adapter: &AdapterInfo) -> bool {
        if matches!(adapter.kind, AdapterKind::Loopback | AdapterKind::Cellular) {
            return false;
        }
        if let Some(&on) = self.adapters.get(&adapter.key()) {
            return on;
        }
        match adapter.kind {
            AdapterKind::WiFi | AdapterKind::Ethernet => {
                self.legacy_local && (!adapter.public_profile || self.legacy_public)
            }
            // The earlier "overlay network" choice: the virtual adapters that carry a routed overlay range.
            AdapterKind::Virtual => self.legacy_overlay && adapter.has_overlay_route(),
            _ => false,
        }
    }

    pub fn with(&self, adapter: &AdapterInfo, on: bool) -> Self {
        let mut adapters = self.adapters.clone();
        adapters.insert(adapter.key(), on);
        Self { adapters, ..self.clone() }
    }
}

/// Peer classification as a pure function: which network a peer is on, and whether the server takes it.
pub mod network_classifier {
    use super::*;

    /// A peer is taken when it arrives on an enabled adapter and is on that adapter's link. Anything else (an
    /// arrival matching no adapter included) is the internet (fail closed). `loopback_as` lets tests map loopback.
    pub fn classify(
        peer: IpAddr,
        arrived_on: Option<&AdapterInfo>,
        settings: &ShareNetworkSettings,
        allow_loopback: bool,
        loopback_as: PeerNetwork,
    ) -> (PeerNetwork, bool, String) {
        let peer = unmap(peer);
        if peer.is_loopback() {
            if !allow_loopback {
                return (PeerNetwork::Local, false, "loopback".into());
            }
            return match loopback_as {
                PeerNetwork::Local => (PeerNetwork::Local, true, "loopback".into()),
                PeerNetwork::Internet => (PeerNetwork::Internet, settings.internet, "loopback as the internet".into()),
            };
        }

        if let Some(adapter) = arrived_on {
            if !matches!(adapter.kind, AdapterKind::Loopback | AdapterKind::Cellular) && adapter.on_link(peer) {
                if !settings.is_on(adapter) {
                    return (PeerNetwork::Local, false, format!("{} is not chosen", label(adapter)));
                }
                return (PeerNetwork::Local, true, label(adapter));
            }
        }

        let why = if settings.internet { "internet" } else { "not a chosen network" };
        (PeerNetwork::Internet, settings.internet, why.into())
    }

    /// An adapter as the list and the pairing prompt show it: its name and its prefix.
    pub fn label(adapter: &AdapterInfo) -> String {
        let prefix = adapter.prefix();
        if prefix.is_empty() {
            adapter.name.clone()
        } else {
            format!("{} {prefix}", adapter.name)
        }
    }

    /// What rate limits, caps and bans count a peer by: its address, or for an internet IPv6 peer its /64,
    /// since one household or server can take a fresh address per connection.
    pub fn limit_key(peer: IpAddr, network: PeerNetwork) -> IpAddr {
        let peer = unmap(peer);
        match peer {
            IpAddr::V6(v6) if network == PeerNetwork::Internet => {
                let mut bytes = v6.octets();
                bytes[8..].fill(0);
                IpAddr::V6(Ipv6Addr::from(bytes))
            }
            other => other,
        }
    }
}

/// A token bucket: `rate` a second, up to `burst` at once. Not thread safe.
pub struct TokenBucket {
    rate: f64,
    burst: f64,
    tokens: f64,
    last: Instant,
}

impl TokenBucket {
    pub fn new(rate: f64, burst: f64) -> Self {
        Self { rate, burst, tokens: burst, last: Instant::now() }
    }

    pub fn rate(&self) -> f64 {
        self.rate
    }

    pub fn burst(&self) -> f64 {
        self.burst
    }

    pub fn full(&mut self) -> bool {
        self.refill(Instant::now()) >= self.burst
    }

    pub fn try_take(&mut self) -> bool {
        self.try_take_at(Instant::now())
    }

    /// At a given moment (the tests).
    pub fn try_take_at(&mut self, now: Instant) -> bool {
        self.refill(now);
        if self.tokens < 1.0 {
            return false;
        }
        self.tokens -= 1.0;
        true
    }

    fn refill(&mut self, now: Instant) -> f64 {
        if now > self.last {
            self.tokens = self.burst.min(self.tokens + (now - self.last).as_secs_f64() * self.rate);
            self.last = now;
        }
        self.tokens
    }
}

/// A per-address and a global bucket together; the per-address table kept to 4096 addresses.
pub struct RateLimit {
    per_address: f64,
    per_address_burst: f64,
    state: Mutex<(HashMap<IpAddr, TokenBucket>, TokenBucket)>,
}

const MAX_ADDRESSES: usize = 4096;

impl RateLimit {
    pub fn new(per_address: f64, per_address_burst: f64, total: f64, total_burst: f64) -> Self {
        Self { per_address, per_address_burst, state: Mutex::new((HashMap::new(), TokenBucket::new(total, total_burst))) }
    }

    /// False when the address or everyone together is over the rate.
    pub fn try_take(&self, address: IpAddr) -> bool {
        let mut state = lock(&self.state);
        let (addresses, total) = &mut *state;
        if !addresses.contains_key(&address) && addresses.len() >= MAX_ADDRESSES {
            // Full buckets say nothing; they go first, then any.
            addresses.retain(|_, bucket| !bucket.full());
            if addresses.len() >= MAX_ADDRESSES {
                addresses.clear();
            }
        }
        let bucket = addresses.entry(address).or_insert_with(|| TokenBucket::new(self.per_address, self.per_address_burst));
        if !bucket.try_take() {
            return false;
        }
        total.try_take()
    }
}

/// Everything refused, for "Refused in the last hour: n (last from address)".
#[derive(Default)]
pub struct RefusalLog {
    refusals: Mutex<VecDeque<(Instant, String)>>,
}

const MAX_KEPT: usize = 20000;

impl RefusalLog {
    pub fn add(&self, address: IpAddr) {
        let mut refusals = lock(&self.refusals);
        refusals.push_back((Instant::now(), address.to_string()));
        while refusals.len() > MAX_KEPT {
            refusals.pop_front();
        }
    }

    pub fn last_hour(&self) -> (usize, Option<String>) {
        let mut refusals = lock(&self.refusals);
        while refusals.front().is_some_and(|(at, _)| at.elapsed() > Duration::from_secs(3600)) {
            refusals.pop_front();
        }
        (refusals.len(), refusals.back().map(|(_, a)| a.clone()))
    }
}

/// The device's adapters by address and interface: kind (from what they are, not their names), prefixes,
/// routes, and Windows network profile from the Network List Manager. Re-read every 15 s or on address change.
#[cfg(windows)]
pub mod network_adapters {
    use super::*;
    use std::net::Ipv4Addr;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::OnceLock;

    use windows::core::GUID;
    use windows::Win32::Foundation::{ERROR_BUFFER_OVERFLOW, HANDLE, NO_ERROR};
    use windows::Win32::NetworkManagement::IpHelper::{
        FreeMibTable, GetAdaptersAddresses, GetIfEntry2, GetIpForwardTable2, NotifyUnicastIpAddressChange,
        GAA_FLAG_INCLUDE_GATEWAYS, IP_ADAPTER_ADDRESSES_LH, MIB_IF_ROW2, MIB_IPFORWARD_TABLE2,
        MIB_NOTIFICATION_TYPE, MIB_UNICASTIPADDRESS_ROW,
    };
    use windows::Win32::NetworkManagement::Ndis::IfOperStatusUp;
    use windows::Win32::Networking::NetworkListManager::{
        INetworkConnection, INetworkListManager, NetworkListManager, NLM_NETWORK_CATEGORY_PUBLIC,
    };
    use windows::Win32::Networking::WinSock::{AF_INET, AF_INET6, AF_UNSPEC, SOCKADDR, SOCKADDR_IN, SOCKADDR_IN6};
    use windows::Win32::System::Com::{
        CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED,
    };

    #[derive(Default)]
    struct State {
        by_address: HashMap<IpAddr, AdapterInfo>,
        by_index: HashMap<u32, AdapterInfo>,
        adapters: Vec<AdapterInfo>,
        read_at: Option<Instant>,
    }

    static STATE: OnceLock<Mutex<State>> = OnceLock::new();
    static STALE: AtomicBool = AtomicBool::new(false);
    static WATCHING: OnceLock<()> = OnceLock::new();

    fn state() -> &'static Mutex<State> {
        STATE.get_or_init(Default::default)
    }

    /// The adapter a connection arrived on, by the local address it reached.
    pub fn for_local_address(local: IpAddr) -> Option<AdapterInfo> {
        let local = unmap(local);
        if local.is_loopback() {
            return Some(AdapterInfo::loopback());
        }
        refresh(false);
        lock(state()).by_address.get(&local).cloned()
    }

    /// The adapter a datagram arrived on, by its interface index: a broadcast
    /// (discovery) reaches no unicast address of ours, so its destination says nothing.
    pub fn for_interface(index: u32) -> Option<AdapterInfo> {
        if index == 0 {
            return None;
        }
        refresh(false);
        lock(state()).by_index.get(&index).cloned()
    }

    /// The adapters as last read (for the Sharing page: which networks are Public).
    pub fn current() -> Vec<AdapterInfo> {
        refresh(false);
        lock(state()).adapters.clone()
    }

    unsafe extern "system" fn address_changed(
        _context: *const core::ffi::c_void,
        _row: *const MIB_UNICASTIPADDRESS_ROW,
        _kind: MIB_NOTIFICATION_TYPE,
    ) {
        STALE.store(true, Ordering::SeqCst);
    }

    fn watch() {
        WATCHING.get_or_init(|| {
            let mut handle = HANDLE::default();
            // Kept for the life of the process.
            unsafe {
                let _ = NotifyUnicastIpAddressChange(AF_UNSPEC, Some(address_changed), None, false, &mut handle);
            }
        });
    }

    pub fn refresh(force: bool) {
        watch();
        {
            let state = lock(state());
            let stale = STALE.load(Ordering::SeqCst);
            if !force && !stale && state.read_at.is_some_and(|at| at.elapsed() < Duration::from_secs(15)) {
                return;
            }
        }
        STALE.store(false, Ordering::SeqCst);

        let profiles = read_profiles();
        let routes = read_routes();
        let mut by_address = HashMap::new();
        let mut by_index = HashMap::new();
        let mut adapters = Vec::new();
        for face in read_interfaces() {
            if !face.up {
                continue;
            }
            // By what the adapter is, never by what it is called: a hardware
            // interface is Wi-Fi or Ethernet, anything else is virtual.
            let kind = match face.if_type {
                24 => AdapterKind::Loopback,
                243 | 244 => AdapterKind::Cellular,
                _ if face.guid.is_none() || !face.hardware => AdapterKind::Virtual,
                71 => AdapterKind::WiFi,
                _ => AdapterKind::Ethernet,
            };
            // A network whose profile cannot be read is taken for Public: unknown is never trusted.
            let (public, network) = face
                .guid
                .and_then(|g| profiles.get(&g.to_u128()).cloned())
                .unwrap_or((true, String::new()));
            // Filter drivers and other pseudo-adapters have no address: nothing arrives there.
            if face.unicast.is_empty() {
                continue;
            }
            let mut subnets = Vec::new();
            for &(address, prefix) in &face.unicast {
                let full = if address.is_ipv4() { 32 } else { 128 };
                // A host route (/32, /128) says nothing about neighbours.
                if prefix <= 0 || prefix >= full {
                    continue;
                }
                subnets.push(AdapterSubnet::new(address, prefix));
            }

            // Wi-Fi/Ethernet: on-link routes only (a host route via the gateway, as a VPN client
            // adds for its server, is no neighbour). A virtual adapter: every route through it.
            let mut through: Vec<AdapterSubnet> = Vec::new();
            for index in face.indexes() {
                for (prefix, on_link) in routes.get(&index).into_iter().flatten() {
                    if (*on_link || kind == AdapterKind::Virtual) && !through.contains(prefix) {
                        through.push(*prefix);
                    }
                }
            }

            let info = AdapterInfo {
                name: face.name.clone(),
                kind,
                public_profile: public,
                network_name: if network.is_empty() { face.name.clone() } else { network },
                subnets,
                id: face.guid.map(guid_text).unwrap_or_else(|| face.adapter_name.clone()),
                routes: through,
                addresses: face.unicast.iter().map(|u| u.0).collect(),
            };
            for &(address, _) in &face.unicast {
                by_address.insert(address, info.clone());
            }
            for index in face.indexes() {
                by_index.insert(index, info.clone());
            }
            adapters.push(info);
        }

        let mut state = lock(state());
        state.by_address = by_address;
        state.by_index = by_index;
        state.adapters = adapters;
        state.read_at = Some(Instant::now());
    }

    /// Each IPv4 address's directed broadcast, on the adapters that are up (loopback left out).
    pub fn directed_broadcasts() -> Vec<Ipv4Addr> {
        let mut all = Vec::new();
        for face in read_interfaces() {
            if !face.up || face.if_type == 24 {
                continue;
            }
            for &(address, prefix) in &face.unicast {
                if let IpAddr::V4(v4) = address {
                    let host_bits = 32 - prefix.clamp(0, 32) as u32;
                    let host_mask = if host_bits == 32 { u32::MAX } else { (1u32 << host_bits) - 1 };
                    all.push(Ipv4Addr::from(u32::from(v4) | host_mask));
                }
            }
        }
        all
    }

    /// The "D" form: 32 lowercase hex digits in groups of 8-4-4-4-12.
    fn guid_text(guid: GUID) -> String {
        let hex = format!("{:032x}", guid.to_u128());
        format!("{}-{}-{}-{}-{}", &hex[..8], &hex[8..12], &hex[12..16], &hex[16..20], &hex[20..])
    }

    fn parse_guid(text: &str) -> Option<GUID> {
        let inner = text.trim().trim_start_matches('{').trim_end_matches('}');
        let hex: String = inner.chars().filter(|&c| c != '-').collect();
        if hex.len() != 32 || inner.len() != 36 {
            return None;
        }
        u128::from_str_radix(&hex, 16).ok().map(GUID::from_u128)
    }

    struct Interface {
        adapter_name: String,
        guid: Option<GUID>,
        name: String,
        if_type: u32,
        up: bool,
        hardware: bool,
        v4_index: u32,
        v6_index: u32,
        unicast: Vec<(IpAddr, i32)>,
    }

    impl Interface {
        fn indexes(&self) -> Vec<u32> {
            let mut all = Vec::new();
            if self.v4_index > 0 {
                all.push(self.v4_index);
            }
            if self.v6_index > 0 && self.v6_index != self.v4_index {
                all.push(self.v6_index);
            }
            all
        }
    }

    unsafe fn socket_address(address: *const SOCKADDR) -> Option<IpAddr> {
        if address.is_null() {
            return None;
        }
        unsafe {
            match (*address).sa_family {
                AF_INET => {
                    let v4 = &*(address as *const SOCKADDR_IN);
                    Some(IpAddr::from(v4.sin_addr.S_un.S_addr.to_ne_bytes()))
                }
                AF_INET6 => {
                    let v6 = &*(address as *const SOCKADDR_IN6);
                    Some(IpAddr::from(v6.sin6_addr.u.Byte))
                }
                _ => None,
            }
        }
    }

    fn read_interfaces() -> Vec<Interface> {
        let mut size = 16 * 1024u32;
        let mut buffer: Vec<u64>;
        loop {
            buffer = vec![0u64; size as usize / 8 + 1];
            let result = unsafe {
                GetAdaptersAddresses(
                    AF_UNSPEC.0 as u32,
                    GAA_FLAG_INCLUDE_GATEWAYS,
                    None,
                    Some(buffer.as_mut_ptr() as *mut IP_ADAPTER_ADDRESSES_LH),
                    &mut size,
                )
            };
            if result == ERROR_BUFFER_OVERFLOW.0 {
                continue;
            }
            if result != NO_ERROR.0 {
                return Vec::new();
            }
            break;
        }

        let mut all = Vec::new();
        let mut at = buffer.as_ptr() as *const IP_ADAPTER_ADDRESSES_LH;
        unsafe {
            while !at.is_null() {
                let face = &*at;
                let adapter_name = face.AdapterName.to_string().unwrap_or_default();
                let guid = parse_guid(&adapter_name);
                let mut unicast = Vec::new();
                let mut address = face.FirstUnicastAddress;
                while !address.is_null() {
                    let entry = &*address;
                    if let Some(ip) = socket_address(entry.Address.lpSockaddr) {
                        unicast.push((ip, entry.OnLinkPrefixLength as i32));
                    }
                    address = entry.Next;
                }
                let flags = face.Anonymous2.Flags;
                all.push(Interface {
                    adapter_name,
                    guid,
                    name: face.FriendlyName.to_string().unwrap_or_default(),
                    if_type: face.IfType,
                    up: face.OperStatus == IfOperStatusUp,
                    hardware: is_hardware(face),
                    v4_index: if flags & 0x80 != 0 { face.Anonymous1.Anonymous.IfIndex } else { 0 },
                    v6_index: if flags & 0x100 != 0 { face.Ipv6IfIndex } else { 0 },
                    unicast,
                });
                at = face.Next;
            }
        }
        all
    }

    /// A hardware interface (MIB_IF_ROW2.InterfaceAndOperStatusFlags.HardwareInterface); false where it cannot be read.
    fn is_hardware(face: &IP_ADAPTER_ADDRESSES_LH) -> bool {
        let mut row = MIB_IF_ROW2 { InterfaceLuid: face.Luid, ..Default::default() };
        unsafe { GetIfEntry2(&mut row) == NO_ERROR && row.InterfaceAndOperStatusFlags._bitfield & 1 != 0 }
    }

    /// Routes by interface index: a peer in one is on that adapter's link (VPN overlay ranges included). Default
    /// routes, anything wider than /8 (IPv4) or /16 (IPv6) (a full tunnel), multicast and broadcast are skipped.
    fn read_routes() -> HashMap<u32, Vec<(AdapterSubnet, bool)>> {
        let mut routes: HashMap<u32, Vec<(AdapterSubnet, bool)>> = HashMap::new();
        let mut table: *mut MIB_IPFORWARD_TABLE2 = std::ptr::null_mut();
        unsafe {
            if GetIpForwardTable2(AF_UNSPEC, &mut table) != NO_ERROR || table.is_null() {
                return routes;
            }
            let count = (*table).NumEntries as usize;
            let rows = std::slice::from_raw_parts((*table).Table.as_ptr(), count);
            for row in rows {
                let prefix = &row.DestinationPrefix;
                let family = prefix.Prefix.si_family;
                let length = prefix.PrefixLength as i32;
                let network = if family == AF_INET {
                    IpAddr::from(prefix.Prefix.Ipv4.sin_addr.S_un.S_addr.to_ne_bytes())
                } else if family == AF_INET6 {
                    IpAddr::from(prefix.Prefix.Ipv6.sin6_addr.u.Byte)
                } else {
                    continue;
                };
                if length < (if family == AF_INET { 8 } else { 16 }) {
                    continue;
                }
                let first = octets(network)[0];
                if (family == AF_INET && first >= 224) || (family == AF_INET6 && first == 0xff) || network.is_loopback() {
                    continue;
                }
                // A next hop of all zero is on-link.
                let hop = &row.NextHop;
                let on_link = if hop.si_family == AF_INET6 {
                    hop.Ipv6.sin6_addr.u.Byte.iter().all(|&b| b == 0) && hop.Ipv6.sin6_flowinfo == 0
                } else {
                    hop.Ipv4.sin_addr.S_un.S_addr == 0
                };
                routes.entry(row.InterfaceIndex).or_default().push((AdapterSubnet::new(network, length), on_link));
            }
            FreeMibTable(table as *const _);
        }
        routes
    }

    /// Each connected adapter's network: Public or not, and its name. Empty where it cannot be read.
    fn read_profiles() -> HashMap<u128, (bool, String)> {
        let mut profiles = HashMap::new();
        unsafe {
            let initialised = CoInitializeEx(None, COINIT_MULTITHREADED).is_ok();
            let mut read = || -> windows::core::Result<()> {
                let manager: INetworkListManager = CoCreateInstance(&NetworkListManager, None, CLSCTX_INPROC_SERVER)?;
                let connections = manager.GetNetworkConnections()?;
                loop {
                    let mut one: [Option<INetworkConnection>; 1] = [None];
                    let mut fetched = 0u32;
                    if connections.Next(&mut one, Some(&mut fetched)).is_err() || fetched == 0 {
                        break;
                    }
                    let Some(connection) = one[0].take() else { break };
                    let Ok(adapter) = connection.GetAdapterId() else { continue };
                    let Ok(network) = connection.GetNetwork() else { continue };
                    // Public unless the category is read and says otherwise.
                    let category = network.GetCategory().unwrap_or(NLM_NETWORK_CATEGORY_PUBLIC);
                    let name = network.GetName().map(|n| n.to_string()).unwrap_or_default();
                    profiles.insert(adapter.to_u128(), (category == NLM_NETWORK_CATEGORY_PUBLIC, name));
                }
                Ok(())
            };
            // No profile known: every adapter is taken for Public.
            let _ = read();
            if initialised {
                CoUninitialize();
            }
        }
        profiles
    }
}

#[cfg(unix)]
#[path = "network_adapters_unix.rs"]
pub mod network_adapters;

/// Elsewhere nothing is known about the adapters: every peer is the internet.
#[cfg(not(any(windows, unix)))]
pub mod network_adapters {
    use super::*;

    pub fn for_local_address(local: IpAddr) -> Option<AdapterInfo> {
        unmap(local).is_loopback().then(AdapterInfo::loopback)
    }

    pub fn for_interface(_: u32) -> Option<AdapterInfo> {
        None
    }

    pub fn current() -> Vec<AdapterInfo> {
        Vec::new()
    }

    pub fn refresh(_: bool) {}

    pub fn directed_broadcasts() -> Vec<std::net::Ipv4Addr> {
        Vec::new()
    }
}

#[cfg(test)]
mod tests {
    use super::network_classifier::{classify, label, limit_key};
    use super::*;

    fn ip(text: &str) -> IpAddr {
        text.parse().unwrap()
    }

    fn adapter(name: &str, kind: AdapterKind, public: bool, subnets: &[(&str, i32)], id: &str) -> AdapterInfo {
        AdapterInfo {
            subnets: subnets.iter().map(|(n, p)| AdapterSubnet::new(ip(n), *p)).collect(),
            id: id.into(),
            ..AdapterInfo::new(name, kind, public, name)
        }
    }

    #[test]
    fn section_9_rules() {
        let home_net = [("192.168.1.0", 24), ("fd00:1:2:3::", 64)];
        let wifi = adapter("Wi-Fi", AdapterKind::WiFi, false, &home_net, "wifi-1");
        let cafe = adapter("Wi-Fi", AdapterKind::WiFi, true, &home_net, "wifi-1");
        let cable = adapter("Ethernet", AdapterKind::Ethernet, false, &[("10.0.0.0", 24)], "eth-1");
        let mut vpn = adapter("Overlay", AdapterKind::Virtual, false, &[("10.99.0.0", 24)], "vpn-1");
        vpn.routes = vec![AdapterSubnet::new(ip("172.20.0.0"), 14)];
        let plain_virtual = adapter("vSwitch", AdapterKind::Virtual, false, &[("172.30.0.0", 20)], "vsw-1");
        let mobile = adapter("Mobile", AdapterKind::Cellular, false, &[("10.150.0.0", 16)], "wwan-1");
        let standard = ShareNetworkSettings::default();
        let (home, overlay_peer, outside) = (ip("192.168.1.5"), ip("172.21.4.7"), ip("8.8.8.8"));
        let local = PeerNetwork::Local;
        let c = |peer, on: &AdapterInfo, s: &ShareNetworkSettings| classify(peer, Some(on), s, false, local);

        assert!(standard.is_on(&wifi) && standard.is_on(&cable) && !standard.is_on(&cafe) && !standard.is_on(&vpn));
        assert!(!standard.is_on(&mobile) && !standard.internet);
        let mut moved = wifi.clone();
        moved.subnets = vec![AdapterSubnet::new(ip("192.168.50.0"), 24)];
        assert!(standard.with(&vpn, true).is_on(&vpn) && !standard.with(&wifi, false).is_on(&wifi));
        assert!(standard.with(&wifi, false).is_on(&moved));
        let overlay = ShareNetworkSettings { legacy_overlay: true, ..Default::default() };
        assert!(overlay.is_on(&vpn) && !overlay.is_on(&plain_virtual));
        assert!(ShareNetworkSettings { legacy_public: true, ..Default::default() }.is_on(&cafe));
        assert!(!ShareNetworkSettings { legacy_local: false, ..Default::default() }.is_on(&wifi));
        assert!(label(&wifi) == "Wi-Fi 192.168.1.0/24" && wifi.is_broadcast() && cable.is_broadcast() && !vpn.is_broadcast());
        assert_eq!(wifi.key(), "wifi-1|192.168.1.0/24");

        assert!(matches!(c(home, &wifi, &standard), (PeerNetwork::Local, true, _)));
        assert!(!c(home, &cafe, &standard).1 && c(home, &cafe, &standard.with(&cafe, true)).1);
        assert!(!c(home, &wifi, &standard.with(&wifi, false)).1);
        assert!(matches!(c(overlay_peer, &vpn, &standard), (PeerNetwork::Local, false, _)));
        assert!(matches!(c(overlay_peer, &vpn, &standard.with(&vpn, true)), (PeerNetwork::Local, true, _)));
        assert!(matches!(c(overlay_peer, &wifi, &standard.with(&vpn, true)), (PeerNetwork::Internet, false, _)));
        assert!(matches!(c(ip("10.150.3.3"), &mobile, &standard), (PeerNetwork::Internet, false, _)));
        assert!(matches!(c(outside, &wifi, &standard), (PeerNetwork::Internet, false, _)));
        let internet = ShareNetworkSettings { internet: true, ..Default::default() };
        assert!(matches!(c(outside, &wifi, &internet), (PeerNetwork::Internet, true, _)));
        assert!(matches!(classify(home, None, &standard, false, local), (PeerNetwork::Internet, false, _)));
        assert!(!classify(ip("127.0.0.1"), None, &standard, false, local).1);
        assert!(classify(ip("127.0.0.1"), None, &standard, true, local).1);

        assert!(matches!(c(ip("10.20.30.40"), &wifi, &standard), (PeerNetwork::Internet, false, _)));
        assert!(matches!(c(ip("192.168.2.5"), &wifi, &standard), (PeerNetwork::Internet, false, _)));
        assert!(!c(ip("fd00:9::1"), &wifi, &standard).1);
        assert!(matches!(c(ip("::ffff:192.168.1.77"), &wifi, &standard), (PeerNetwork::Local, true, _)));
        assert!(c(ip("fd00:1:2:3::99"), &wifi, &standard).1 && c(ip("fe80::1234"), &wifi, &standard).1);
        assert!(c(ip("169.254.3.4"), &wifi, &standard).1);
        let unknown = adapter("Wi-Fi", AdapterKind::WiFi, false, &[], "wifi-2");
        assert!(!c(home, &unknown, &standard).1);

        let (a1, a2) = (ip("2001:db8:1:2:aaaa::1"), ip("2001:db8:1:2:bbbb::2"));
        let internet_key = |a| limit_key(a, PeerNetwork::Internet);
        assert_eq!(internet_key(a1), internet_key(a2));
        assert_ne!(internet_key(a1), internet_key(ip("2001:db8:1:3::1")));
        assert_ne!(limit_key(ip("fd00:1:2:3::1"), local), limit_key(ip("fd00:1:2:3::2"), local));
        assert_eq!(internet_key(ip("::ffff:8.8.8.8")), ip("8.8.8.8"));
    }

    #[test]
    fn buckets() {
        let mut bucket = TokenBucket::new(2.0, 5.0);
        let t0 = Instant::now();
        let burst = (0..8).filter(|_| bucket.try_take_at(t0)).count();
        let half = t0 + Duration::from_millis(500);
        assert!(burst == 5 && bucket.try_take_at(half) && !bucket.try_take_at(half));
        let limit = RateLimit::new(2.0, 5.0, 20.0, 40.0);
        let from_one = (0..10).filter(|_| limit.try_take(ip("10.0.0.1"))).count();
        let from_many = (0..100).filter(|i| limit.try_take(ip(&format!("10.0.1.{i}")))).count();
        assert!(from_one == 5 && from_one + from_many == 40, "{from_one}+{from_many}");
        let log = RefusalLog::default();
        log.add(ip("10.0.0.9"));
        assert_eq!(log.last_hour(), (1, Some("10.0.0.9".into())));
    }

    #[test]
    fn this_pc_adapters_are_read() {
        network_adapters::refresh(true);
        let adapters = network_adapters::current();
        assert!(adapters.iter().all(|a| !a.id.is_empty()));
    }

    #[cfg(unix)]
    #[test]
    fn unix_masks_routes_and_kinds() {
        use super::network_adapters::{kind_by_name, parse_routes, prefix_of};
        assert_eq!(prefix_of(&[255, 255, 255, 0]), 24);
        assert_eq!(prefix_of(&[255, 255, 240, 0]), 20);
        assert_eq!(prefix_of(&[0, 0, 0, 0]), 0);
        assert_eq!(prefix_of(&[0xff; 16][..8]), 64);

        // 192.168.1.0/24 on the link, the default route and a host route through a gateway.
        let table = "Iface\tDestination\tGateway\tFlags\tRefCnt\tUse\tMetric\tMask\tMTU\tWindow\tIRTT\n\
                     wlan0\t00000000\t0101A8C0\t0003\t0\t0\t600\t00000000\t0\t0\t0\n\
                     wlan0\t0001A8C0\t00000000\t0001\t0\t0\t600\t00FFFFFF\t0\t0\t0\n\
                     wlan0\t0A00000A\t0101A8C0\t0007\t0\t0\t600\tFFFFFFFF\t0\t0\t0\n";
        let routes = parse_routes(table);
        let wlan = &routes["wlan0"];
        if cfg!(target_endian = "little") {
            assert!(wlan.contains(&(AdapterSubnet::new(ip("192.168.1.0"), 24), true)));
            assert!(wlan.contains(&(AdapterSubnet::new(ip("10.0.0.10"), 32), false)));
        }
        assert_eq!(wlan.len(), 2, "the default route is left out");

        assert_eq!(kind_by_name("wwan0", |_| true), AdapterKind::Cellular);
        if cfg!(target_os = "linux") {
            assert_eq!(kind_by_name("wlp3s0", |_| true), AdapterKind::WiFi);
            assert_eq!(kind_by_name("enp4s0", |part| part == "device"), AdapterKind::Ethernet);
            assert_eq!(kind_by_name("tailscale0", |_| false), AdapterKind::Virtual);
        } else {
            assert_eq!(kind_by_name("en0", |_| false), AdapterKind::Ethernet);
            assert_eq!(kind_by_name("utun3", |_| false), AdapterKind::Virtual);
            assert_eq!(kind_by_name("bridge100", |_| false), AdapterKind::Virtual);
        }
    }
}
