//! The main window. It is opened on demand and really closed when the program
//! goes to the notification area, so a hidden program keeps no window or swap chain.

use std::cell::{Cell, RefCell};
use std::time::Duration;

use gpui::{
    point, prelude::*, px, size, App, Bounds, Context, Entity, TitlebarOptions, Window, WindowBounds, WindowHandle,
    WindowOptions,
};

use super::placement::{self, MIN_HEIGHT, MIN_WIDTH};
use super::{desktop, glass, AlptraApp};

thread_local! {
    static APP: RefCell<Option<Entity<AlptraApp>>> = const { RefCell::new(None) };
    static MAIN: RefCell<Option<WindowHandle<Shell>>> = const { RefCell::new(None) };
    /// The window closing ends the program.
    static LEAVING: Cell<bool> = const { Cell::new(false) };
}

pub struct Shell {
    app: Entity<AlptraApp>,
    revealed: bool,
}

impl Render for Shell {
    fn render(&mut self, window: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        if !self.revealed {
            self.revealed = true;
            log::info!("window revealed");
            crate::splash::close();
        }
        // A window without the system's frame is resized from grips along its edges.
        let grips = cfg!(target_os = "linux")
            && !window.is_maximized()
            && !window.is_fullscreen()
            && matches!(window.window_decorations(), gpui::Decorations::Client { .. });
        gpui::div().relative().size_full().child(self.app.clone()).when(grips, |s| s.children(resize_grips()))
    }
}

fn resize_grips() -> Vec<gpui::Div> {
    use gpui::{InteractiveElement, MouseButton, ResizeEdge};
    let grip = |edge: ResizeEdge| {
        let grip = gpui::div().absolute().on_mouse_down(MouseButton::Left, move |_, window, cx| {
            cx.stop_propagation();
            window.start_window_resize(edge);
        });
        let (side, corner) = (px(5.), px(12.));
        match edge {
            ResizeEdge::Top => grip.top_0().left(corner).right(corner).h(side).cursor_ns_resize(),
            ResizeEdge::Bottom => grip.bottom_0().left(corner).right(corner).h(side).cursor_ns_resize(),
            ResizeEdge::Left => grip.left_0().top(corner).bottom(corner).w(side).cursor_ew_resize(),
            ResizeEdge::Right => grip.right_0().top(corner).bottom(corner).w(side).cursor_ew_resize(),
            ResizeEdge::TopLeft => grip.top_0().left_0().size(corner).cursor_nwse_resize(),
            ResizeEdge::TopRight => grip.top_0().right_0().size(corner).cursor_nesw_resize(),
            ResizeEdge::BottomLeft => grip.bottom_0().left_0().size(corner).cursor_nesw_resize(),
            ResizeEdge::BottomRight => grip.bottom_0().right_0().size(corner).cursor_nwse_resize(),
        }
    };
    [
        ResizeEdge::Top,
        ResizeEdge::Bottom,
        ResizeEdge::Left,
        ResizeEdge::Right,
        ResizeEdge::TopLeft,
        ResizeEdge::TopRight,
        ResizeEdge::BottomLeft,
        ResizeEdge::BottomRight,
    ]
    .map(grip)
    .into()
}

pub(super) fn set_app(app: Entity<AlptraApp>) {
    APP.with(|slot| *slot.borrow_mut() = Some(app));
}

pub(super) fn app() -> Option<Entity<AlptraApp>> {
    APP.with(|slot| slot.borrow().clone())
}

/// Runs `work` on the application with its window, when there is one; never from inside an update.
pub(super) fn with_window(cx: &mut App, work: impl FnOnce(&mut AlptraApp, &mut Window, &mut Context<AlptraApp>) + 'static) {
    let (Some(app), Some(handle)) = (app(), MAIN.with(|main| *main.borrow())) else { return };
    let _ = handle.update(cx, |_, window, cx| app.update(cx, |app, cx| work(app, window, cx)));
}

/// Opens the window, or brings it to the front.
pub fn show(cx: &mut App) {
    cx.defer(open);
}

/// The window at start, opened at once: a deferred open waits for the next event, and a locked start has
/// nothing running to bring one.
pub fn show_at_start(cx: &mut App) {
    open(cx);
}

/// Whether the window that just closed takes the program with it.
pub fn closing_leaves() -> bool {
    LEAVING.get() || !desktop::has_tray()
}

thread_local! {
    static RESTART: Cell<bool> = const { Cell::new(false) };
}

/// Leaves and starts the program again, the new one waiting for this one to end: for a reset or a restore
/// waiting for the next start.
pub fn restart(cx: &mut App) {
    log::info!("restarting for maintenance");
    RESTART.set(true);
    quit(cx);
}

