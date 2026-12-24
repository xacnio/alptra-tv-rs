//! Whether the receiver is plugged in and has a driver libusb can open it through.
//! Windows: SetupAPI and the node's service (opening fails while the daemon holds it). Linux: sysfs, with the
//! node's permission standing for the driver. macOS: the I/O registry; libusb needs no driver there.

#[cfg(windows)]
use windows::core::{w, GUID};
#[cfg(windows)]
use windows::Win32::Devices::DeviceAndDriverInstallation::{
    SetupDiDestroyDeviceInfoList, SetupDiEnumDeviceInfo, SetupDiGetClassDevsW, SetupDiGetDeviceRegistryPropertyW,
    DIGCF_ALLCLASSES, DIGCF_PRESENT, HDEVINFO, SETUP_DI_REGISTRY_PROPERTY, SPDRP_DEVICEDESC, SPDRP_FRIENDLYNAME,
    SPDRP_HARDWAREID, SPDRP_SERVICE, SP_DEVINFO_DATA,
};
#[cfg(windows)]
use windows::Win32::System::Registry::{REG_MULTI_SZ, REG_SZ};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ReceiverProfile {
    pub key: &'static str,
    pub name: &'static str,
    pub vendor_id: u16,
    pub product_id: u16,
}

impl ReceiverProfile {
    pub const SUPPORTED: [ReceiverProfile; 2] = [
        ReceiverProfile {
            key: "hiremco-it9303-avl6261-rda5815m",
            name: "Hiremco / SuperDTV UDTV (IT9303 + AVL6261 + RDA5815M)",
            vendor_id: 0x048D,
            product_id: 0xF036,
        },
        ReceiverProfile {
            key: "kanky-link-it9303-avl6261-rda5815m",
            name: "Next Kanky Link (IT9303 + AVL6261 + RDA5815M)",
            vendor_id: 0x23E2,
            product_id: 0x5270,
        },
    ];

    pub fn hardware_id(&self) -> String {
        format!(r"USB\VID_{:04X}&PID_{:04X}", self.vendor_id, self.product_id)
    }

