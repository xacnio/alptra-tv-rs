//! The notification area icon: a tool tip saying what the program is doing,
//! the window back on a click, and the program's own menu on a right click (the desktop's menu on Linux).

/// What the icon, its menu or another start of the program asks of the window.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Command {
    /// The window back, playing again.
    Show,
    Recordings,
    StopRecording,
    Exit,
    /// The menu at the pointer, in physical screen pixels.
    #[cfg_attr(not(windows), allow(dead_code))]
    TrayMenu(i32, i32),
}

const ICON: &[u8] = include_bytes!("../../assets/alptra-icon.ico");
const ICON_SIDE: u32 = 32;

/// The program's icon as pixels, at the size the notification area draws it.
fn base_image() -> Option<image::RgbaImage> {
    let icon = image::load_from_memory_with_format(ICON, image::ImageFormat::Ico).ok()?.into_rgba8();
    Some(image::imageops::resize(&icon, ICON_SIDE, ICON_SIDE, image::imageops::FilterType::Lanczos3))
}

/// A dot in a bottom corner with a dark ring round it, smoothed at its edges.
fn draw_dot(picture: &mut image::RgbaImage, right: bool, colour: [u8; 3]) {
    let (w, h) = picture.dimensions();
    let radius = w.min(h) as f32 * 0.15;
    let ring = radius + 1.4;
    let cx = if right { w as f32 - ring } else { ring };
    let cy = h as f32 - ring;
    for y in 0..h {
        for x in 0..w {
            let d = ((x as f32 + 0.5 - cx).powi(2) + (y as f32 + 0.5 - cy).powi(2)).sqrt();
            let cover = |edge: f32| (edge - d + 0.5).clamp(0., 1.);
            let (outer, inner) = (cover(ring), cover(radius));
            if outer <= 0. {
                continue;
            }
            let ground = picture.get_pixel(x, y).0;
            let mix = |from: u8, to: u8, share: f32| (from as f32 + (to as f32 - from as f32) * share).round() as u8;
            // The ring is the navy of the logo, so the dot stands apart on light and dark taskbars alike.
            let ringed = [mix(ground[0], 10, outer), mix(ground[1], 19, outer), mix(ground[2], 54, outer)];
            let pixel = [mix(ringed[0], colour[0], inner), mix(ringed[1], colour[1], inner), mix(ringed[2], colour[2], inner)];
            let alpha = (ground[3] as f32).max(outer * 255.).round() as u8;
            picture.put_pixel(x, y, image::Rgba([pixel[0], pixel[1], pixel[2], alpha]));
        }
    }
}

#[cfg(windows)]
pub use windows_tray::*;
#[cfg(target_os = "linux")]
pub use linux_tray::*;
#[cfg(target_os = "macos")]
pub use mac_tray::*;

/// The icon through the shell's notification area.
#[cfg(windows)]
mod windows_tray {
    use std::cell::{Cell, RefCell};

    use futures::channel::mpsc::UnboundedSender;
    use tray_icon::{Icon, MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent};

    use super::{base_image, draw_dot, Command, ICON_SIDE};

    thread_local! {
        static TRAY: RefCell<Option<TrayIcon>> = const { RefCell::new(None) };
        /// The icon's current marks: recording, and the receiver in use by the network.
        static BADGES: Cell<(bool, bool)> = const { Cell::new((false, false)) };
    }

    /// The icon with its marks: red at the bottom right while recording, sky at the bottom left while a device
    /// on the network watches through the receiver.
    fn badged_icon(recording: bool, in_use: bool) -> Option<Icon> {
        let mut picture = base_image()?;
        if in_use {
            draw_dot(&mut picture, false, [56, 189, 248]);
        }
        if recording {
            draw_dot(&mut picture, true, [239, 68, 68]);
        }
        Icon::from_rgba(picture.into_raw(), ICON_SIDE, ICON_SIDE).ok()
    }