/// As the program ends: the new one started when a restart was asked for.
pub fn start_again_if_asked() {
    if !RESTART.get() {
        return;
    }
    let Some(program) = super::settings::updates::launcher() else { return };
    let folder = program.parent().map(std::path::Path::to_path_buf).unwrap_or_default();
    let started = std::process::Command::new(&program)
        .args(["--after-pid", &std::process::id().to_string()])
        .current_dir(folder)
        .spawn();
    if let Err(e) = started {
        log::warn!("restart failed: {e}");
    }
}

/// Leaves for good: the window closes without asking, and the program ends.
pub fn quit(cx: &mut App) {
    LEAVING.set(true);
    let window = MAIN.with(|main| main.borrow_mut().take());
    if let Some(handle) = window {
        if handle.update(cx, |_, window, _| window.remove_window()).is_ok() {
            // The program ends as the window goes (see `closing_leaves`).
            return;
        }
    }
    cx.quit();
}

/// The picture's shape and the list's share the window opens with, from the stored settings: 4:3 when that is
/// chosen, otherwise 16:9, which a stream of another shape corrects once it is known.
fn start_shape() -> (f64, f64) {
    use alptra_engine::catalog::ChannelCatalog;
    let (aspect, panel) = ChannelCatalog::open(None)
        .map(|c| (c.setting_int("video_aspect", 0), c.setting_int("panel_width", 26)))
        .unwrap_or((0, 26));
    let shape = if aspect == 3 { 4. / 3. } else { 16. / 9. };
    (shape, panel.clamp(15, 50) as f64)
}

/// The primary screen's work area and its scale.
#[cfg(windows)]
fn work_area(_: &App) -> Option<(placement::Rect, f32)> {
    placement::primary_work_area()
}

/// The primary screen, in logical pixels already; the panels it has are not known here.
#[cfg(not(windows))]
fn work_area(cx: &App) -> Option<(placement::Rect, f32)> {
    let b = cx.primary_display()?.bounds();
    let at = |p: gpui::Pixels| f32::from(p).round() as i32;
    Some((placement::Rect { x: at(b.origin.x), y: at(b.origin.y), width: at(b.size.width), height: at(b.size.height) }, 1.0))
}

fn bounds(cx: &App) -> Bounds<gpui::Pixels> {
    match work_area(cx) {
        Some((work, scale)) => {
            // The window's client area, in effective pixels, centred on the work area.
            let (shape, sidebar) = start_shape();
            let logical = |pixels: i32| pixels as f64 / scale as f64;
            let (w, h) = placement::start_size_shaped((logical(work.width), logical(work.height)), shape, Some(sidebar));
            let x = logical(work.x) + (logical(work.width) - w) / 2.;
            let y = logical(work.y) + (logical(work.height) - h) / 2.;
            Bounds { origin: point(px(x as f32), px(y as f32)), size: size(px(w as f32), px(h as f32)) }
        }
        None => Bounds::centered(None, size(px(1280.), px(800.)), cx),
    }
}

fn open(cx: &mut App) {
    let Some(app) = app() else { return };
    let existing = MAIN.with(|main| *main.borrow());
    if let Some(handle) = existing {
        if handle.update(cx, |_, window, cx| glass::reveal(window, cx)).is_ok() {
            app.update(cx, |app, cx| app.came_back(cx));
            return;
        }
    }
    LEAVING.set(false);
    let options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(bounds(cx))),
        titlebar: Some(TitlebarOptions {
            title: Some("Alptra TV".into()),
            appears_transparent: true,
            // Centred in the title bar.
            traffic_light_position: Some(gpui::point(px(16.), px((super::chrome::TITLEBAR_H - 14.) / 2.))),
        }),
        window_min_size: Some(size(px(MIN_WIDTH), px(MIN_HEIGHT))),
        // The window draws its own title bar there too.
        window_decorations: cfg!(target_os = "linux").then_some(gpui::WindowDecorations::Client),
        #[cfg(target_os = "linux")]
        app_id: Some("alptra-tv-app".into()),
        ..Default::default()
    };
    let window_app = app.clone();
    let opened = cx.open_window(options, move |window, cx| {
        let frosted = glass::frost(window);
        window.on_window_should_close(cx, should_close);
        window_app.update(cx, |app, cx| app.window_opened(frosted, window, cx));
        cx.new(|_| Shell { app: window_app.clone(), revealed: false })
    });
    match opened {
        Ok(handle) => {
            MAIN.with(|main| *main.borrow_mut() = Some(handle));
            app.update(cx, |app, cx| app.came_back(cx));
            cx.activate(true);
        }
        Err(e) => {
            log::warn!("the window could not be opened: {e}");
        }
    }
}

