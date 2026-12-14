//! Starting with the system: the HKCU Run value `AlptraTV` (or the package's startup task) on Windows,
//! a launch agent on macOS, an XDG autostart entry elsewhere. Debug builds leave them alone.

use crate::args::Args;

pub const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
pub const RUN_VALUE: &str = "AlptraTV";
/// Given by the Run entry: the window goes straight to the notification area.
pub const BACKGROUND_SWITCH: &str = "--background";
/// The package's startup task (Package.appxmanifest).
pub const STARTUP_TASK_ID: &str = "AlptraTvServer";

/// Start with Windows as the settings show it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StartupState {
    Off,
    On,
    /// Turned off in Task Manager; only the user can turn it on again there.
    DisabledByUser,
    /// Set by the organisation's policy.
    ByPolicy,
    Unavailable,
}

/// What the Run entry holds for `exe`.
pub fn run_command(exe: &str) -> String {
    format!("\"{exe}\" {BACKGROUND_SWITCH}")
}

/// Started with Windows: by the Run entry, or by the package's startup task.
#[cfg(windows)]
pub fn launched_at_startup(args: &Args) -> bool {
    args.has(BACKGROUND_SWITCH) || (is_packaged() && activated_by_startup_task())
}

/// Running from the MSIX package.
#[cfg(windows)]
pub fn is_packaged() -> bool {
    use windows::Win32::Foundation::APPMODEL_ERROR_NO_PACKAGE;
    use windows::Win32::Storage::Packaging::Appx::GetCurrentPackageFullName;
    let mut length = 0u32;
    let status = unsafe { GetCurrentPackageFullName(&mut length, None) };
    status != APPMODEL_ERROR_NO_PACKAGE
}

#[cfg(windows)]
fn activated_by_startup_task() -> bool {
    use windows::ApplicationModel::Activation::ActivationKind;
    use windows::ApplicationModel::AppInstance;
    match AppInstance::GetActivatedEventArgs().and_then(|args| args.Kind()) {
        Ok(kind) => kind == ActivationKind::StartupTask,
        Err(e) => {
            log::info!("share: the activation could not be read: {e}");
            false
        }
    }
}

#[cfg(windows)]
pub fn state() -> StartupState {
    if !is_packaged() {
        return if run_entry().is_some() { StartupState::On } else { StartupState::Off };
    }
    match startup_task() {
        Ok(task) => task.State().map(map_task).unwrap_or(StartupState::Unavailable),
        Err(e) => {
            log::info!("share: the startup task could not be read: {e}");
            StartupState::Unavailable
        }
    }
}

/// Turns starting with Windows on or off; the state it is left in.
#[cfg(windows)]
pub fn set(on: bool) -> StartupState {
    if cfg!(debug_assertions) {
        log::info!(
            "share: start with Windows {} asked for; a debug build leaves it alone",
            if on { "on" } else { "off" }
        );
        return state();
    }
    if !is_packaged() {
        write_run_entry(on);
        return state();
    }
    let result = startup_task().and_then(|task| {
        if on {
            // A task the user turned off in Task Manager stays off; only they can turn it on there.
            let asked = task.RequestEnableAsync()?.get()?;
            log::info!("share: start with Windows asked for, the task is {}", asked.0);
            Ok(map_task(asked))
        } else {
            task.Disable()?;
            log::info!("share: start with Windows off (startup task)");
            Ok(map_task(task.State()?))
        }
    });
    result.unwrap_or_else(|e| {
        log::info!("share: the startup task could not be changed: {e}");
        StartupState::Unavailable
    })
}

#[cfg(windows)]
fn startup_task() -> windows::core::Result<windows::ApplicationModel::StartupTask> {
    windows::ApplicationModel::StartupTask::GetAsync(&windows::core::HSTRING::from(STARTUP_TASK_ID))?.get()
}

#[cfg(windows)]
fn map_task(state: windows::ApplicationModel::StartupTaskState) -> StartupState {
    use windows::ApplicationModel::StartupTaskState as S;
    match state {
        S::Enabled => StartupState::On,
        S::DisabledByUser => StartupState::DisabledByUser,
        S::DisabledByPolicy | S::EnabledByPolicy => StartupState::ByPolicy,
        _ => StartupState::Off,
    }
}

#[cfg(windows)]
fn run_entry() -> Option<String> {
    use windows::core::HSTRING;
    use windows::Win32::System::Registry::{RegGetValueW, HKEY_CURRENT_USER, RRF_RT_REG_SZ};
    let (key, value) = (HSTRING::from(RUN_KEY), HSTRING::from(RUN_VALUE));
    let mut size = 0u32;
    unsafe { RegGetValueW(HKEY_CURRENT_USER, &key, &value, RRF_RT_REG_SZ, None, None, Some(&mut size)) }.ok().ok()?;
    let mut buffer = vec![0u16; (size as usize).div_ceil(2)];
    unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            &key,
            &value,
            RRF_RT_REG_SZ,
            None,
            Some(buffer.as_mut_ptr() as *mut _),
            Some(&mut size),
        )
    }
    .ok()
    .ok()?;
    let text = String::from_utf16_lossy(&buffer);
    Some(text.trim_end_matches('\0').to_owned())
}

