//! Remotes: HID reports read on a thread of their own, each turned into a code as the native application
//! makes it, and resolved into single, double and triple presses and holds. A remote is known by its USB
//! identity, `hid:VVVV:PPPP`. While the shortcuts page adds a remote or teaches a button, it hears reports first.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use futures::channel::mpsc::unbounded;
use futures::StreamExt;
use gpui::Context;
use super::keys::{self, Shortcut};
use super::settings::shortcuts::Bindings;
use super::{shell, tv, AlptraApp};

pub const SINGLE: i32 = 0;
pub const DOUBLE: i32 = 1;
pub const TRIPLE: i32 = 2;
pub const HOLD: i32 = 3;

/// The wait for another press of the same button.
const MULTI_PRESS_MS: u64 = 340;
/// Held this long, a button with a hold binding answers as held.
const HOLD_MS: u64 = 480;
/// Reports closer than this are the remote repeating a held button.
const REPEAT_GAP_MS: u64 = 170;
/// For a remote that sends releases: the first repeat, then from slow to fast.
const REPEAT_DELAY_MS: u64 = 350;
const REPEAT_SLOW_MS: f64 = 240.;
const REPEAT_FAST_MS: f64 = 40.;

#[cfg_attr(not(any(windows, target_os = "linux")), allow(dead_code))]
enum Heard {
    Report { device: String, code: u32, at: u64 },
    Devices,
}

/// The remotes plugged in now, by id and name; kept by the reader.
static CONNECTED: Mutex<Option<HashMap<String, String>>> = Mutex::new(None);

fn clock() -> u64 {
    static START: OnceLock<Instant> = OnceLock::new();
    START.get_or_init(Instant::now).elapsed().as_millis() as u64
}

/// The remotes plugged in now, by id and the name the system gives them.
pub fn connected() -> HashMap<String, String> {
    let mut known = CONNECTED.lock().unwrap_or_else(|e| e.into_inner());
    known.get_or_insert_with(reader::list_devices).clone()
}

/// The native application's code for a report: FNV-1a over its bytes, 0 for a release.
#[cfg_attr(not(any(windows, target_os = "linux")), allow(dead_code))]
pub fn report_code(data: &[u8]) -> u32 {
    let mut hash: u32 = 2166136261;
    let mut payload = false;
    for (i, byte) in data.iter().enumerate() {
        if *byte != 0 && (i > 0 || data.len() == 1) {
            payload = true;
        }
        hash = (hash ^ u32::from(*byte)).wrapping_mul(16777619);
    }
    if !payload {
        0
    } else if hash != 0 {
        hash
    } else {
        1
    }
}

/// The codes bound on each remote, by gesture.
type Bound = HashMap<(String, u32), Vec<(i32, Shortcut)>>;

#[derive(Default)]
struct Resolver {
    bound: Bound,
    sends_release: HashSet<String>,
    held: Option<(String, u32)>,
    held_since: u64,
    device_repeats: bool,
    repeat_serial: u64,
    pending: Option<(String, u32)>,
    count: u32,
    first: u64,
    last: u64,
    done: bool,
    gesture_serial: u64,
}

impl Resolver {
    fn has_gestures(&self, device: &str, code: u32) -> bool {
        self.bound.get(&(device.to_owned(), code)).is_some_and(|b| b.iter().any(|(g, _)| *g != SINGLE))
    }

    fn action(&self, device: &str, code: u32, gesture: i32) -> Option<Shortcut> {
        self.bound.get(&(device.to_owned(), code))?.iter().find(|(g, _)| *g == gesture).map(|(_, a)| *a)
    }

    /// Closes the press being counted: what it fires, as (device, code, gesture) presses.
    fn flush(&mut self) -> Vec<(String, u32, i32)> {
        self.gesture_serial += 1;
        let (Some((device, code)), count, done) = (self.pending.take(), self.count, self.done) else { return Vec::new() };
        self.count = 0;
        self.done = false;
        if done {
            return Vec::new();
        }
        let gesture = match count {
            0 | 1 => SINGLE,
            2 => DOUBLE,
            _ => TRIPLE,
        };
        // A count with nothing bound falls back to single presses, so a quick double tap is not lost.
        if self.action(&device, code, gesture).is_none() && self.action(&device, code, SINGLE).is_some() {
            return (0..count).map(|_| (device.clone(), code, SINGLE)).collect();
        }
        vec![(device, code, gesture)]
    }
}