    /// Puts the marks on the icon when they changed.
    pub fn set_badges(recording: bool, in_use: bool) {
        if BADGES.get() == (recording, in_use) {
            return;
        }
        BADGES.set((recording, in_use));
        let icon = if recording || in_use { badged_icon(recording, in_use) } else { Icon::from_resource(1, None).ok() };
        let Some(icon) = icon else { return };
        TRAY.with(|tray| {
            if let Some(tray) = tray.borrow().as_ref() {
                let _ = tray.set_icon(Some(icon));
            }
        });
    }

    /// Puts the icon up; false when the notification area refused it.
    pub fn init(sender: UnboundedSender<Command>) -> bool {
        let icon = match Icon::from_resource(1, None) {
            Ok(icon) => icon,
            Err(e) => {
                log::info!("tray icon unavailable: {e}");
                return false;
            }
        };
        let clicks = sender.clone();
        TrayIconEvent::set_event_handler(Some(move |event: TrayIconEvent| {
            let command = match event {
                TrayIconEvent::Click { button: MouseButton::Left, button_state: MouseButtonState::Up, .. }
                | TrayIconEvent::DoubleClick { button: MouseButton::Left, .. } => Some(Command::Show),
                TrayIconEvent::Click { button: MouseButton::Right, button_state: MouseButtonState::Up, position, .. } => {
                    Some(Command::TrayMenu(position.x as i32, position.y as i32))
                }
                _ => None,
            };
            if let Some(command) = command {
                let _ = clicks.unbounded_send(command);
            }
        }));
        drop(sender);
        let built = TrayIconBuilder::new()
            .with_id("main")
            .with_tooltip("Alptra TV")
            .with_icon(icon)
            .build();
        match built {
            Ok(tray) => {
                TRAY.with(|slot| *slot.borrow_mut() = Some(tray));
                true
            }
            Err(e) => {
                log::info!("tray icon unavailable: {e}");
                false
            }
        }
    }

    /// Whether the icon is up, so the program can go on with its window closed.
    pub fn has_tray() -> bool {
        TRAY.with(|tray| tray.borrow().is_some())
    }

    pub fn set_tip(tip: &str) {
        TRAY.with(|tray| {
            if let Some(tray) = tray.borrow().as_ref() {
                let _ = tray.set_tooltip(Some(tip));
            }
        });
    }

    /// A notification from the icon, shown by Windows beside it.
    pub fn balloon(title: &str, text: &str) {
        use windows::Win32::Foundation::HWND;
        use windows::Win32::UI::Shell::{Shell_NotifyIconW, NIF_INFO, NIIF_INFO, NIM_MODIFY, NOTIFYICONDATAW};

        let Some(hwnd) = TRAY.with(|tray| tray.borrow().as_ref().map(|tray| tray.window_handle() as isize)) else {
            log::info!("tray balloon with no icon: {title}: {text}");
            return;
        };
        let mut data = NOTIFYICONDATAW {
            cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: HWND(hwnd as *mut _),
            // The library numbers its icons from one, and this is the only one.
            uID: 1,
            uFlags: NIF_INFO,
            dwInfoFlags: NIIF_INFO,
            ..Default::default()
        };
        let fill = |into: &mut [u16], from: &str| {
            let room = into.len() - 1;
            for (slot, unit) in into.iter_mut().take(room).zip(from.encode_utf16()) {
                *slot = unit;
            }
        };
        fill(&mut data.szInfoTitle, title);
        fill(&mut data.szInfo, text);
        if !unsafe { Shell_NotifyIconW(NIM_MODIFY, &data) }.as_bool() {
            log::info!("tray balloon refused: {title}: {text}");
        }
    }

