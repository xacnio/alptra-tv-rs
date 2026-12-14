//! The device's adapters on Linux and macOS, through getifaddrs: the same answers the Windows reader gives.
//! There is no network profile here, so no adapter is Public; Linux adds the on-link routes of its main table.

use super::*;
use std::ffi::CStr;
use std::net::{Ipv4Addr, Ipv6Addr};
use std::sync::OnceLock;

#[derive(Default)]
struct State {
    by_address: HashMap<IpAddr, AdapterInfo>,
    by_index: HashMap<u32, AdapterInfo>,
    adapters: Vec<AdapterInfo>,
    read_at: Option<Instant>,
}

static STATE: OnceLock<Mutex<State>> = OnceLock::new();

fn state() -> &'static Mutex<State> {
    STATE.get_or_init(Default::default)
}

/// One interface as getifaddrs lists it, its addresses gathered.
#[derive(Debug, Default)]
struct Interface {
    name: String,
    index: u32,
    up: bool,
    loopback: bool,
    unicast: Vec<(IpAddr, i32)>,
}

/// The prefix length a netmask gives: its leading one bits.
pub(super) fn prefix_of(mask: &[u8]) -> i32 {
    let mut bits = 0;
    for byte in mask {
        if *byte == 0xff {
            bits += 8;
        } else {
            bits += byte.leading_ones() as i32;
            break;
        }
    }
    bits
}

unsafe fn address_of(address: *const libc::sockaddr) -> Option<IpAddr> {
    if address.is_null() {
        return None;
    }
    unsafe {
        match (*address).sa_family as libc::c_int {
            libc::AF_INET => {
                let v4 = &*(address as *const libc::sockaddr_in);
                Some(IpAddr::V4(Ipv4Addr::from(v4.sin_addr.s_addr.to_ne_bytes())))
            }
            libc::AF_INET6 => {
                let v6 = &*(address as *const libc::sockaddr_in6);
                Some(IpAddr::V6(Ipv6Addr::from(v6.sin6_addr.s6_addr)))
            }
            _ => None,
        }
    }
}

fn read_interfaces() -> Vec<Interface> {
    let mut list: *mut libc::ifaddrs = std::ptr::null_mut();
    if unsafe { libc::getifaddrs(&mut list) } != 0 {
        return Vec::new();
    }
    let mut all: Vec<Interface> = Vec::new();
    let mut at = list;
    unsafe {
        while !at.is_null() {
            let entry = &*at;
            at = entry.ifa_next;
            if entry.ifa_name.is_null() {
                continue;
            }
            let name = CStr::from_ptr(entry.ifa_name).to_string_lossy().into_owned();
            let flags = entry.ifa_flags as libc::c_int;
            let position = match all.iter().position(|face| face.name == name) {
                Some(position) => position,
                None => {
                    all.push(Interface {
                        index: libc::if_nametoindex(entry.ifa_name),
                        name,
                        up: flags & libc::IFF_UP != 0 && flags & libc::IFF_RUNNING != 0,
                        loopback: flags & libc::IFF_LOOPBACK != 0,
                        unicast: Vec::new(),
                    });
                    all.len() - 1
                }
            };
            let Some(address) = address_of(entry.ifa_addr) else { continue };
            let prefix = match address_of(entry.ifa_netmask) {
                Some(IpAddr::V4(mask)) if address.is_ipv4() => prefix_of(&mask.octets()),
                Some(IpAddr::V6(mask)) if address.is_ipv6() => prefix_of(&mask.octets()),
                _ => if address.is_ipv4() { 32 } else { 128 },
            };
            all[position].unicast.push((address, prefix));
        }
        libc::freeifaddrs(list);
    }
    all
}

/// What the adapter is. Linux says it in /sys (a device behind it, a wireless part); macOS only by its name:
/// enN is a port of the Mac's own, the rest (utun, bridge, awdl, ...) are virtual.
fn kind_of(face: &Interface) -> AdapterKind {
    if face.loopback {
        return AdapterKind::Loopback;
    }
    kind_by_name(&face.name, |part| {
        if cfg!(target_os = "linux") {
            std::path::Path::new("/sys/class/net").join(&face.name).join(part).exists()
        } else {
            false
        }
    })
}

/// `sys` answers whether /sys/class/net/<name>/<part> exists (always false off Linux).
pub(super) fn kind_by_name(name: &str, sys: impl Fn(&str) -> bool) -> AdapterKind {
    if name.starts_with("wwan") || name.starts_with("pdp_ip") || name.starts_with("rmnet") {
        return AdapterKind::Cellular;
    }
    if cfg!(target_os = "linux") {
        if !sys("device") {
            return AdapterKind::Virtual;
        }
        return if sys("wireless") || sys("phy80211") { AdapterKind::WiFi } else { AdapterKind::Ethernet };
    }
    let number = name.strip_prefix("en").filter(|rest| !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_digit()));
    match number {
        // en0 is the built-in Wi-Fi on Macs without an Ethernet port; either way a broadcast network.
        Some(_) => AdapterKind::Ethernet,
        None => AdapterKind::Virtual,
    }
}