thread_local! {
    static RESOLVER: RefCell<Resolver> = RefCell::new(Resolver::default());
}

impl AlptraApp {
    /// Starts the reader and reads the bindings; once, at start.
    pub(super) fn start_remote_input(&mut self, cx: &mut Context<Self>) {
        let (sender, mut heard) = unbounded();
        if let Err(e) = std::thread::Builder::new().name("remote-input".into()).spawn(move || reader::read_reports(sender)) {
            log::warn!("remote: reader not started: {e}");
            return;
        }
        cx.spawn(async move |this, cx| {
            while let Some(item) = heard.next().await {
                if this.update(cx, |app, cx| app.remote_heard(item, cx)).is_err() {
                    break;
                }
            }
        })
        .detach();
        self.reload_remote_bindings(cx);
    }

    /// The remote codes are read again after the shortcuts change.
    pub(super) fn reload_remote_bindings(&mut self, cx: &mut Context<Self>) {
        tv::work(cx, Bindings::load, |_, loaded, _| match loaded {
            Ok(map) => RESOLVER.with(|r| r.borrow_mut().bound = map.remote_codes()),
            Err(e) => log::info!("remote: bindings not read: {e}"),
        });
    }

    fn remote_heard(&mut self, item: Heard, cx: &mut Context<Self>) {
        let (device, code, now) = match item {
            Heard::Devices => {
                if let Some(view) = self.settings_view() {
                    view.update(cx, |_, cx| cx.notify());
                }
                return;
            }
            Heard::Report { device, code, at } => (device, code, at),
        };
        if code == 0 {
            // A release: the remote sends them, which the repeat below depends on.
            RESOLVER.with(|r| {
                let mut r = r.borrow_mut();
                r.sends_release.insert(device);
                r.held = None;
                r.repeat_serial += 1;
            });
            return;
        }
        if let Some(view) = self.settings_view() {
            let (claim_device, claim_code) = (device.clone(), code);
            if view.update(cx, |view, cx| view.remote_claim(&claim_device, claim_code, cx)) {
                return;
            }
        }

        let mut fire: Vec<(String, u32, i32, bool)> = Vec::new();
        let mut repeat_after = None;
        let mut flush_after = None;
        RESOLVER.with(|r| {
            let mut r = r.borrow_mut();
            let key = (device.clone(), code);
            if !r.has_gestures(&device, code) {
                // Nothing pending outlives a press of another button, so the order of presses holds.
                if r.pending.as_ref().is_some_and(|p| *p != key) {
                    fire.extend(r.flush().into_iter().map(|(d, c, g)| (d, c, g, false)));
                }
                let repeat = r.held.as_ref() == Some(&key);
                r.repeat_serial += 1;
                if repeat {
                    // The remote repeats by itself; the timer stands down.
                    r.device_repeats = true;
                } else {
                    r.held = Some(key);
                    r.held_since = now;
                    r.device_repeats = false;
                    if r.sends_release.contains(&device) {
                        repeat_after = Some((r.repeat_serial, REPEAT_DELAY_MS));
                    }
                }
                fire.push((device.clone(), code, SINGLE, repeat));
                return;
            }
            r.held = None;
            r.repeat_serial += 1;
            if r.pending.as_ref() == Some(&key) {
                // Same button: the remote has no key-up, so the interval tells a repeat from a new press.
                let repeat = now.saturating_sub(r.last) < REPEAT_GAP_MS;
                r.last = now;
                if repeat {
                    if !r.done && r.action(&device, code, HOLD).is_some() && now.saturating_sub(r.first) >= HOLD_MS {
                        r.done = true;
                        r.gesture_serial += 1;
                        fire.push((device.clone(), code, HOLD, false));
                        return;
                    }
                } else {
                    r.count += 1;
                    r.first = now;
                }
            } else {
                if r.pending.is_some() {
                    fire.extend(r.flush().into_iter().map(|(d, c, g)| (d, c, g, false)));
                }
                r.pending = Some(key);
                r.count = 1;
                r.first = now;
                r.last = now;
                r.done = false;
            }
            if !r.done {
                r.gesture_serial += 1;
                flush_after = Some(r.gesture_serial);
            }
        });
        for (device, code, gesture, repeat) in fire {
            self.remote_pressed(&device, code, gesture, repeat, cx);
        }
        if let Some(serial) = flush_after {
            tv::after(cx, Duration::from_millis(MULTI_PRESS_MS), move |app, cx| {
                let fire = RESOLVER.with(|r| {
                    let mut r = r.borrow_mut();
                    if r.gesture_serial == serial { r.flush() } else { Vec::new() }
                });
                for (device, code, gesture) in fire {
                    app.remote_pressed(&device, code, gesture, false, cx);
                }
            });
        }
        if let Some((serial, wait)) = repeat_after {
            self.remote_repeat_in(serial, wait, cx);
        }
    }

