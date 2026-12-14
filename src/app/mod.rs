//! The application while it runs: its state, the window and the notification area icon.

mod ambient;
mod camd;
mod catchup;
mod capture;
mod channel_list;
mod chrome;
mod close_ask;
mod control_dock;
mod copyright;
mod desktop;
mod discord;
mod dock_focus;
mod glass;
mod guide;
mod icons;
mod keys;
mod list_menus;
mod lists;
mod lock_screen;
mod marquee;
mod logos;
mod manager;
mod menus;
mod multiview;
mod number_entry;
mod input;
mod iptv_live;
mod iptv_updates;
pub mod placement;
mod platform_quality;
mod playback;
mod quick_search;
mod remote_input;
mod receiver;
mod recordings;
mod rows;
mod scrollbar;
mod setup;
mod settings;
mod sat_ip_play;
mod search_keyboard;
mod seek;
mod shell;
mod stage;
mod share;
mod spectrum;
mod subtitle_art;
mod subtitle_ocr;
mod subtitle_style;
mod subtitles;
mod sync;
mod teletext;
mod text_input;
mod timeshift;
mod tour;
mod transition;
mod web_window;
#[cfg(windows)]
mod tray_menu;
mod tv;
mod ui;
mod updates;
mod vod;
mod window_shape;
mod youtube;

use std::sync::Arc;

use futures::channel::mpsc::{UnboundedReceiver, UnboundedSender};
use futures::StreamExt;
use gpui::{div, prelude::*, App, Context, Image, ImageFormat, Subscription, Window};

pub use desktop::Command;

use crate::i18n::t;
use crate::settings::ThemeMode;
use crate::theme::{self, Palette};

/// The interface typeface, bundled.
pub(crate) const FONT: &str = "Manrope";

/// How the application starts.
pub struct Launch {
    /// Started with Windows while the receiver is shared: straight to the notification area.
    pub to_tray: bool,
    pub theme: ThemeMode,
}

pub struct AlptraApp {
    /// The application lock while it is not yet opened; nothing else starts until it is.
    lock: Option<lock_screen::LockScreen>,
    /// The X's question while sharing, on screen.
    close_ask: Option<close_ask::CloseAsk>,
    theme_mode: ThemeMode,
    /// The system acrylic is behind the window, so the ground is tinted glass.
    frosted: bool,
    logo: Arc<Image>,
    /// The window is away and nothing plays; what runs without it goes on.
    in_background: bool,
    /// Leaving for good was asked for: closing keeps nothing in the background.
    quit_requested: bool,
    /// The receiver is shared with the network while this runs.
    sharing: bool,
    /// A recording runs, or one is planned.
    recording: bool,
    /// Why this window may not use the receiver (another program holds it).
    refusal: Option<String>,
    /// Started into the notification area: the last channel waits for the window.
    started_in_background: bool,
    tv: tv::Tv,
    guide: Option<guide::Guide>,
    manager: Option<manager::Manager>,
    /// A dialog over the window's own list: renaming or removing a channel.
    list_dialog: Option<manager::Dialog>,
    setup: Option<setup::Setup>,
    /// What the application is used for; none until the setup has said.
    usage: setup::Usage,
    settings_host: settings::SettingsHost,
    vod: vod::Vod,
    youtube: youtube::Youtube,
    platform_quality: platform_quality::PlatformQuality,
    seek: seek::SeekState,
    rec: recordings::Recordings,
    timeshift: timeshift::Timeshift,
    catchup: catchup::Catchup,
    multiview: multiview::MultiView,
    shape: window_shape::WindowShape,
    subtitles: subtitles::Subtitles,
    teletext: teletext::Teletext,
    /// The automatic update check was started.
    updates_started: bool,
    sync: sync::SyncHold,
    share: share::ShareHold,
    sat_ip: sat_ip_play::SatIpHold,
    tour: Option<tour::TourPage>,
    ambient: ambient::Ambient,
    copyright: copyright::Copyright,
    /// The window's own keyboard comes back after the tour.
    tour_refocus: bool,
    _appearance: Option<Subscription>,
    _window_watch: Vec<Subscription>,
}