#[cfg(windows)]
fn write_run_entry(on: bool) {
    use windows::core::HSTRING;
    use windows::Win32::System::Registry::{
        RegCloseKey, RegCreateKeyExW, RegDeleteValueW, RegSetValueExW, HKEY, HKEY_CURRENT_USER, KEY_SET_VALUE,
        REG_OPTION_NON_VOLATILE, REG_SZ,
    };
    let mut key = HKEY::default();
    let opened = unsafe {
        RegCreateKeyExW(
            HKEY_CURRENT_USER,
            &HSTRING::from(RUN_KEY),
            None,
            None,
            REG_OPTION_NON_VOLATILE,
            KEY_SET_VALUE,
            None,
            &mut key,
            None,
        )
    };
    if opened.is_err() {
        log::info!("share: the start with Windows entry could not be written: {opened:?}");
        return;
    }
    let name = HSTRING::from(RUN_VALUE);
    let status = match std::env::current_exe() {
        Ok(exe) if on => {
            let command: Vec<u16> = run_command(&exe.display().to_string()).encode_utf16().chain([0]).collect();
            let bytes = unsafe { std::slice::from_raw_parts(command.as_ptr() as *const u8, command.len() * 2) };
            unsafe { RegSetValueExW(key, &name, None, REG_SZ, Some(bytes)) }
        }
        _ => unsafe { RegDeleteValueW(key, &name) },
    };
    unsafe {
        let _ = RegCloseKey(key);
    }
    if status.is_ok() || !on {
        log::info!("share: start with Windows {} (Run entry)", if on { "on" } else { "off" });
    } else {
        log::info!("share: the start with Windows entry could not be written: {status:?}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn run_entry_matches_the_csharp_one() {
        assert_eq!(
            run_command(r"C:\Program Files\Alptra TV\Alptra.Tv.App.exe"),
            r#""C:\Program Files\Alptra TV\Alptra.Tv.App.exe" --background"#
        );
        assert_eq!(RUN_VALUE, "AlptraTV");
    }

    #[test]
    fn background_switch_from_the_run_entry() {
        let args = Args::new(vec!["app.exe".into(), "--BACKGROUND".into()]);
        assert!(args.has(BACKGROUND_SWITCH));
    }
}

/// Started with the session, by the autostart entry.
#[cfg(not(windows))]
pub fn launched_at_startup(args: &Args) -> bool {
    args.has(BACKGROUND_SWITCH)
}

/// `~/Library/LaunchAgents/dev.xacnio.alptratv.plist`.
#[cfg(target_os = "macos")]
fn autostart_file() -> Option<std::path::PathBuf> {
    let home = std::env::var_os("HOME").filter(|h| !h.is_empty())?;
    Some(std::path::PathBuf::from(home).join("Library").join("LaunchAgents").join(format!("{LAUNCH_AGENT}.plist")))
}

#[cfg(target_os = "macos")]
const LAUNCH_AGENT: &str = "dev.xacnio.alptratv";

/// The launch agent that starts the program in the background at login.
#[cfg(target_os = "macos")]
fn entry(exe: &str) -> String {
    let escape = |text: &str| text.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;");
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>Label</key><string>{LAUNCH_AGENT}</string>
  <key>ProgramArguments</key>
  <array><string>{}</string><string>{BACKGROUND_SWITCH}</string></array>
  <key>RunAtLoad</key><true/>
  <key>ProcessType</key><string>Interactive</string>
</dict>
</plist>
"#,
        escape(exe)
    )
}

/// The autostart entry that starts the program in the background with the session.
#[cfg(all(unix, not(target_os = "macos")))]
fn entry(exe: &str) -> String {
    format!(
        "[Desktop Entry]
Type=Application
Name=Alptra TV
Exec={}
X-GNOME-Autostart-enabled=true
",
        run_command(exe)
    )
}

/// `~/.config/autostart/alptra-tv.desktop`.
#[cfg(all(unix, not(target_os = "macos")))]
fn autostart_file() -> Option<std::path::PathBuf> {
    let config = std::env::var_os("XDG_CONFIG_HOME")
        .filter(|d| !d.is_empty())
        .map(std::path::PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|home| std::path::PathBuf::from(home).join(".config")))?;
    Some(config.join("autostart").join("alptra-tv.desktop"))
}

#[cfg(not(windows))]
pub fn state() -> StartupState {
    match autostart_file() {
        Some(file) if file.is_file() => StartupState::On,
        Some(_) => StartupState::Off,
        None => StartupState::Unavailable,
    }
}

/// Turns starting with the session on or off; the state it is left in.
#[cfg(not(windows))]
pub fn set(on: bool) -> StartupState {
    if cfg!(debug_assertions) {
        log::info!("share: start with the session {} asked for; a debug build leaves it alone", if on { "on" } else { "off" });
        return state();
    }
    let Some(file) = autostart_file() else { return StartupState::Unavailable };
    // An AppImage runs from a mount that changes each time; its own path is the one to start.
    let exe = std::env::var_os("APPIMAGE")
        .map(std::path::PathBuf::from)
        .or_else(|| std::env::current_exe().ok())
        .map(|p| p.to_string_lossy().into_owned());
    let result = if on {
        let Some(exe) = exe else { return StartupState::Unavailable };
        let entry = entry(&exe);
        file.parent().map_or(Ok(()), std::fs::create_dir_all).and_then(|_| std::fs::write(&file, entry))
    } else {
        match std::fs::remove_file(&file) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
            _ => Ok(()),
        }
    };
    if let Err(e) = result {
        log::info!("share: the autostart entry could not be changed: {e}");
    }
    state()
}