    /// A held button of a remote that sends releases repeats, faster the longer it is held.
    fn remote_repeat_in(&mut self, serial: u64, wait: u64, cx: &mut Context<Self>) {
        tv::after(cx, Duration::from_millis(wait), move |app, cx| {
            let held = RESOLVER.with(|r| {
                let r = r.borrow();
                let held = clock().saturating_sub(r.held_since);
                (r.repeat_serial == serial && !r.device_repeats && held <= 20_000).then(|| (r.held.clone(), held))
            });
            let Some((Some((device, code)), held)) = held else { return };
            app.remote_pressed(&device, code, SINGLE, true, cx);
            let eased = ((held as f64 - 120.) / 880.).clamp(0., 1.);
            let eased = eased * eased * (3. - 2. * eased);
            let next = REPEAT_SLOW_MS - (REPEAT_SLOW_MS - REPEAT_FAST_MS) * eased;
            app.remote_repeat_in(serial, next as u64, cx);
        });
    }

    fn remote_pressed(&mut self, device: &str, code: u32, gesture: i32, repeat: bool, cx: &mut Context<Self>) {
        let Some(action) = RESOLVER.with(|r| r.borrow().action(device, code, gesture)) else { return };
        if repeat && !keys::repeats(action) {
            return;
        }
        if !repeat {
            log::info!("remote {device} {code:08X} gesture {gesture}: {action:?}");
        }
        // After this update: the action runs with the window.
        cx.defer(move |cx| shell::with_window(cx, move |app, window, cx| app.run_remote(action, repeat, window, cx)));
    }
}

/// Raw Input on a message-only window of its own.
#[cfg(windows)]
mod reader {
    use std::cell::RefCell;
    use std::collections::HashMap;

    use futures::channel::mpsc::UnboundedSender;
    use windows::core::{w, PCWSTR};
    use windows::Win32::Devices::DeviceAndDriverInstallation::{
        CM_Get_DevNode_Registry_PropertyW, CM_Get_Parent, CM_Locate_DevNodeW, CM_DRP_DEVICEDESC, CM_DRP_FRIENDLYNAME,
        CM_LOCATE_DEVNODE_NORMAL, CR_SUCCESS,
    };
    use windows::Win32::Devices::HumanInterfaceDevice::HidD_GetProductString;
    use windows::Win32::Foundation::{CloseHandle, HANDLE, HWND, LPARAM, LRESULT, WPARAM};
    use windows::Win32::Storage::FileSystem::{CreateFileW, FILE_FLAGS_AND_ATTRIBUTES, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING};
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::UI::Input::{
        GetRawInputData, GetRawInputDeviceInfoW, GetRawInputDeviceList, RegisterRawInputDevices, HRAWINPUT, RAWINPUTDEVICE,
        RAWINPUTDEVICELIST, RAWINPUTHEADER, RIDEV_DEVNOTIFY, RIDEV_EXCLUDE, RIDEV_INPUTSINK, RIDEV_PAGEONLY, RIDI_DEVICEINFO,
        RIDI_DEVICENAME, RID_DEVICE_INFO, RID_INPUT, RIM_TYPEHID,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DefWindowProcW, DispatchMessageW, GetMessageW, RegisterClassExW, HWND_MESSAGE, MSG, WM_INPUT,
        WM_INPUT_DEVICE_CHANGE, WNDCLASSEXW,
    };


    use super::{clock, report_code, Heard, CONNECTED};

    thread_local! {
        static SENDER: RefCell<Option<UnboundedSender<Heard>>> = const { RefCell::new(None) };
        static IDS: RefCell<HashMap<isize, String>> = RefCell::new(HashMap::new());
    }