/// Closing goes to the notification area while sharing or recording needs the
/// program; otherwise it ends the program.
fn should_close(_: &mut Window, cx: &mut App) -> bool {
    // Sharing with the setting on asking: the window stays until the question is answered.
    if let Some(app) = app().filter(|app| app.read(cx).close_needs_asking()) {
        cx.defer(move |cx| app.update(cx, |app, cx| app.ask_on_close(cx)));
        return false;
    }
    let balloon = app().and_then(|app| app.read(cx).background_on_close());
    match balloon {
        Some(balloon) if desktop::has_tray() => {
            LEAVING.set(false);
            if let Some(app) = app() {
                cx.defer(move |cx| app.update(cx, |app, cx| app.go_to_background(balloon, cx)));
            }
        }
        _ => {
            LEAVING.set(true);
            log::info!("closing: the program ends");
        }
    }
    MAIN.with(|main| *main.borrow_mut() = None);
    cx.defer(|cx| {
        cx.clear_assets();
        trim_working_set(cx);
    });
    true
}

/// The title bar's close where the system does not handle it: the same rules as the system's.
pub(super) fn request_close(window: &mut Window, cx: &mut App) {
    if should_close(window, cx) {
        window.remove_window();
    }
}

/// The window goes and the program stays in the notification area, as the X does while sharing.
pub fn close_to_background(balloon: &'static str, cx: &mut App) {
    LEAVING.set(false);
    let window = MAIN.with(|main| main.borrow_mut().take());
    if let Some(handle) = window {
        let _ = handle.update(cx, |_, window, _| window.remove_window());
    }
    if let Some(app) = app() {
        app.update(cx, |app, cx| app.go_to_background(balloon, cx));
    }
    cx.defer(|cx| {
        cx.clear_assets();
        trim_working_set(cx);
    });
}

/// Hands unused pages back to the system once the freed memory settles.
pub fn trim_working_set(cx: &mut App) {
    cx.spawn(async move |cx| {
        cx.background_executor().timer(Duration::from_secs(2)).await;
        if MAIN.with(|main| main.borrow().is_some()) {
            return;
        }
        #[cfg(windows)]
        {
            use windows::Win32::System::Threading::{GetCurrentProcess, SetProcessWorkingSetSize};
            unsafe {
                let _ = SetProcessWorkingSetSize(GetCurrentProcess(), usize::MAX, usize::MAX);
            }
        }
    })
    .detach();
}

thread_local! {
    static RECORDINGS: RefCell<Option<WindowHandle<RecordingsWindow>>> = const { RefCell::new(None) };
}

/// The recordings page in a window of its own, for the notification area's menu: there while the main
/// window is away and a recording carries on without it.
pub struct RecordingsWindow {
    app: Entity<AlptraApp>,
    _watch: gpui::Subscription,
}

impl Render for RecordingsWindow {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let page = self.app.update(cx, |app, cx| {
            let palette = app.palette(window);
            let page = app.recordings_page(&palette, window, cx);
            (palette, page)
        });
        let (palette, page) = page;
        // The page's own back button closes the page, and the window with it.
        if page.is_none() {
            RECORDINGS.with(|slot| *slot.borrow_mut() = None);
            window.remove_window();
        }
        gpui::div().size_full().flex().flex_col().bg(palette.window).text_color(palette.text).children(page)
    }
}

/// Opens the recordings window, or brings it to the front.
pub fn show_recordings(cx: &mut App) {
    cx.defer(|cx| {
        let Some(app) = app() else { return };
        let existing = RECORDINGS.with(|slot| *slot.borrow());
        if let Some(handle) = existing {
            if handle.update(cx, |_, window, _| window.activate_window()).is_ok() {
                return;
            }
        }
        app.update(cx, |app, cx| app.set_recordings_page_visible(true, cx));
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(Bounds::centered(None, size(px(880.), px(780.)), cx))),
            titlebar: Some(TitlebarOptions {
                title: Some(format!("{} — Alptra TV", crate::i18n::t("Recordings")).into()),
                appears_transparent: false,
                traffic_light_position: None,
            }),
            window_min_size: Some(size(px(480.), px(400.))),
            ..Default::default()
        };
        let window_app = app.clone();
        let opened = cx.open_window(options, move |window, cx| {
            window.on_window_should_close(cx, |_, cx| {
                RECORDINGS.with(|slot| *slot.borrow_mut() = None);
                // Closed by its X: the page goes with it unless the main window shows it.
                if let Some(app) = self::app().filter(|_| !main_open()) {
                    cx.defer(move |cx| app.update(cx, |app, cx| app.set_recordings_page_visible(false, cx)));
                }
                true
            });
            cx.new(|cx| {
                let watch = cx.observe(&window_app, |_, _, cx| cx.notify());
                RecordingsWindow { app: window_app.clone(), _watch: watch }
            })
        });
        match opened {
            Ok(handle) => {
                RECORDINGS.with(|slot| *slot.borrow_mut() = Some(handle));
                cx.activate(true);
            }
            Err(e) => log::warn!("the recordings window could not be opened: {e}"),
        }
    });
}

/// Whether the main window is open now.
pub fn main_open() -> bool {
    MAIN.with(|main| main.borrow().is_some())
}