impl AlptraApp {
    fn new(launch: &Launch, cx: &mut Context<Self>) -> Self {
        Self {
            lock: None,
            close_ask: None,
            theme_mode: launch.theme,
            frosted: false,
            logo: Arc::new(Image::from_bytes(ImageFormat::Png, crate::assets::LOGO.to_vec())),
            in_background: false,
            quit_requested: false,
            sharing: false,
            recording: false,
            refusal: None,
            started_in_background: launch.to_tray,
            tv: tv::Tv::new(cx),
            guide: None,
            manager: None,
            list_dialog: None,
            setup: None,
            usage: setup::Usage::BOTH,
            settings_host: Default::default(),
            vod: Default::default(),
            youtube: Default::default(),
            platform_quality: Default::default(),
            seek: Default::default(),
            rec: Default::default(),
            timeshift: Default::default(),
            catchup: Default::default(),
            multiview: Default::default(),
            shape: Default::default(),
            subtitles: subtitles::Subtitles::new(crate::args::get().has("--subtitles")),
            teletext: Default::default(),
            updates_started: false,
            sync: Default::default(),
            share: Default::default(),
            sat_ip: Default::default(),
            tour: None,
            ambient: Default::default(),
            copyright: Default::default(),
            tour_refocus: false,
            _appearance: None,
            _window_watch: Vec::new(),
        }
    }

    fn palette(&self, window: &Window) -> Palette {
        Palette::new(theme::is_dark(self.theme_mode, window.appearance()))
    }

    /// Why closing the window keeps the program in the notification area; none when it ends.
    fn background_on_close(&self) -> Option<&'static str> {
        if self.quit_requested {
            None
        } else if self.sharing && self.sharing_close_action() != Some(alptra_engine::share::share_stores::ShareCloseAction::Quit) {
            // "Ask" keeps it shared too: the choice is the settings page's.
            Some(t("The satellite receiver is still shared. Click the icon to bring the window back."))
        } else if self.recording {
            Some(t("Recording goes on in the background. Click the icon to bring the window back."))
        } else {
            None
        }
    }

    /// The window away, the picture and the sound stopped; sharing and recording left running.
    fn go_to_background(&mut self, balloon: &str, cx: &mut Context<Self>) {
        self.in_background = true;
        // Nothing is watched here any more: the receiver is the network's, unless a recording holds it.
        if !self.recording {
            self.release_local_viewer();
            self.stop_network_watching();
        }
        self.end_multiview_for_background();
        self.reset_shape_for_background();
        self.stop_for_background(cx);
        log::info!("closing: kept in the background");
        self.update_tray();
        // Once the server has let this PC's viewer go, the tip says so.
        tv::after(cx, std::time::Duration::from_secs(1), |app, _| app.update_tray());
        self.update_sync_away(false);
        desktop::balloon("Alptra TV", balloon);
    }

    /// The window is back: what was on it plays again.
    fn came_back(&mut self, cx: &mut Context<Self>) {
        if !self.in_background {
            return;
        }
        self.in_background = false;
        log::info!("background: the window is back");
        self.update_tray();
        self.update_sync_away(false);
        self.restore_after_background(cx);
    }

    /// What the icon's tool tip says: recording, preparing, sharing, waiting in the background, or nothing;
    /// and its marks for recording and the receiver in use. Told only of a change.
    fn update_tray(&mut self) {
        let tip = self.recording_tip().or_else(|| self.sharing_tip()).unwrap_or_else(|| {
            if self.in_background { t("Alptra TV — in the background").to_owned() } else { "Alptra TV".to_owned() }
        });
        desktop::set_badges(self.recording_running(), self.share_has_viewers());
        if let Some((tip, _)) = self.tray_changed(tip) {
            desktop::set_tip(&tip);
        }
    }

    fn run(&mut self, command: Command, cx: &mut Context<Self>) {
        match command {
            Command::Show => shell::show(cx),
            // Locked, the window is all there is to show.
            Command::Recordings | Command::StopRecording if self.locked() => shell::show(cx),
            Command::Recordings => {
                if shell::main_open() {
                    shell::show(cx);
                    self.set_recordings_page_visible(true, cx);
                } else {
                    // Away in the notification area: the page in a window of its own, nothing opened behind it.
                    shell::show_recordings(cx);
                }
            }
            Command::StopRecording => self.stop_recording_from_desk(cx),
            #[cfg(windows)]
            Command::TrayMenu(x, y) => self.toggle_tray_menu((x, y), cx),
            #[cfg(not(windows))]
            Command::TrayMenu(..) => {}
            Command::Exit => self.exit_from_tray(cx),
        }
    }

    /// A new window: its backdrop, and its theme following Windows'.
    fn window_opened(&mut self, frosted: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.frosted = frosted;
        Self::zoom_window_opened(window);
        self.shape_window_opened(window);
        self.start_title_clock(cx);
        // A window thread that stops answering is written to the log.
        let heart = crate::diagnostics::watch_window_thread();
        cx.spawn(async move |this, cx| loop {
            heart.beat();
            cx.background_executor().timer(std::time::Duration::from_millis(250)).await;
            if this.upgrade().is_none() {
                return;
            }
        })
        .detach();
        window.focus(&self.tv.focus);
        glass::set_dark(window, theme::is_dark(self.theme_mode, window.appearance()));
        self._appearance = Some(cx.observe_window_appearance(window, |app: &mut Self, window, cx| {
            glass::set_dark(window, theme::is_dark(app.theme_mode, window.appearance()));
            cx.notify();
        }));
        self._window_watch = vec![
            cx.observe_window_activation(window, |app: &mut Self, window, _| app.sync_window_activated(window)),
            cx.observe_window_bounds(window, |app: &mut Self, window, cx| {
                #[cfg(windows)]
                let minimised = glass::hwnd(window).is_some_and(|hwnd| unsafe {
                    windows::Win32::UI::WindowsAndMessaging::IsIconic(hwnd).as_bool()
                });
                // Not told on Wayland; a hidden window is read as away by its activation instead.
                #[cfg(not(windows))]
                let minimised = {
                    let _ = window;
                    false
                };
                app.update_sync_away(minimised);
                // Out of full screen, PiP or maximised: border drags keep the aspect ratio again.
                app.fit_docked_window(false, cx);
                // A paused picture asks for no frames of its own: the window is laid out again for its new
                // size, and once more after a change to full screen has settled.
                cx.notify();
                tv::after(cx, std::time::Duration::from_millis(200), |_, cx| cx.notify());
            }),
        ];
    }
}