    pub(super) fn read_reports(sender: UnboundedSender<Heard>) {
        clock();
        SENDER.with(|s| *s.borrow_mut() = Some(sender));
        unsafe {
            let Ok(module) = GetModuleHandleW(None) else { return };
            let class = WNDCLASSEXW {
                cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
                lpfnWndProc: Some(on_message),
                hInstance: module.into(),
                lpszClassName: w!("AlptraRemoteInput"),
                ..Default::default()
            };
            RegisterClassExW(&class);
            let hwnd = match CreateWindowExW(
                Default::default(),
                w!("AlptraRemoteInput"),
                w!(""),
                Default::default(),
                0,
                0,
                0,
                0,
                Some(HWND_MESSAGE),
                None,
                Some(module.into()),
                None,
            ) {
                Ok(hwnd) => hwnd,
                Err(e) => {
                    log::warn!("remote: no window for raw input: {e}");
                    return;
                }
            };
            // The Generic Desktop and Consumer Control pages, as the native application listens to, but not the
            // mouse and keyboard, which would bring a report with every movement.
            let listen = RIDEV_PAGEONLY | RIDEV_INPUTSINK | RIDEV_DEVNOTIFY;
            let devices = [
                RAWINPUTDEVICE { usUsagePage: 0x01, usUsage: 0, dwFlags: listen, hwndTarget: hwnd },
                RAWINPUTDEVICE { usUsagePage: 0x01, usUsage: 0x02, dwFlags: RIDEV_EXCLUDE, hwndTarget: HWND::default() },
                RAWINPUTDEVICE { usUsagePage: 0x01, usUsage: 0x06, dwFlags: RIDEV_EXCLUDE, hwndTarget: HWND::default() },
                RAWINPUTDEVICE { usUsagePage: 0x0C, usUsage: 0, dwFlags: listen, hwndTarget: hwnd },
            ];
            match RegisterRawInputDevices(&devices, std::mem::size_of::<RAWINPUTDEVICE>() as u32) {
                Ok(()) => log::info!("remote: raw input registered"),
                Err(e) => {
                    log::warn!("remote: raw input not registered: {e}");
                    return;
                }
            }
            let mut msg = MSG::default();
            while GetMessageW(&mut msg, None, 0, 0).as_bool() {
                DispatchMessageW(&msg);
            }
        }
    }

    fn send(item: Heard) {
        SENDER.with(|s| {
            if let Some(sender) = s.borrow().as_ref() {
                let _ = sender.unbounded_send(item);
            }
        });
    }

    unsafe extern "system" fn on_message(hwnd: HWND, message: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
        match message {
            WM_INPUT => {
                read_input(HRAWINPUT(lparam.0 as *mut _));
            }
            WM_INPUT_DEVICE_CHANGE => {
                let devices = list_devices();
                *CONNECTED.lock().unwrap_or_else(|e| e.into_inner()) = Some(devices);
                send(Heard::Devices);
            }
            _ => {}
        }
        unsafe { DefWindowProcW(hwnd, message, wparam, lparam) }
    }

    fn read_input(input: HRAWINPUT) {
        let header = std::mem::size_of::<RAWINPUTHEADER>() as u32;
        let mut size = 0u32;
        unsafe {
            if GetRawInputData(input, RID_INPUT, None, &mut size, header) != 0 || size == 0 {
                return;
            }
            // u64 words keep the header aligned.
            let mut buffer = vec![0u64; (size as usize).div_ceil(8)];
            if GetRawInputData(input, RID_INPUT, Some(buffer.as_mut_ptr().cast()), &mut size, header) != size {
                return;
            }
            let bytes = std::slice::from_raw_parts(buffer.as_ptr().cast::<u8>(), size as usize);
            let head = &*(buffer.as_ptr().cast::<RAWINPUTHEADER>());
            if head.dwType != RIM_TYPEHID.0 {
                return;
            }
            let at = header as usize;
            let word = |i: usize| bytes.get(i..i + 4).map_or(0, |b| u32::from_le_bytes([b[0], b[1], b[2], b[3]])) as usize;
            let (report_size, reports) = (word(at), word(at + 4));
            if report_size < 2 {
                return;
            }
            let handle = head.hDevice.0 as isize;
            let device = IDS.with(|ids| {
                ids.borrow_mut()
                    .entry(handle)
                    .or_insert_with(|| device_id(head.hDevice).unwrap_or_else(|| "hid:0000:0000".to_owned()))
                    .clone()
            });
            let now = clock();
            for i in 0..reports {
                let start = at + 8 + i * report_size;
                let Some(data) = bytes.get(start..start + report_size) else { break };
                send(Heard::Report { device: device.clone(), code: report_code(data), at: now });
            }
        }
    }