/// Linux's IPv4 main table: each route's interface, prefix and whether it is on the link (no gateway).
/// Default routes and anything wider than a /8 are left out, as on Windows.
pub(super) fn parse_routes(text: &str) -> HashMap<String, Vec<(AdapterSubnet, bool)>> {
    let mut routes: HashMap<String, Vec<(AdapterSubnet, bool)>> = HashMap::new();
    for line in text.lines().skip(1) {
        let fields: Vec<&str> = line.split_whitespace().collect();
        if fields.len() < 8 {
            continue;
        }
        let hex = |text: &str| u32::from_str_radix(text, 16).ok();
        let (Some(destination), Some(gateway), Some(mask)) = (hex(fields[1]), hex(fields[2]), hex(fields[7])) else {
            continue;
        };
        // The table is in the kernel's byte order, which is the host's.
        let network = Ipv4Addr::from(destination.to_ne_bytes());
        let length = prefix_of(&mask.to_ne_bytes());
        if length < 8 || network.octets()[0] >= 224 || network.is_loopback() {
            continue;
        }
        routes.entry(fields[0].to_owned()).or_default().push((AdapterSubnet::new(IpAddr::V4(network), length), gateway == 0));
    }
    routes
}

fn read_routes() -> HashMap<String, Vec<(AdapterSubnet, bool)>> {
    if cfg!(target_os = "linux") {
        std::fs::read_to_string("/proc/net/route").map(|text| parse_routes(&text)).unwrap_or_default()
    } else {
        HashMap::new()
    }
}

/// The adapter a connection arrived on, by the local address it reached.
pub fn for_local_address(local: IpAddr) -> Option<AdapterInfo> {
    let local = unmap(local);
    if local.is_loopback() {
        return Some(AdapterInfo::loopback());
    }
    refresh(false);
    let found = lock(state()).by_address.get(&local).cloned();
    if found.is_none() {
        // An address that came up since the last read.
        refresh(true);
        return lock(state()).by_address.get(&local).cloned();
    }
    found
}

/// The adapter a datagram arrived on, by its interface index.
pub fn for_interface(index: u32) -> Option<AdapterInfo> {
    if index == 0 {
        return None;
    }
    refresh(false);
    lock(state()).by_index.get(&index).cloned()
}

/// The adapters as last read (for the Sharing page).
pub fn current() -> Vec<AdapterInfo> {
    refresh(false);
    lock(state()).adapters.clone()
}

/// Read again when asked, or when the last read is 15 seconds old: nothing tells this reader of a change.
pub fn refresh(force: bool) {
    if !force && lock(state()).read_at.is_some_and(|at| at.elapsed() < Duration::from_secs(15)) {
        return;
    }
    let routes = read_routes();
    let mut by_address = HashMap::new();
    let mut by_index = HashMap::new();
    let mut adapters = Vec::new();
    for face in read_interfaces() {
        if !face.up || face.unicast.is_empty() {
            continue;
        }
        let kind = kind_of(&face);
        let subnets: Vec<AdapterSubnet> = face
            .unicast
            .iter()
            .filter(|(address, prefix)| *prefix > 0 && *prefix < if address.is_ipv4() { 32 } else { 128 })
            .map(|&(address, prefix)| AdapterSubnet::new(address, prefix))
            .collect();
        let mut through: Vec<AdapterSubnet> = Vec::new();
        for (prefix, on_link) in routes.get(&face.name).into_iter().flatten() {
            if (*on_link || kind == AdapterKind::Virtual) && !through.contains(prefix) {
                through.push(*prefix);
            }
        }
        let info = AdapterInfo {
            name: face.name.clone(),
            kind,
            public_profile: false,
            network_name: face.name.clone(),
            subnets,
            id: face.name.clone(),
            routes: through,
            addresses: face.unicast.iter().map(|u| u.0).collect(),
        };
        for &(address, _) in &face.unicast {
            by_address.insert(address, info.clone());
        }
        if face.index > 0 {
            by_index.insert(face.index, info.clone());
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
        if !face.up || face.loopback {
            continue;
        }
        for &(address, prefix) in &face.unicast {
            if let IpAddr::V4(v4) = address {
                if prefix >= 31 {
                    continue;
                }
                let host_mask = u32::MAX >> prefix.clamp(0, 32) as u32;
                all.push(Ipv4Addr::from(u32::from(v4) | host_mask));
            }
        }
    }
    all
}