impl Render for AlptraApp {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = self.palette(window);
        let framed = !window.is_fullscreen() && !self.shape.bare();
        let titlebar = framed.then(|| self.titlebar(&palette, window, cx));
        let content = div()
            .relative()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .flex()
            .flex_col()
            .map(|s| match self.lock_layer(&palette, window, cx) {
                Some(lock) => s.child(lock),
                None => s.child(self.main_window(&palette, window, cx)).children(self.settings_layer(window, cx)),
            });
        let light = self.ambient_layer(&palette, window);
        div()
            .size_full()
            .relative()
            .flex()
            .flex_col()
            .bg(glass::backdrop(&palette))
            .children(light)
            .text_color(palette.text)
            .font_family(FONT)
            // Ctrl+K from any page: the channel search.
            .on_key_down(cx.listener(|app, event: &gpui::KeyDownEvent, window, cx| {
                let keystroke = &event.keystroke;
                if keystroke.key == "k" && keystroke.modifiers.control && !keystroke.modifiers.alt && !keystroke.modifiers.shift {
                    app.focus_channel_search(window, cx);
                    cx.stop_propagation();
                }
            }))
            .children(titlebar)
            .child(div().flex_1().min_h_0().flex().child(content))
            .children(self.app_menu_layer(&palette, window, cx))
            .children(self.quick_layer(&palette, window, cx))
            .children(self.search_keyboard_layer(&palette, cx))
            .children(self.close_ask_layer(&palette, cx))
    }
}

/// Starts the icon and opens the window unless the program starts in the
/// notification area. Commands come from the icon and from other starts.
pub fn start(launch: Launch, sender: UnboundedSender<Command>, mut receiver: UnboundedReceiver<Command>, cx: &mut App) {
    let has_tray = desktop::init(sender.clone());
    let app = cx.new(|cx| {
        let mut app = AlptraApp::new(&launch, cx);
        app.lock = lock_screen::LockScreen::at_start();
        if app.lock.is_some() {
            log::info!("app lock: waiting for the password");
        } else {
            app.start_tv(cx);
        }
        app
    });
    shell::set_app(app.clone());
    capture::start(cx);

    let commands = app.downgrade();
    cx.spawn(async move |cx| {
        while let Some(command) = receiver.next().await {
            if commands.update(cx, |app, cx| app.run(command, cx)).is_err() {
                return;
            }
        }
    })
    .detach();

    if launch.to_tray && has_tray {
        app.update(cx, |app, cx| {
            app.go_to_background(t("The satellite receiver is shared from the notification area."), cx)
        });
        shell::trim_working_set(cx);
    } else {
        shell::show_at_start(cx);
    }
}

pub use settings::updates::run_installer_helper;
pub use shell::closing_leaves;

/// As the program ends: the picture stopped, the guide kept and the receiver shut down, waited for a while.
pub fn release(cx: &mut App) {
    let Some(app) = shell::app() else { return };
    let job = app.update(cx, |app, _| app.release_for_quit());
    let (done, finished) = std::sync::mpsc::channel();
    let started = std::thread::Builder::new().name("release".into()).spawn(move || {
        job();
        let _ = done.send(());
    });
    if started.is_ok() && finished.recv_timeout(std::time::Duration::from_secs(5)).is_err() {
        log::warn!("closing: the receiver and the player took too long to let go");
    }
}

/// Before the process ends.
pub fn shutdown() {
    desktop::remove();
    shell::start_again_if_asked();
    settings::updates::start_pending_installer();
}