    fn device_id(device: HANDLE) -> Option<String> {
        let mut info = RID_DEVICE_INFO { cbSize: std::mem::size_of::<RID_DEVICE_INFO>() as u32, ..Default::default() };
        let mut size = info.cbSize;
        let read = unsafe { GetRawInputDeviceInfoW(Some(device), RIDI_DEVICEINFO, Some((&raw mut info).cast()), &mut size) };
        if read as i32 <= 0 || info.dwType != RIM_TYPEHID {
            return None;
        }
        let hid = unsafe { info.Anonymous.hid };
        Some(format!("hid:{:04X}:{:04X}", hid.dwVendorId, hid.dwProductId))
    }

    pub(super) fn list_devices() -> HashMap<String, String> {
        let mut devices = HashMap::new();
        let entry = std::mem::size_of::<RAWINPUTDEVICELIST>() as u32;
        let mut count = 0u32;
        unsafe {
            if GetRawInputDeviceList(None, &mut count, entry) != 0 || count == 0 {
                return devices;
            }
            let mut list = vec![RAWINPUTDEVICELIST::default(); count as usize];
            let got = GetRawInputDeviceList(Some(list.as_mut_ptr()), &mut count, entry);
            if got == u32::MAX {
                return devices;
            }
            list.truncate(got as usize);
            for item in list.iter().filter(|d| d.dwType == RIM_TYPEHID) {
                let Some(id) = device_id(item.hDevice) else { continue };
                let name = device_name(item.hDevice).unwrap_or_default();
                let saved: &mut String = devices.entry(id).or_default();
                if saved.is_empty() {
                    *saved = name;
                }
            }
        }
        devices
    }

    fn generic_name(name: &str) -> bool {
        let lower = name.to_lowercase();
        name.trim().is_empty() || ["hid", "usb", "bluetooth", "giriş", "input"].iter().any(|w| lower.contains(w))
    }

    fn wide_text(buffer: &[u16]) -> String {
        let end = buffer.iter().position(|c| *c == 0).unwrap_or(buffer.len());
        String::from_utf16_lossy(&buffer[..end])
    }

    /// A useful name: Bluetooth product strings are often empty, so the device tree is followed up from the HID
    /// node; a USB remote usually names itself in its product string.
    fn device_name(device: HANDLE) -> Option<String> {
        let mut path = vec![0u16; 1024];
        let mut size = path.len() as u32;
        if unsafe { GetRawInputDeviceInfoW(Some(device), RIDI_DEVICENAME, Some(path.as_mut_ptr().cast()), &mut size) } == u32::MAX {
            return None;
        }
        let path_text = wide_text(&path);
        if path_text.is_empty() {
            return None;
        }
        let mut instance = path_text.strip_prefix(r"\\?\").unwrap_or(&path_text).to_owned();
        if let Some(class) = instance.rfind("#{") {
            instance.truncate(class);
        }
        let instance = instance.replace('#', "\\");
        let mut descriptive = None;
        let wide: Vec<u16> = instance.encode_utf16().chain([0]).collect();
        let mut node = 0u32;
        if !instance.is_empty() && unsafe { CM_Locate_DevNodeW(&mut node, PCWSTR(wide.as_ptr()), CM_LOCATE_DEVNODE_NORMAL) } == CR_SUCCESS {
            for _ in 0..4 {
                if node == 0 {
                    break;
                }
                if let Some(friendly) = node_property(node, CM_DRP_FRIENDLYNAME).filter(|n| !generic_name(n)) {
                    return Some(friendly);
                }
                if descriptive.is_none() {
                    descriptive = node_property(node, CM_DRP_DEVICEDESC).filter(|n| !generic_name(n));
                }
                let mut parent = 0u32;
                if unsafe { CM_Get_Parent(&mut parent, node, 0) } != CR_SUCCESS {
                    break;
                }
                node = parent;
            }
        }
        let wide_path: Vec<u16> = path_text.encode_utf16().chain([0]).collect();
        if let Ok(file) = unsafe {
            CreateFileW(
                PCWSTR(wide_path.as_ptr()),
                0,
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                None,
                OPEN_EXISTING,
                FILE_FLAGS_AND_ATTRIBUTES(0),
                None,
            )
        } {
            let mut product = vec![0u16; 128];
            let named = unsafe { HidD_GetProductString(file, product.as_mut_ptr().cast(), (product.len() * 2) as u32) };
            let _ = unsafe { CloseHandle(file) };
            let text = wide_text(&product);
            if named && !text.is_empty() {
                return Some(text);
            }
        }
        descriptive
    }

    fn node_property(node: u32, property: u32) -> Option<String> {
        let mut value = vec![0u16; 256];
        let mut bytes = (value.len() * 2) as u32;
        let read = unsafe { CM_Get_DevNode_Registry_PropertyW(node, property, None, Some(value.as_mut_ptr().cast()), &mut bytes, 0) };
        let text = wide_text(&value);
        (read == CR_SUCCESS && !text.is_empty()).then_some(text)
    }
}

/// hidraw nodes, each read on a thread of its own; the list is looked at again every few seconds for remotes
/// plugged in or out. A node the user may not open (no udev rule for it) is passed over.
#[cfg(target_os = "linux")]
mod reader {
    use std::collections::{HashMap, HashSet};
    use std::io::Read;
    use std::path::Path;
    use std::time::Duration;

