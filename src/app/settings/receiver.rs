//! USB receiver: whether it is plugged in, whether Windows has its driver, and installing the driver.
//! Polled every two seconds while shown, so plugging in needs no button. The driver is installed by the
//! bundled helper, elevated: Windows asks for permission once.

use std::path::Path;
use std::time::{Duration, Instant};

use alptra_engine::daemon::receiver::{
    self, ReceiverProfile, ReceiverState as Found, ReceiverStatus,
};
use gpui::{div, prelude::*, px, AnyElement, Context, FontWeight, Task, Window};

use super::widgets::{self, Severity};
use super::{SettingsEvent, SettingsView, RECEIVER_READY_KEY};
use crate::app::tv;
use crate::app::ui::{self, caution, critical, icon, success};
use crate::i18n::{f, t};
use crate::theme::Palette;

#[cfg(windows)]
const HELPER_NAME: &str = "dtv-driver-install.exe";
/// On other platforms the "driver" is the bundled udev rule that lets the user open the device.
#[cfg(not(windows))]
const HELPER_NAME: &str = "60-usb-dvbs2.rules";

/// Why a plugged-in receiver cannot be opened.
pub(crate) const DRIVER_MISSING: &str = if cfg!(windows) {
    "The receiver is plugged in, but the WinUSB driver it is reached through is not installed."
} else {
    "The receiver is plugged in, but the device rule that lets this user open it is not installed."
};

pub(crate) const INSTALL_NOTE: &str = if cfg!(windows) {
    "Installing the driver asks for administrator permission, and is done once."
} else {
    "Installing the device rule asks for your password, and is done once."
};

/// Time the helper gets before giving up; the progress bar is paced on it.
const HELPER_TIMEOUT_SECONDS: f32 = 120.;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Stage {
    /// Windows' permission prompt is shown or about to be.
    #[default]
    Permission,
    Installing,
    /// Helper finished; waiting for the new device node and querying it.
    Checking,
}

#[derive(Default)]
pub struct ReceiverState {
    status: Option<ReceiverStatus>,
    probing: bool,
    installing: bool,
    stage: Stage,
    install_clock: Option<Instant>,
    stage_clock: Option<Instant>,
    said: Option<(String, Severity)>,
    poll: Option<Task<()>>,
}

fn same(a: &ReceiverStatus, b: &ReceiverStatus) -> bool {
    a.profile == b.profile
        && a.state == b.state
        && a.devices == b.devices
        && a.device_name == b.device_name
        && a.driver == b.driver
}

/// The helper's arguments, as the native application passes them.
fn helper_arguments(profile: &ReceiverProfile, destination: &Path) -> String {
    // A plain name for the device node it creates.
    let name = profile.name.replace('"', "'");
    format!(
        "--name \"{name}\" --manufacturer \"Xacnio\" --vid 0x{:04x} --pid 0x{:04x} --type 0 --inf xacnio-dtv-winusb.inf \
         --dest \"{}\" --timeout 120000 --silent",
        profile.vendor_id,
        profile.product_id,
        destination.display()
    )
}

/// Progress bar position, 0 to 1, from the stage and its elapsed time; None while unknown.
fn progress(stage: Stage, stage_seconds: f32) -> Option<f32> {
    match stage {
        Stage::Permission => None,
        Stage::Installing => {
            Some((10. + stage_seconds * 80. / HELPER_TIMEOUT_SECONDS).min(90.) / 100.)
        }
        Stage::Checking => Some(0.96),
    }
}

fn clock(elapsed: Duration) -> String {
    let seconds = elapsed.as_secs();
    format!("{}:{:02}", seconds / 60, seconds % 60)
}