    /// A yes-or-no question in a message box of its own; true for yes.
    pub fn ask(title: &str, text: &str) -> bool {
        use windows::core::PCWSTR;
        use windows::Win32::UI::WindowsAndMessaging::{MessageBoxW, IDYES, MB_ICONQUESTION, MB_YESNO};

        let wide = |text: &str| -> Vec<u16> { text.encode_utf16().chain(std::iter::once(0)).collect() };
        let (title, text) = (wide(title), wide(text));
        unsafe { MessageBoxW(None, PCWSTR(text.as_ptr()), PCWSTR(title.as_ptr()), MB_YESNO | MB_ICONQUESTION) == IDYES }
    }

    /// The icon taken down before the process ends, or Windows keeps a ghost of it.
    pub fn remove() {
        TRAY.with(|tray| tray.borrow_mut().take());
    }
}

/// The icon as a StatusNotifierItem over D-Bus; the desktop draws its menu, as Wayland does not let the app
/// place a window at the pointer.
#[cfg(target_os = "linux")]
mod linux_tray {
    use std::cell::{Cell, RefCell};

    use futures::channel::mpsc::UnboundedSender;
    use ksni::blocking::{Handle, TrayMethods};
    use ksni::menu::{MenuItem, StandardItem};

    use super::{base_image, draw_dot, Command};
    use crate::i18n::t;

    struct Tray {
        sender: UnboundedSender<Command>,
        tip: String,
        recording: bool,
        icon: Vec<ksni::Icon>,
    }

    thread_local! {
        static TRAY: RefCell<Option<Handle<Tray>>> = const { RefCell::new(None) };
        static BADGES: Cell<(bool, bool)> = const { Cell::new((false, false)) };
    }

    /// The icon with its marks, as ARGB rows.
    fn pixmap(recording: bool, in_use: bool) -> Vec<ksni::Icon> {
        let Some(mut picture) = base_image() else { return Vec::new() };
        if in_use {
            draw_dot(&mut picture, false, [56, 189, 248]);
        }
        if recording {
            draw_dot(&mut picture, true, [239, 68, 68]);
        }
        let (width, height) = picture.dimensions();
        let mut data = picture.into_raw();
        data.chunks_exact_mut(4).for_each(|pixel| pixel.rotate_right(1));
        vec![ksni::Icon { width: width as i32, height: height as i32, data }]
    }

    impl ksni::Tray for Tray {
        fn id(&self) -> String {
            "alptra-tv".into()
        }

        fn title(&self) -> String {
            "Alptra TV".into()
        }

        fn icon_pixmap(&self) -> Vec<ksni::Icon> {
            self.icon.clone()
        }

        fn tool_tip(&self) -> ksni::ToolTip {
            ksni::ToolTip { title: "Alptra TV".into(), description: self.tip.clone(), ..Default::default() }
        }

        fn activate(&mut self, _: i32, _: i32) {
            let _ = self.sender.unbounded_send(Command::Show);
        }

        fn menu(&self) -> Vec<MenuItem<Self>> {
            let item = |label: &str, command: Command| -> MenuItem<Self> {
                StandardItem {
                    label: label.to_owned(),
                    activate: Box::new(move |tray: &mut Self| {
                        let _ = tray.sender.unbounded_send(command);
                    }),
                    ..Default::default()
                }
                .into()
            };
            let mut items = vec![item(t("Open Alptra TV"), Command::Show), item(t("Recordings..."), Command::Recordings)];
            if self.recording {
                items.push(MenuItem::Separator);
                items.push(item(t("Stop recording"), Command::StopRecording));
            }
            items.push(MenuItem::Separator);
            items.push(item(t("Exit"), Command::Exit));
            items
        }
    }

    fn update(change: impl FnOnce(&mut Tray)) {
        TRAY.with(|tray| {
            if let Some(handle) = tray.borrow().as_ref() {
                handle.update(change);
            }
        });
    }

    /// Puts the marks on the icon when they changed.
    pub fn set_badges(recording: bool, in_use: bool) {
        if BADGES.get() == (recording, in_use) {
            return;
        }
        BADGES.set((recording, in_use));
        update(|tray| {
            tray.recording = recording;
            tray.icon = pixmap(recording, in_use);
        });
    }