    use futures::channel::mpsc::UnboundedSender;

    use super::{clock, report_code, Heard, CONNECTED};

    /// What a node is: its identity, its name, and which reports to hear.
    struct Node {
        id: String,
        name: String,
        listen: Listen,
    }

    #[derive(Clone)]
    enum Listen {
        /// Numbered reports: those of the collections heard.
        Ids(HashSet<u8>),
        /// One unnumbered report, heard.
        All,
    }

    /// `HID_ID=0003:0000VVVV:0000PPPP` and `HID_NAME=...` from the node's uevent.
    fn describe(node: &Path) -> Option<Node> {
        let uevent = std::fs::read_to_string(node.join("device/uevent")).ok()?;
        let field = |key: &str| uevent.lines().find_map(|l| l.strip_prefix(key)).map(str::to_owned);
        let ids: Vec<String> = field("HID_ID=")?.split(':').map(str::to_owned).collect();
        let hex = |s: &String| u32::from_str_radix(s, 16).ok();
        let (vendor, product) = (hex(ids.get(1)?)?, hex(ids.get(2)?)?);
        let descriptor = std::fs::read(node.join("device/report_descriptor")).ok()?;
        Some(Node {
            id: format!("hid:{:04X}:{:04X}", vendor & 0xFFFF, product & 0xFFFF),
            name: field("HID_NAME=").unwrap_or_default(),
            listen: listen(&descriptor)?,
        })
    }

    /// The reports of top-level collections on the Generic Desktop and Consumer pages, mice and keyboards
    /// left out as on Windows; None when the node has none of them.
    fn listen(descriptor: &[u8]) -> Option<Listen> {
        let (mut page, mut usage, mut depth) = (0u32, 0u32, 0u32);
        let mut heard_collection = false;
        let mut current_heard = false;
        let mut ids = HashSet::new();
        let mut numbered = false;
        let mut at = 0;
        while at < descriptor.len() {
            let prefix = descriptor[at];
            if prefix == 0xFE {
                at += 3 + descriptor.get(at + 1).copied().unwrap_or(0) as usize;
                continue;
            }
            let size = match prefix & 3 {
                3 => 4,
                n => n as usize,
            };
            let data = descriptor.get(at + 1..at + 1 + size).unwrap_or(&[]);
            let value = data.iter().rev().fold(0u32, |v, b| (v << 8) | u32::from(*b));
            match (prefix >> 2) & 3 {
                1 if prefix >> 4 == 0 => page = value,
                1 if prefix >> 4 == 8 => {
                    numbered = true;
                    if current_heard {
                        ids.insert(value as u8);
                    }
                }
                2 if prefix >> 4 == 0 => usage = if size == 4 { value & 0xFFFF } else { value },
                0 if prefix >> 4 == 0xA => {
                    if depth == 0 {
                        current_heard = (page == 0x01 && usage != 0x02 && usage != 0x06) || page == 0x0C;
                        heard_collection |= current_heard;
                    }
                    depth += 1;
                }
                0 if prefix >> 4 == 0xC => depth = depth.saturating_sub(1),
                _ => {}
            }
            at += 1 + size;
        }
        match (heard_collection, numbered) {
            (false, _) => None,
            (true, true) => Some(Listen::Ids(ids)),
            (true, false) => Some(Listen::All),
        }
    }