impl SettingsView {
    pub(super) fn enter_receiver(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        self.receiver_probe(false, cx);
        // Every half second: install progress advances, and every fourth tick the receiver is polled.
        let poll = cx.spawn(async move |this, cx| {
            let mut tick = 0u32;
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(500))
                    .await;
                tick += 1;
                let alive = this.update(cx, |view, cx| {
                    if view.receiver.installing {
                        cx.notify();
                    } else if tick.is_multiple_of(4) {
                        view.receiver_probe(false, cx);
                    }
                });
                if alive.is_err() {
                    break;
                }
            }
        });
        self.receiver.poll = Some(poll);
    }

    pub(super) fn leave_receiver(&mut self, _: &mut Context<Self>) {
        self.receiver.poll = None;
        if !self.receiver.installing {
            self.receiver.said = None;
        }
    }

    /// Queries whether the receiver is present, off the UI thread.
    fn receiver_probe(&mut self, force: bool, cx: &mut Context<Self>) {
        if self.receiver.installing || self.receiver.probing {
            return;
        }
        self.receiver.probing = true;
        self.work(cx, receiver::probe, move |view, now, cx| {
            view.receiver.probing = false;
            view.receiver_heard(now, force, cx);
        });
    }

    fn receiver_heard(&mut self, now: ReceiverStatus, force: bool, cx: &mut Context<Self>) {
        if self.receiver.installing {
            return;
        }
        let before = self.receiver.status.as_ref().map(|s| s.state);
        let became_ready = now.state == Found::Ready && before != Some(Found::Ready);
        let changed = self.receiver.status.as_ref().is_none_or(|s| !same(s, &now));
        if force || changed {
            if before.is_some_and(|state| state != now.state) {
                log::info!(
                    "receiver: {:?} ({} node, driver {})",
                    now.state,
                    now.devices,
                    now.driver.as_deref().unwrap_or("none")
                );
            }
            self.receiver.status = Some(now);
            cx.notify();
        }
        if became_ready {
            cx.emit(SettingsEvent::Changed(RECEIVER_READY_KEY));
        }
    }

    pub(super) fn render_receiver(
        &mut self,
        palette: &Palette,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let mut out = Vec::new();
        let Some(status) = self.receiver.status.clone() else {
            return out;
        };
        out.push(supported_receivers_card(palette).into_any_element());

        let (glyph, color, title, text) = match status.state {
            Found::Ready => {
                ("check", success(palette), t("Receiver ready"), t("The USB receiver is plugged in and its driver is there."))
            }
            Found::DriverRequired => (
                "warning",
                caution(palette),
                t("Driver required"),
                t(DRIVER_MISSING),
            ),
            _ => ("x", critical(palette), t("Receiver not found"), t("No USB satellite receiver is plugged into this computer.")),
        };
        let node = match status.device_name.as_deref().filter(|n| !n.is_empty()) {
            Some(node) => format!("{}  ·  {node}", status.profile.name),
            None => status.profile.name.to_owned(),
        };
        let usb = format!(
            "USB {}{}",
            status.profile.usb_id(),
            status
                .driver
                .as_deref()
                .filter(|d| !d.is_empty())
                .map(|d| format!("  ·  {d}"))
                .unwrap_or_default()
        );
        let words = div()
            .flex_1()
            .min_w_0()
            .flex()
            .flex_col()
            .gap(px(3.))
            .child(
                div()
                    .text_size(px(14.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(title),
            )
            .child(widgets::line(text, palette))
            .child(widgets::line(node, palette))
            .child(widgets::line(usb, palette));
        let action = if self.receiver.installing {
            None
        } else if status.state == Found::DriverRequired {
            let profile = status.profile;
            Some(widgets::accent_button(
                "receiver-install",
                t("Install the driver"),
                true,
                palette,
                cx,
                move |view, _, cx| {
                    view.receiver_install(profile, cx);
                },
            ))
        } else if status.state == Found::NotFound {
            Some(widgets::button(
                "receiver-again",
                t("Look again"),
                true,
                palette,
                cx,
                |view, _, cx| view.receiver_probe(true, cx),
            ))
        } else {
            None
        };
        out.push(
            widgets::panel(palette)
                .mb(px(8.))
                .px(px(18.))
                .py(px(16.))
                .flex()
                .items_center()
                .gap(px(16.))
                .child(
                    div()
                        .size(px(40.))
                        .flex_none()
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded(px(crate::app::ui::RADIUS_CONTROL))
                        .bg(color.opacity(0.12))
                        .border_1()
                        .border_color(color.opacity(0.3))
                        .child(icon(glyph, 20.).text_color(color)),
                )
                .child(words)
                .children(action)
                .into_any_element(),
        );

        if let Some(reception) = self.reception(cx) {
            out.push(reception_panel(reception, palette));
        }

        if self.receiver.installing {
            out.push(self.receiver_progress_card(palette));
        } else if status.state == Found::DriverRequired {
            out.push(
                widgets::line(t(INSTALL_NOTE), palette)
                    .mb(px(8.))
                    .into_any_element(),
            );
        }

        if let Some((said, severity)) = self.receiver.said.clone() {
            let close = widgets::icon_button(
                "receiver-said-close",
                "x",
                t("Close"),
                true,
                palette,
                cx,
                |view, _, cx| {
                    view.receiver.said = None;
                    cx.notify();
                },
            );
            out.push(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(widgets::info_bar(severity, None, said, palette)),
                    )
                    .child(close)
                    .into_any_element(),
            );
        }
        out
    }

    /// Current stage and its duration. The helper reports nothing while it works, so the bar is paced on its
    /// time limit and held short of the end; the stages are real.
    fn receiver_progress_card(&self, palette: &Palette) -> AnyElement {
        let state = &self.receiver;
        let elapsed = state.install_clock.map(|c| c.elapsed()).unwrap_or_default();
        let stage_seconds = state.stage_clock.map_or(0., |c| c.elapsed().as_secs_f32());
        let stage = match state.stage {
            Stage::Permission => t("Waiting for Windows' permission..."),
            Stage::Installing => t("Installing the driver..."),
            Stage::Checking => t("Checking the receiver..."),
        };
        widgets::panel(palette)
            .mb(px(8.))
            .px(px(18.))
            .py(px(16.))
            .flex()
            .flex_col()
            .gap(px(8.))
            .child(
                ui::tabular(div())
                    .text_size(px(14.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(format!("{stage}   {}", clock(elapsed))),
            )
            .child(div().my(px(2.)).child(widgets::progress_bar(
                "receiver-progress",
                progress(state.stage, stage_seconds),
                palette,
            )))
            .child(widgets::line(
                t("Installing the driver can take a few minutes. Keep the receiver plugged in and wait until it is finished."),
                palette,
            ))
            .child(widgets::line(
                t("If no permission window comes up, it may be waiting behind this one or flashing on the taskbar."),
                palette,
            ))
            .into_any_element()
    }

    fn receiver_stage(&mut self, stage: Stage, cx: &mut Context<Self>) {
        self.receiver.stage = stage;
        self.receiver.stage_clock = Some(Instant::now());
        cx.notify();
    }

    fn receiver_install(&mut self, profile: ReceiverProfile, cx: &mut Context<Self>) {
        let base = std::env::current_exe()
            .ok()
            .and_then(|exe| exe.parent().map(Path::to_path_buf))
            .unwrap_or_default();
        let helper = base.join(HELPER_NAME);
        if !helper.is_file() {
            self.receiver.said = Some((
                f("The driver installer is missing: {0}", &[&helper.display()]),
                Severity::Error,
            ));
            cx.notify();
            return;
        }
        let destination = std::env::temp_dir().join("AlptraTV-driver");
        if let Err(e) = std::fs::create_dir_all(&destination) {
            log::warn!("receiver driver: {} not made: {e}", destination.display());
        }
        let arguments = helper_arguments(&profile, &destination);

        self.receiver.said = None;
        self.receiver.installing = true;
        self.busy = true;
        let began = Instant::now();
        self.receiver.install_clock = Some(began);
        self.receiver_stage(Stage::Permission, cx);
        log::info!("receiver driver: installing for {}", profile.usb_id());

        // Off the UI thread: starting an elevated process waits for the permission prompt.
        let started = tv::blocking(move || elevated::start(&helper, &arguments, &base));
        cx.spawn(async move |this, cx| {
            let mut exit: Option<u32> = None;
            let mut said: Option<(String, Severity)> = None;
            match started.await {
                Some(Ok(Some(process))) => {
                    let _ = this.update(cx, |view, cx| view.receiver_stage(Stage::Installing, cx));
                    exit = tv::blocking(move || elevated::wait(process)).await.flatten();
                }
                Some(Ok(None)) => {}
                Some(Err(elevated::Failure::Cancelled)) => {
                    let cancelled = t("The driver installation was cancelled. It can be started again.");
                    said = Some((cancelled.to_owned(), Severity::Warning));
                }
                Some(Err(elevated::Failure::Other(e))) => {
                    log::warn!("receiver driver: helper failed to start: {e}");
                    said = Some((t("The driver installer could not be started.").to_owned(), Severity::Error));
                }
                None => said = Some((t("The driver installer could not be started.").to_owned(), Severity::Error)),
            }
            let seconds = began.elapsed().as_secs();
            log::info!(
                "receiver driver: helper exited {} after {seconds} s",
                exit.map_or_else(|| "without running".to_owned(), |code| code.to_string())
            );
            // Plug and Play takes a moment to create the new node.
            if exit == Some(0) {
                let _ = this.update(cx, |view, cx| view.receiver_stage(Stage::Checking, cx));
                cx.background_executor().timer(Duration::from_millis(1500)).await;
            }
            let now = tv::blocking(receiver::probe).await;
            let _ = this.update(cx, |view, cx| {
                view.receiver.installing = false;
                view.busy = false;
                view.receiver.install_clock = None;
                if let Some(now) = now {
                    view.receiver_heard(now, true, cx);
                }
                // pkexec: 126 when the password dialog was dismissed, 127 when permission was refused.
                #[cfg(not(windows))]
                if said.is_none() && matches!(exit, Some(126 | 127)) {
                    said = Some((t("The permission was not given. It can be tried again.").to_owned(), Severity::Warning));
                }
                if said.is_none() {
                    if let Some(code) = exit {
                        let ready = view.receiver.status.as_ref().is_some_and(|s| s.state == Found::Ready);
                        said = Some(if code != 0 {
                            (f("The driver could not be installed (code {0}). It can be tried again.", &[&code]), Severity::Error)
                        } else if ready {
                            (t("The driver is installed; the receiver is ready.").to_owned(), Severity::Success)
                        } else {
                            (
                                t("The driver is installed, but the receiver cannot be opened yet. Unplug it and plug it in again.")
                                    .to_owned(),
                                Severity::Warning,
                            )
                        });
                    }
                }
                view.receiver.said = said;
                cx.notify();
            });
        })
        .detach();
    }
}

/// Reception of the on-screen channel: a quality ring, then the figures.
fn reception_panel(reception: super::Reception, palette: &Palette) -> AnyElement {
    let percent = |v: Option<f32>| v.map_or_else(|| "–".to_owned(), |v| format!("{v:.0}%"));
    let snr = reception.snr.map_or_else(|| "–".to_owned(), |v| format!("{v:.1} dB"));
    // Each figure has a fixed width, so a changing one does not shift the next.
    let stat = |label: &str, value: String| {
        div()
            .min_w(px(84.))
            .flex()
            .flex_col()
            .gap(px(2.))
            .child(div().text_size(px(11.5)).text_color(palette.text_tertiary).child(label.to_owned()))
            .child(ui::tabular(div()).text_size(px(20.)).font_weight(FontWeight::EXTRA_BOLD).child(value))
    };
    let share = reception.quality.map(|q| q / 100.);
    let ring = div()
        .relative()
        .size(px(52.))
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .child(div().absolute().inset_0().child(ui::signal_ring(share, 52., 4., palette.sky, palette.track_strong)))
        .child(ui::icon("satellite-dish", 18.).text_color(palette.sky));
    let body = div()
        .py(px(16.))
        .flex()
        .items_center()
        .gap(px(28.))
        .child(ring)
        .child(stat(t("Signal"), percent(reception.signal)))
        .child(stat(t("Quality"), percent(reception.quality)))
        .child(stat("SNR", snr))
        .child(div().flex_1().min_w_0().flex().justify_end().child(widgets::line(t("The channel on screen, as it is received now."), palette)));
    widgets::group(Some(t("Reception").into()), None, vec![body.into_any_element()], palette)
}

/// Receivers the daemon has profiles for, regardless of what is plugged in.
fn supported_receivers_card(palette: &Palette) -> gpui::Div {
    let mut body = widgets::panel(palette)
        .mb(px(8.))
        .px(px(18.))
        .py(px(16.))
        .flex()
        .flex_col()
        .gap(px(8.))
        .child(
            div()
                .text_size(px(14.))
                .font_weight(FontWeight::SEMIBOLD)
                .child(t("Supported USB receivers")),
        )
        .child(widgets::line(
            t("Satellite reception currently works with the receiver hardware listed below."),
            palette,
        ));
    for profile in ReceiverProfile::SUPPORTED {
        body = body.child(
            div()
                .flex()
                .flex_col()
                .gap(px(2.))
                .child(div().text_size(px(14.)).child(profile.name))
                .child(widgets::line(format!("USB {}", profile.usb_id()), palette)),
        );
    }
    body
}

/// Runs the receiver driver installer and waits for it, off the UI thread: its exit code (None if it did
/// not run), or an error message if it could not start.
pub(in crate::app) fn install_driver(profile: &ReceiverProfile) -> Result<Option<u32>, String> {
    let base = std::env::current_exe().ok().and_then(|exe| exe.parent().map(Path::to_path_buf)).unwrap_or_default();
    let helper = base.join(HELPER_NAME);
    if !helper.is_file() {
        return Err(f("The driver installer is missing: {0}", &[&helper.display()]));
    }
    let destination = std::env::temp_dir().join("AlptraTV-driver");
    if let Err(e) = std::fs::create_dir_all(&destination) {
        log::warn!("receiver driver: {} not made: {e}", destination.display());
    }
    log::info!("receiver driver: installing for {}", profile.usb_id());
    match elevated::start(&helper, &helper_arguments(profile, &destination), &base) {
        // pkexec: 126 when the password dialog was dismissed, 127 when permission was refused.
        #[cfg(not(windows))]
        Ok(Some(process)) => match elevated::wait(process) {
            Some(126 | 127) => Err(t("The permission was not given. It can be tried again.").to_owned()),
            exit => Ok(exit),
        },
        #[cfg(windows)]
        Ok(Some(process)) => Ok(elevated::wait(process)),
        Ok(None) => Ok(None),
        Err(elevated::Failure::Cancelled) => Err(t("The driver installation was cancelled. It can be started again.").to_owned()),
        Err(elevated::Failure::Other(e)) => {
            log::warn!("receiver driver: helper failed to start: {e}");
            Err(t("The driver installer could not be started.").to_owned())
        }
    }
}

/// The helper, started elevated and awaited.
#[cfg(windows)]
mod elevated {
    use std::path::Path;

    use windows::core::{w, PCWSTR};
    use windows::Win32::Foundation::{CloseHandle, ERROR_CANCELLED, HANDLE};
    use windows::Win32::System::Threading::{GetExitCodeProcess, WaitForSingleObject, INFINITE};
    use windows::Win32::UI::Shell::{
        ShellExecuteExW, SEE_MASK_NOASYNC, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW,
    };
    use windows::Win32::UI::WindowsAndMessaging::SW_HIDE;

    pub enum Failure {
        /// Permission was not given.
        Cancelled,
        Other(String),
    }

    fn wide(text: &str) -> Vec<u16> {
        text.encode_utf16().chain(std::iter::once(0)).collect()
    }

    /// Process handle as a number so it can cross threads; None when no process was created.
    pub fn start(
        helper: &Path,
        arguments: &str,
        directory: &Path,
    ) -> Result<Option<usize>, Failure> {
        let file = wide(&helper.to_string_lossy());
        let parameters = wide(arguments);
        let directory = wide(&directory.to_string_lossy());
        let mut info = SHELLEXECUTEINFOW {
            cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
            fMask: SEE_MASK_NOCLOSEPROCESS | SEE_MASK_NOASYNC,
            lpVerb: w!("runas"),
            lpFile: PCWSTR(file.as_ptr()),
            lpParameters: PCWSTR(parameters.as_ptr()),
            lpDirectory: PCWSTR(directory.as_ptr()),
            nShow: SW_HIDE.0,
            ..Default::default()
        };
        match unsafe { ShellExecuteExW(&mut info) } {
            Ok(()) if info.hProcess.is_invalid() => Ok(None),
            Ok(()) => Ok(Some(info.hProcess.0 as usize)),
            Err(e) if e.code() == ERROR_CANCELLED.to_hresult() => Err(Failure::Cancelled),
            Err(e) => Err(Failure::Other(e.to_string())),
        }
    }

    /// Waits for the process to exit and closes it; returns its exit code if readable.
    pub fn wait(process: usize) -> Option<u32> {
        let handle = HANDLE(process as *mut core::ffi::c_void);
        let mut code = 0u32;
        let read = unsafe {
            let _ = WaitForSingleObject(handle, INFINITE);
            let read = GetExitCodeProcess(handle, &mut code).is_ok();
            let _ = CloseHandle(handle);
            read
        };
        read.then_some(code)
    }
}

/// Installs the udev rule through polkit and has udev apply it.
#[cfg(not(windows))]
mod elevated {
    use std::collections::HashMap;
    use std::path::Path;
    use std::process::{Child, Command};
    use std::sync::Mutex;

    pub enum Failure {
        /// Permission was not given.
        #[allow(dead_code)]
        Cancelled,
        Other(String),
    }

    static RUNNING: Mutex<Option<HashMap<usize, Child>>> = Mutex::new(None);

    /// The process id, so it can cross threads.
    pub fn start(rule: &Path, _: &str, _: &Path) -> Result<Option<usize>, Failure> {
        // Root cannot read inside a user's FUSE mount (an AppImage), so the rule goes through a copy.
        let copy = std::env::temp_dir().join(format!("alptra-{}-60-usb-dvbs2.rules", std::process::id()));
        std::fs::copy(rule, &copy).map_err(|e| Failure::Other(e.to_string()))?;
        let script = "install -m 0644 \"$0\" /etc/udev/rules.d/60-usb-dvbs2.rules                       && udevadm control --reload-rules && udevadm trigger --subsystem-match=usb";
        let child = Command::new("pkexec")
            .args(["/bin/sh", "-c", script])
            .arg(&copy)
            .spawn()
            .map_err(|e| Failure::Other(e.to_string()))?;
        let id = child.id() as usize;
        RUNNING.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert_with(HashMap::new).insert(id, child);
        Ok(Some(id))
    }

    /// Waits for exit; returns the exit code (126 when permission was denied).
    pub fn wait(process: usize) -> Option<u32> {
        let child = RUNNING.lock().unwrap_or_else(|e| e.into_inner()).as_mut()?.remove(&process);
        child?.wait().ok()?.code().map(|code| code as u32)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(windows)]
    #[test]
    fn arguments_as_the_native_application_passes_them() {
        let profile = ReceiverProfile {
            key: "k",
            name: "A \"B\"",
            vendor_id: 0x048D,
            product_id: 0xF036,
        };
        let arguments = helper_arguments(&profile, Path::new("C:/T/AlptraTV-driver"));
        assert_eq!(
            arguments,
            "--name \"A 'B'\" --manufacturer \"Xacnio\" --vid 0x048d --pid 0xf036 --type 0 --inf xacnio-dtv-winusb.inf \
             --dest \"C:/T/AlptraTV-driver\" --timeout 120000 --silent"
        );
    }

    #[test]
    fn the_bar_is_held_short_of_the_end() {
        assert_eq!(progress(Stage::Permission, 5.), None);
        assert_eq!(progress(Stage::Installing, 0.), Some(0.1));
        assert_eq!(progress(Stage::Installing, 1_000.), Some(0.9));
        assert_eq!(progress(Stage::Checking, 0.), Some(0.96));
        assert_eq!(clock(Duration::from_secs(75)), "1:15");
    }
}