    /// Puts the icon up; false when there is no notification area to take it.
    pub fn init(sender: UnboundedSender<Command>) -> bool {
        let tray = Tray { sender, tip: String::new(), recording: false, icon: pixmap(false, false) };
        match tray.spawn() {
            Ok(handle) => {
                TRAY.with(|slot| *slot.borrow_mut() = Some(handle));
                true
            }
            Err(e) => {
                log::info!("tray icon unavailable: {e}");
                false
            }
        }
    }

    /// Whether the icon is up, so the program can go on with its window closed.
    pub fn has_tray() -> bool {
        TRAY.with(|tray| tray.borrow().as_ref().is_some_and(|handle| !handle.is_closed()))
    }

    pub fn set_tip(tip: &str) {
        let tip = tip.to_owned();
        update(|tray| tray.tip = tip);
    }

    /// A desktop notification, through `notify-send` where it is installed.
    pub fn balloon(title: &str, text: &str) {
        let sent = std::process::Command::new("notify-send")
            .args(["--app-name=Alptra TV", "--icon=alptra-tv", title, text])
            .spawn();
        if sent.is_err() {
            log::info!("notification with nowhere to go: {title}: {text}");
        }
    }

    /// A yes-or-no question through the desktop's dialog tool; yes when no tool is available.
    pub fn ask(title: &str, text: &str) -> bool {
        let zenity = std::process::Command::new("zenity").args(["--question", "--title", title, "--text", text]).status();
        if let Ok(status) = zenity {
            return status.success();
        }
        let kdialog = std::process::Command::new("kdialog").args(["--title", title, "--yesno", text]).status();
        kdialog.map_or(true, |status| status.success())
    }

    /// The icon taken down before the process ends.
    pub fn remove() {
        if let Some(handle) = TRAY.with(|tray| tray.borrow_mut().take()) {
            handle.shutdown().wait();
        }
    }
}

/// The icon in the menu bar, its menu opened by a click.
#[cfg(target_os = "macos")]
mod mac_tray {
    use std::cell::{Cell, RefCell};

    use futures::channel::mpsc::UnboundedSender;
    use tray_icon::menu::{Menu, MenuEvent, MenuItem, PredefinedMenuItem};
    use tray_icon::{Icon, TrayIcon, TrayIconBuilder};

    use super::{base_image, draw_dot, Command, ICON_SIDE};
    use crate::i18n::t;

    thread_local! {
        static TRAY: RefCell<Option<TrayIcon>> = const { RefCell::new(None) };
        static STOP: RefCell<Option<MenuItem>> = const { RefCell::new(None) };
        static BADGES: Cell<(bool, bool)> = const { Cell::new((false, false)) };
    }

    fn icon(recording: bool, in_use: bool) -> Option<Icon> {
        let mut picture = base_image()?;
        if in_use {
            draw_dot(&mut picture, false, [56, 189, 248]);
        }
        if recording {
            draw_dot(&mut picture, true, [239, 68, 68]);
        }
        Icon::from_rgba(picture.into_raw(), ICON_SIDE, ICON_SIDE).ok()
    }

    /// Puts the marks on the icon when they changed; stopping a recording is offered only during one.
    pub fn set_badges(recording: bool, in_use: bool) {
        if BADGES.get() == (recording, in_use) {
            return;
        }
        BADGES.set((recording, in_use));
        STOP.with(|stop| {
            if let Some(stop) = stop.borrow().as_ref() {
                stop.set_enabled(recording);
            }
        });
        let Some(icon) = icon(recording, in_use) else { return };
        TRAY.with(|tray| {
            if let Some(tray) = tray.borrow().as_ref() {
                let _ = tray.set_icon(Some(icon));
            }
        });
    }