    pub fn usb_id(&self) -> String {
        format!("{:04X}:{:04X}", self.vendor_id, self.product_id)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReceiverState {
    NotFound,
    DriverRequired,
    Ready,
}

#[derive(Clone, Debug)]
pub struct ReceiverStatus {
    pub profile: ReceiverProfile,
    pub state: ReceiverState,
    pub devices: usize,
    pub device_name: Option<String>,
    pub driver: Option<String>,
}

#[cfg(windows)]
const USABLE_DRIVERS: [&str; 2] = ["WinUSB", "libusbK"];

/// The first ready receiver, else one needing its driver, else the first profile.
pub fn probe() -> ReceiverStatus {
    // ALPTRA_TV_NO_RECEIVER: a copy that acts as a device with none (a paired device tried on the receiver's PC).
    if std::env::var_os("ALPTRA_TV_NO_RECEIVER").is_some_and(|v| !v.is_empty()) {
        let profile = ReceiverProfile::SUPPORTED[0];
        return ReceiverStatus { profile, state: ReceiverState::NotFound, devices: 0, device_name: None, driver: None };
    }
    let all: Vec<ReceiverStatus> = ReceiverProfile::SUPPORTED.iter().map(probe_profile).collect();
    let pick = all
        .iter()
        .position(|s| s.state == ReceiverState::Ready)
        .or_else(|| all.iter().position(|s| s.state == ReceiverState::DriverRequired))
        .unwrap_or(0);
    all.into_iter().nth(pick).expect("two profiles")
}

#[cfg(windows)]
pub fn probe_profile(profile: &ReceiverProfile) -> ReceiverStatus {
    let mut status =
        ReceiverStatus { profile: *profile, state: ReceiverState::NotFound, devices: 0, device_name: None, driver: None };
    let wanted = profile.hardware_id().to_uppercase();
    let mut usable = false;
    unsafe {
        let Ok(set) = SetupDiGetClassDevsW(None, w!("USB"), None, DIGCF_PRESENT | DIGCF_ALLCLASSES) else {
            return status;
        };
        let mut index = 0;
        loop {
            let mut device = SP_DEVINFO_DATA {
                cbSize: std::mem::size_of::<SP_DEVINFO_DATA>() as u32,
                ClassGuid: GUID::zeroed(),
                ..Default::default()
            };
            if SetupDiEnumDeviceInfo(set, index, &mut device).is_err() {
                break;
            }
            index += 1;
            if !strings(set, &device, SPDRP_HARDWAREID).iter().any(|id| id.to_uppercase().starts_with(&wanted)) {
                continue;
            }
            status.devices += 1;
            let service = strings(set, &device, SPDRP_SERVICE).into_iter().next();
            let node_usable =
                service.as_deref().is_some_and(|s| USABLE_DRIVERS.iter().any(|d| d.eq_ignore_ascii_case(s)));
            // A composite device has a node per interface; any usable one is enough.
            if status.device_name.is_none() || (node_usable && !usable) {
                status.device_name = strings(set, &device, SPDRP_FRIENDLYNAME)
                    .into_iter()
                    .next()
                    .or_else(|| strings(set, &device, SPDRP_DEVICEDESC).into_iter().next());
                status.driver = service;
            }
            usable |= node_usable;
        }
        let _ = SetupDiDestroyDeviceInfoList(set);
    }
    status.state = match (status.devices, usable) {
        (0, _) => ReceiverState::NotFound,
        (_, true) => ReceiverState::Ready,
        _ => ReceiverState::DriverRequired,
    };
    status
}

#[cfg(windows)]
unsafe fn strings(set: HDEVINFO, device: &SP_DEVINFO_DATA, property: SETUP_DI_REGISTRY_PROPERTY) -> Vec<String> {
    let mut buffer = [0u8; 4096];
    let mut kind = 0u32;
    let mut used = 0u32;
    if SetupDiGetDeviceRegistryPropertyW(set, device, property, Some(&mut kind), Some(&mut buffer), Some(&mut used))
        .is_err()
        || (kind != REG_SZ.0 && kind != REG_MULTI_SZ.0)
    {
        return Vec::new();
    }
    let used = (used as usize).min(buffer.len()) / 2;
    let wide: Vec<u16> = buffer[..used * 2].as_chunks::<2>().0.iter().map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
    String::from_utf16_lossy(&wide).split('\0').filter(|s| !s.is_empty()).map(str::to_owned).collect()
}

/// Each matching device in sysfs; usable when its node under /dev/bus/usb can be opened for writing.
#[cfg(target_os = "linux")]
pub fn probe_profile(profile: &ReceiverProfile) -> ReceiverStatus {
    let mut status =
        ReceiverStatus { profile: *profile, state: ReceiverState::NotFound, devices: 0, device_name: None, driver: None };
    let mut usable = false;
    let read = |dir: &std::path::Path, name: &str| std::fs::read_to_string(dir.join(name)).map(|s| s.trim().to_owned());
    for entry in std::fs::read_dir("/sys/bus/usb/devices").into_iter().flatten().flatten() {
        let dir = entry.path();
        let id = |name| read(&dir, name).ok().and_then(|v| u16::from_str_radix(&v, 16).ok());
        if id("idVendor") != Some(profile.vendor_id) || id("idProduct") != Some(profile.product_id) {
            continue;
        }
        status.devices += 1;
        if status.device_name.is_none() {
            status.device_name = read(&dir, "product").ok();
        }
        let (Ok(bus), Ok(device)) = (read(&dir, "busnum"), read(&dir, "devnum")) else { continue };
        let (Ok(bus), Ok(device)) = (bus.parse::<u32>(), device.parse::<u32>()) else { continue };
        let node = format!("/dev/bus/usb/{bus:03}/{device:03}");
        usable |= std::fs::OpenOptions::new().read(true).write(true).open(node).is_ok();
    }
    status.state = match (status.devices, usable) {
        (0, _) => ReceiverState::NotFound,
        (_, true) => ReceiverState::Ready,
        _ => ReceiverState::DriverRequired,
    };
    status
}

/// Each matching device in the I/O registry's USB plane.
#[cfg(target_os = "macos")]
pub fn probe_profile(profile: &ReceiverProfile) -> ReceiverStatus {
    let mut status =
        ReceiverStatus { profile: *profile, state: ReceiverState::NotFound, devices: 0, device_name: None, driver: None };
    let Ok(out) = std::process::Command::new("ioreg").args(["-p", "IOUSB", "-l", "-w0"]).output() else { return status };
    let text = String::from_utf8_lossy(&out.stdout);
    let value = |line: &str, key: &str| {
        line.split_once(&format!("\"{key}\" = ")).and_then(|(_, v)| v.trim().parse::<u32>().ok())
    };
    let (mut vendor, mut name) = (None, None);
    for line in text.lines() {
        if line.contains("+-o ") {
            name = line.split("+-o ").nth(1).and_then(|n| n.split('@').next()).map(|n| n.trim().to_owned());
            vendor = None;
        }
        if let Some(v) = value(line, "idVendor") {
            vendor = Some(v);
        }
        if let Some(p) = value(line, "idProduct") {
            if vendor == Some(profile.vendor_id as u32) && p == profile.product_id as u32 {
                status.devices += 1;
                status.device_name = status.device_name.take().or(name.clone());
            }
        }
    }
    status.state = if status.devices > 0 { ReceiverState::Ready } else { ReceiverState::NotFound };
    status
}

/// A receiver the system opened for the app (Android's UsbManager), as vendor, product and name.
/// Desktops look at the bus themselves and never read it.
#[cfg_attr(any(windows, target_os = "linux", target_os = "macos"), allow(dead_code))]
static SYSTEM_DEVICE: std::sync::Mutex<Option<(u16, u16, String)>> = std::sync::Mutex::new(None);

pub fn set_system_device(device: Option<(u16, u16, String)>) {
    *SYSTEM_DEVICE.lock().unwrap_or_else(|e| e.into_inner()) = device;
}

/// Phones can't look at the bus themselves: only what the app was handed counts.
#[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
pub fn probe_profile(profile: &ReceiverProfile) -> ReceiverStatus {
    let mut status =
        ReceiverStatus { profile: *profile, state: ReceiverState::NotFound, devices: 0, device_name: None, driver: None };
    let device = SYSTEM_DEVICE.lock().unwrap_or_else(|e| e.into_inner()).clone();
    if let Some((vendor, product, name)) = device {
        if vendor == profile.vendor_id && product == profile.product_id {
            status.devices = 1;
            status.device_name = Some(name);
            status.state = ReceiverState::Ready;
        }
    }
    status
}
