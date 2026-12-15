#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app;
mod args;
mod assets;
mod diagnostics;
#[cfg(windows)]
mod instance;
#[cfg(unix)]
#[path = "instance_unix.rs"]
mod instance;

// Shared modules; not all of their items are called yet.
#[allow(dead_code)]
mod autostart;
#[allow(dead_code)]
mod i18n;
#[allow(dead_code)]
mod jsonfile;
#[allow(dead_code)]
mod settings;
#[cfg(windows)]
mod splash;
/// The early window is drawn with Win32; elsewhere the main window comes up without one.
#[cfg(not(windows))]
mod splash {
    pub fn start() {}
    pub fn close() {}
}
mod theme;

fn main() {
    use std::time::Duration;

    use alptra_engine::data_folder;
    use alptra_engine::lists::DataMaintenance;
    use gpui::Application;

    diagnostics::init();
    let args = args::get();

    // Started again by the program itself for a reset or a restore: the one it
    // replaces lets go of the receiver and the databases first.
    if let Some(previous) = args.int("--after-pid").and_then(|pid| u32::try_from(pid).ok()) {
        instance::wait_for_previous(previous, Duration::from_secs(20));
    }

    // Started by an update to run its installer once the program that asked has ended.
    if app::run_installer_helper(args) {
        return;
    }

    // ALPTRA_TV_INSTANCE: a copy of its own beside the running one (a paired device tried on one PC).
    let copy = std::env::var("ALPTRA_TV_INSTANCE").ok().filter(|s| !s.is_empty()).map(|s| format!("-{s}")).unwrap_or_default();
    let (mutex_name, event_name) =
        (format!("{}{copy}", instance::MUTEX_NAME), format!("{}{copy}", instance::ACTIVATE_EVENT_NAME));
    let Some(mut primary) = instance::claim(&mutex_name, &event_name) else {
        diagnostics::write_now("second instance redirected to the running window");
        instance::signal(&event_name);
        return;
    };

    // Started with Windows as the satellite receiver server: straight to the notification area.
    let to_tray = autostart::launched_at_startup(args) && settings::sharing_on();

    // The data folder, an older one taken over, before anything opens a database.
    let root = data_folder::root();
    log::info!("data folder: {}", root.display());
    DataMaintenance::default().with_log(|line| log::info!("{line}")).run_pending();
    // A first installation has no channel database, and every preference lives in it.
    match alptra_engine::catalog::setup::ensure_created(None) {
        Ok(true) => log::info!("channel database created for a first installation: {}", root.join("dtv.db").display()),
        Ok(false) => {}
        Err(e) => log::warn!("channel database not created: {e:#}"),
    }

    i18n::set_language(settings::language(args, None));
    let launch = app::Launch { to_tray, theme: settings::theme_mode(None) };
    if !to_tray {
        splash::start();
    }

    std::panic::set_hook(Box::new(|info| diagnostics::write_now(&format!("panic: {info}"))));

    let (commands, receiver) = futures::channel::mpsc::unbounded();
    // Started again while running: the window back as the tray icon brings it.
    let activations = commands.clone();
    primary.watch(move || {
        let _ = activations.unbounded_send(app::Command::Show);
    });

    Application::new().with_assets(assets::Assets).run(move |cx| {
        if let Err(e) = cx.text_system().add_fonts(vec![std::borrow::Cow::Borrowed(assets::FONT)]) {
            log::warn!("the interface font could not be loaded: {e}");
        }
        cx.on_window_closed(|cx| {
            if cx.windows().is_empty() && app::closing_leaves() {
                cx.quit();
            }
        })
        .detach();
        cx.on_app_quit(|cx| {
            app::release(cx);
            async {
                app::shutdown();
                diagnostics::write_now("closing: done");
            }
        })
        .detach();
        #[cfg(target_os = "macos")]
        mac_menu(commands.clone(), cx);
        app::start(launch, commands, receiver, cx);
    });
    drop(primary);
}

#[cfg(target_os = "macos")]
gpui::actions!(alptra_tv, [Quit]);

/// The application menu macOS shows in its menu bar, with Quit on Cmd+Q: the same way out as the tray's Exit.
#[cfg(target_os = "macos")]
fn mac_menu(commands: futures::channel::mpsc::UnboundedSender<app::Command>, cx: &mut gpui::App) {
    cx.on_action(move |_: &Quit, _| {
        let _ = commands.unbounded_send(app::Command::Exit);
    });
    cx.bind_keys([gpui::KeyBinding::new("cmd-q", Quit, None)]);
    cx.set_menus(vec![gpui::Menu {
        name: "Alptra TV".into(),
        items: vec![gpui::MenuItem::action(i18n::t("Exit"), Quit)],
    }]);
}