    /// Puts the icon up; false when the menu bar refused it.
    pub fn init(sender: UnboundedSender<Command>) -> bool {
        let Some(picture) = icon(false, false) else { return false };
        let open = MenuItem::with_id("open", t("Open Alptra TV"), true, None);
        let recordings = MenuItem::with_id("recordings", t("Recordings..."), true, None);
        let stop = MenuItem::with_id("stop", t("Stop recording"), false, None);
        let exit = MenuItem::with_id("exit", t("Exit"), true, None);
        let menu = Menu::new();
        let filled = menu.append_items(&[
            &open,
            &recordings,
            &PredefinedMenuItem::separator(),
            &stop,
            &PredefinedMenuItem::separator(),
            &exit,
        ]);
        if let Err(e) = filled {
            log::info!("tray menu unavailable: {e}");
            return false;
        }
        MenuEvent::set_event_handler(Some(move |event: MenuEvent| {
            let command = match event.id().as_ref() {
                "open" => Command::Show,
                "recordings" => Command::Recordings,
                "stop" => Command::StopRecording,
                "exit" => Command::Exit,
                _ => return,
            };
            let _ = sender.unbounded_send(command);
        }));
        let built = TrayIconBuilder::new()
            .with_id("main")
            .with_tooltip("Alptra TV")
            .with_icon(picture)
            .with_menu(Box::new(menu))
            .build();
        match built {
            Ok(tray) => {
                TRAY.with(|slot| *slot.borrow_mut() = Some(tray));
                STOP.with(|slot| *slot.borrow_mut() = Some(stop));
                true
            }
            Err(e) => {
                log::info!("tray icon unavailable: {e}");
                false
            }
        }
    }

    pub fn has_tray() -> bool {
        TRAY.with(|tray| tray.borrow().is_some())
    }

    pub fn set_tip(tip: &str) {
        TRAY.with(|tray| {
            if let Some(tray) = tray.borrow().as_ref() {
                let _ = tray.set_tooltip(Some(tip));
            }
        });
    }

    /// Text inside an AppleScript string.
    fn quoted(text: &str) -> String {
        format!("\"{}\"", text.replace('\\', "\\\\").replace('"', "\\\""))
    }

    /// A notification through the system's notification centre.
    pub fn balloon(title: &str, text: &str) {
        let script = format!("display notification {} with title {}", quoted(text), quoted(title));
        if std::process::Command::new("osascript").args(["-e", &script]).spawn().is_err() {
            log::info!("notification with nowhere to go: {title}: {text}");
        }
    }

    /// A yes-or-no question in a dialog of its own; yes when it cannot be asked.
    pub fn ask(title: &str, text: &str) -> bool {
        let (yes, no) = (t("Yes"), t("No"));
        let script = format!(
            "button returned of (display dialog {} with title {} buttons {{{}, {}}} default button {} with icon note)",
            quoted(text),
            quoted(title),
            quoted(no),
            quoted(yes),
            quoted(yes)
        );
        match std::process::Command::new("osascript").args(["-e", &script]).output() {
            Ok(output) if output.status.success() => String::from_utf8_lossy(&output.stdout).trim() == yes,
            // Cancelled with Escape: a no.
            Ok(_) => false,
            Err(_) => true,
        }
    }

    pub fn remove() {
        TRAY.with(|tray| tray.borrow_mut().take());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn marks_sit_in_their_corners() {
        let mut picture = base_image().expect("icon");
        draw_dot(&mut picture, true, [239, 68, 68]);
        draw_dot(&mut picture, false, [56, 189, 248]);
        let side = ICON_SIDE;
        let red = picture.get_pixel(side - 1 - 5, side - 1 - 5).0;
        let sky = picture.get_pixel(5, side - 1 - 5).0;
        assert_eq!(&red[..3], &[239, 68, 68]);
        assert_eq!(&sky[..3], &[56, 189, 248]);
    }
}