    fn nodes() -> HashMap<String, Node> {
        let Ok(entries) = std::fs::read_dir("/sys/class/hidraw") else { return HashMap::new() };
        entries
            .flatten()
            .filter_map(|entry| Some((entry.file_name().to_string_lossy().into_owned(), describe(&entry.path())?)))
            .collect()
    }

    pub(super) fn list_devices() -> HashMap<String, String> {
        let mut devices = HashMap::new();
        for node in nodes().into_values() {
            let name: &mut String = devices.entry(node.id).or_default();
            if name.is_empty() {
                *name = node.name;
            }
        }
        devices
    }

    fn read_node(path: String, id: String, listen: Listen, sender: UnboundedSender<Heard>) {
        let mut file = match std::fs::File::open(&path) {
            Ok(file) => file,
            Err(e) => {
                log::info!("remote: {path} not opened: {e}");
                return;
            }
        };
        let mut buffer = [0u8; 256];
        while let Ok(read) = file.read(&mut buffer) {
            if read == 0 {
                break;
            }
            let report = &buffer[..read];
            // Windows gives each report with its number first, 0 when unnumbered; the codes are made the same.
            let code = match &listen {
                Listen::Ids(ids) if ids.contains(&report[0]) => report_code(report),
                Listen::Ids(_) => continue,
                Listen::All => report_code(&[&[0u8][..], report].concat()),
            };
            if sender.unbounded_send(Heard::Report { device: id.clone(), code, at: clock() }).is_err() {
                break;
            }
        }
    }

    pub(super) fn read_reports(sender: UnboundedSender<Heard>) {
        clock();
        let mut reading: HashSet<String> = HashSet::new();
        let mut known: Option<HashMap<String, String>> = None;
        loop {
            let found = nodes();
            reading.retain(|name| found.contains_key(name));
            for (name, node) in &found {
                if !reading.insert(name.clone()) {
                    continue;
                }
                let (path, id, listen, sender) = (format!("/dev/{name}"), node.id.clone(), node.listen.clone(), sender.clone());
                let _ = std::thread::Builder::new().name("remote-node".into()).spawn(move || read_node(path, id, listen, sender));
            }
            let devices = list_devices();
            if known.as_ref() != Some(&devices) {
                *CONNECTED.lock().unwrap_or_else(|e| e.into_inner()) = Some(devices.clone());
                if known.is_some() && sender.unbounded_send(Heard::Devices).is_err() {
                    return;
                }
                known = Some(devices);
            }
            if sender.is_closed() {
                return;
            }
            std::thread::sleep(Duration::from_secs(2));
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn keyboards_are_left_out_and_consumer_keys_heard() {
            // Keyboard collection (report 1), then a consumer control collection (report 2).
            let descriptor = [
                0x05, 0x01, 0x09, 0x06, 0xA1, 0x01, 0x85, 0x01, 0xC0, //
                0x05, 0x0C, 0x09, 0x01, 0xA1, 0x01, 0x85, 0x02, 0xC0,
            ];
            match listen(&descriptor) {
                Some(Listen::Ids(ids)) => assert_eq!(ids, HashSet::from([2])),
                _ => panic!("numbered consumer reports expected"),
            }
            assert!(listen(&[0x05, 0x01, 0x09, 0x02, 0xA1, 0x01, 0xC0]).is_none());
        }
    }
}

/// No reader here yet.
#[cfg(not(any(windows, target_os = "linux")))]
mod reader {
    use std::collections::HashMap;

    use futures::channel::mpsc::UnboundedSender;

    use super::Heard;

    pub(super) fn read_reports(_: UnboundedSender<Heard>) {}

    pub(super) fn list_devices() -> HashMap<String, String> {
        HashMap::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_release_has_no_code() {
        assert_eq!(report_code(&[1, 0, 0]), 0);
        assert_eq!(report_code(&[0]), 0);
        assert_ne!(report_code(&[1, 0x41, 0]), 0);
        assert_ne!(report_code(&[1, 0x41, 0]), report_code(&[1, 0x42, 0]));
    }
}
