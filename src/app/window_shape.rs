//! Picture in picture and the frameless window: both drop the title and status bars, give the picture every
//! pixel and are dragged by the picture. PiP is a small always-on-top window with the picture's shape;
//! frameless is an ordinary window that takes the picture's shape while the list is closed.
//!
//! The window is moved and sized from a spawned task outside the app's update: the system answers a move with
//! messages that the window's own handlers read the app in.

// Without a window handle elsewhere, the border drag's shape rules go unused there.
#![cfg_attr(not(windows), allow(dead_code))]

use std::sync::atomic::{AtomicI32, AtomicU64, Ordering};

use gpui::{div, prelude::*, px, AnyElement, Context, Window};
#[cfg(windows)]
#[path = "window_shape_win.rs"]
mod native;
/// Elsewhere the window has no handle here: picture in picture and the frameless window stay off, and the
/// window keeps the size the user gives it.
#[cfg(not(windows))]
mod native {
    use gpui::Window;

    use super::Rect;

    #[derive(Clone, Copy)]
    pub struct Handle(pub *mut std::ffi::c_void);

    pub fn of(_: &Window) -> Option<Handle> {
        None
    }
    pub fn handle(hwnd: isize) -> Handle {
        Handle(hwnd as *mut _)
    }
    pub fn window_rect(_: Handle) -> Option<Rect> {
        None
    }
    pub fn client_size(_: Handle) -> Option<(i32, i32)> {
        None
    }
    pub fn work_of_window(_: Handle) -> Option<Rect> {
        None
    }
    pub fn work_at(_: i32, _: i32) -> Option<Rect> {
        None
    }
    pub fn dpi_scale(_: Handle) -> f64 {
        1.0
    }
    pub fn cursor() -> (i32, i32) {
        (0, 0)
    }
    pub fn zoomed(_: Handle) -> bool {
        false
    }
    pub fn set_pos(_: Handle, _: Option<Rect>, _: Option<bool>) {}
    pub fn restore(_: Handle) {}
    pub fn maximise(_: Handle) {}
    pub fn iconic(_: Handle) -> bool {
        false
    }
    pub fn toggle_maximised(_: Handle) {}
    pub fn minimise(_: Handle) {}
    pub fn close(_: Handle) {}
    pub fn hook(_: Handle) -> bool {
        false
    }
}
use native::{client_size, cursor, dpi_scale, handle, set_pos, window_rect, work_at, work_of_window, zoomed, Handle};

use super::placement::Rect;
use super::tv;
use super::ui::icon;
use super::AlptraApp;
use crate::i18n::t;

/// In effective pixels: the width picture in picture first opens at, and the narrowest the bar still fits in.
const PIP_WIDTH: f64 = 480.;
const PIP_MIN_WIDTH: f64 = 400.;
/// Picture in picture's first place: the screen's bottom right corner, this far in.
const PIP_MARGIN: f64 = 24.;
const FRAMELESS_MIN_WIDTH: f64 = 400.;
/// How far a press moves before it drags the window rather than clicks.
const DRAG_THRESHOLD: i32 = 4;

const WMSZ_LEFT: u32 = 1;
const WMSZ_RIGHT: u32 = 2;
const WMSZ_TOP: u32 = 3;
const WMSZ_TOPLEFT: u32 = 4;
const WMSZ_TOPRIGHT: u32 = 5;
const WMSZ_BOTTOM: u32 = 6;
const WMSZ_BOTTOMLEFT: u32 = 7;

/// The shape the border drag keeps, width over height's bits (0 when free), and the narrowest client area.
static LOCK_ASPECT: AtomicU64 = AtomicU64::new(0);
static LOCK_MIN_WIDTH: AtomicI32 = AtomicI32::new(0);
/// Framed, the list's share of the width (negative without the list) and the window's scale, as bits: the
/// picture's shape is then kept with the title bar, the list and the bar round it.
static LOCK_SIDEBAR: AtomicU64 = AtomicU64::new(0);
static LOCK_SCALE: AtomicU64 = AtomicU64::new(0);
/// In effective pixels: the narrowest framed window that keeps the picture's shape.
const DOCKED_MIN_WIDTH: f64 = 760.;

#[derive(Default)]
pub struct WindowShape {
    hwnd: isize,
    /// The window's easing into a shape: a newer one stops the one under way.
    easing: u64,
    pub pip: bool,
    pub frameless: bool,
    /// The framed window's place, given back as picture in picture ends, and whether it filled the screen.
    normal_bounds: Option<Rect>,
    normal_maximized: bool,
    /// Where picture in picture was last left: its place and its client size, for this session.
    pip_bounds: Option<Rect>,
    sidebar_before_frameless: bool,
    /// The framed window's place, given back with the frame.
    framed_bounds: Option<Rect>,
    /// The picture shape the window without a frame was last fitted to.
    fitted_shape: f64,
    fit_queued: bool,
    drag: Option<Drag>,
    /// The last press moved the window, so its click is not one.
    pub drag_moved: bool,
}

#[derive(Clone, Copy)]
struct Drag {
    cursor: (i32, i32),
    window: (i32, i32),
}

/// A rectangle by its edges, as the system proposes one while the border is dragged.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Edges {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

/// The picture in picture window's shape: what the picture fills it with. 16:9, Fill and Zoom fill a 16:9
/// window, 4:3 a 4:3 one, Original and As broadcast the stream's own shape.
pub fn pip_aspect(aspect: i32, stream: Option<(u32, u32)>) -> f64 {
    match aspect {
        3 => 4.0 / 3.0,
        0 | 4 => stream
            .filter(|(w, h)| *w > 0 && *h > 0)
            .map_or(16.0 / 9.0, |(w, h)| (w as f64 / h as f64).clamp(1.0, 2.4)),
        _ => 16.0 / 9.0,
    }
}

/// The proposed rectangle corrected to the shape: the dragged edge moves, the one opposite stays.
#[cfg(test)]
fn correct_sizing(edge: u32, proposed: Edges, frame: (i32, i32), aspect: f64, min_width: i32) -> Edges {
    correct_to(edge, proposed, frame, min_width, |w| w / aspect, |h| h * aspect)
}

/// The framed window's client height for a client width, in effective pixels: the picture of `shape` at the
/// width the list leaves, with the title bar, the gutter and the bar under it.
pub fn docked_height(width: f64, shape: f64, sidebar: Option<f64>) -> f64 {
    use super::chrome::{GUTTER, TITLEBAR_H};
    use super::stage::{dock_height, sidebar_width, DOCK_GAP};
    let side = sidebar.map_or(0., |p| sidebar_width(width as f32, p as f32) as f64);
    let stage_w = (width - side - 2. * GUTTER as f64).max(1.);
    stage_w / shape + (TITLEBAR_H + 2. * GUTTER + DOCK_GAP + dock_height(stage_w as f32)) as f64
}

/// The framed window's client width for a client height: what `docked_height` gives that height for.
pub fn docked_width(height: f64, shape: f64, sidebar: Option<f64>) -> f64 {
    let (mut low, mut high) = (1., 20000.);
    for _ in 0..40 {
        let mid = (low + high) / 2.;
        if docked_height(mid, shape, sidebar) < height {
            low = mid;
        } else {
            high = mid;
        }
    }
    (low + high) / 2.
}

/// The border drag corrected by the shape's two rules, in client pixels.
fn correct_to(
    edge: u32,
    proposed: Edges,
    frame: (i32, i32),
    min_width: i32,
    height_for: impl Fn(f64) -> f64,
    width_for: impl Fn(f64) -> f64,
) -> Edges {
    let mut width = ((proposed.right - proposed.left - frame.0).max(1)) as f64;
    let mut height = ((proposed.bottom - proposed.top - frame.1).max(1)) as f64;
    match edge {
        WMSZ_LEFT | WMSZ_RIGHT => height = height_for(width),
        WMSZ_TOP | WMSZ_BOTTOM => width = width_for(height),
        // A corner follows whichever way the pointer has gone further.
        _ if width > width_for(height) => height = height_for(width),
        _ => width = width_for(height),
    }
    if width < min_width as f64 {
        width = min_width as f64;
        height = height_for(width);
    }
    let outer_width = width.round() as i32 + frame.0;
    let outer_height = height.round() as i32 + frame.1;
    let mut fixed = proposed;
    if matches!(edge, WMSZ_LEFT | WMSZ_TOPLEFT | WMSZ_BOTTOMLEFT) {
        fixed.left = fixed.right - outer_width;
    } else {
        fixed.right = fixed.left + outer_width;
    }
    if matches!(edge, WMSZ_TOP | WMSZ_TOPLEFT | WMSZ_TOPRIGHT) {
        fixed.top = fixed.bottom - outer_height;
    } else {
        fixed.bottom = fixed.top + outer_height;
    }
    fixed
}

/// A place kept on the screen: as far in as it has to be, never off its left or top.
pub fn clamp_into(at: (i32, i32), size: (i32, i32), work: Rect) -> (i32, i32) {
    (
        at.0.clamp(work.x, work.x.max(work.x + work.width - size.0)),
        at.1.clamp(work.y, work.y.max(work.y + work.height - size.1)),
    )
}

/// Picture in picture's outer rectangle. Its width is kept and its height follows the shape; placed, it goes
/// where it was last left, or the first time to the screen's bottom right corner.
pub fn pip_rect(
    client_width: i32,
    aspect: f64,
    min_width: i32,
    frame: (i32, i32),
    at: (i32, i32),
    work: Rect,
    corner_margin: Option<i32>,
) -> Rect {
    let width = client_width.max(min_width);
    let height = (width as f64 / aspect).round() as i32;
    let outer = (width + frame.0, height + frame.1);
    let at = match corner_margin {
        Some(margin) => (work.x + work.width - outer.0 - margin, work.y + work.height - outer.1 - margin),
        None => at,
    };
    let (x, y) = clamp_into(at, outer, work);
    Rect { x, y, width: outer.0, height: outer.1 }
}

/// The window without a frame fitted to the picture's shape: its height stays and its width follows, about
/// the same centre, within the narrowest it may be and the screen. None when it is that size already.
pub fn frameless_rect(settled: Rect, client: (i32, i32), frame: (i32, i32), work: Rect, shape: f64, min_width: f64) -> Option<Rect> {
    let mut height = (client.1 as f64).min((work.height - frame.1) as f64);
    let width = (height * shape).clamp(min_width, min_width.max(((work.width - frame.0) as f64).max(1.)));
    if (width - height * shape).abs() >= 0.5 {
        height = width / shape;
    }
    let outer = (width.round() as i32 + frame.0, height.round() as i32 + frame.1);
    let at = (settled.x + (settled.width - outer.0) / 2, settled.y + (settled.height - outer.1) / 2);
    let (x, y) = clamp_into(at, outer, work);
    if settled.width == outer.0 && settled.height == outer.1 {
        return None;
    }
    Some(Rect { x, y, width: outer.0, height: outer.1 })
}

/// The framed window fitted to the picture: its height stays and its width follows, the left edge kept,
/// within the narrowest it may be and the screen. None when it is that size already.
pub fn docked_rect(
    settled: Rect,
    client: (i32, i32),
    frame: (i32, i32),
    work: Rect,
    scale: f64,
    shape: f64,
    sidebar: Option<f64>,
) -> Option<Rect> {
    let max_width = ((work.width - frame.0) as f64 / scale).max(DOCKED_MIN_WIDTH);
    let max_height = ((work.height - frame.1) as f64 / scale).max(1.);
    let mut height = (client.1 as f64 / scale).min(max_height);
    let wanted = docked_width(height, shape, sidebar);
    let width = wanted.clamp(DOCKED_MIN_WIDTH, max_width);
    if (width - wanted).abs() >= 0.5 {
        height = docked_height(width, shape, sidebar).min(max_height);
    }
    let outer = ((width * scale).round() as i32 + frame.0, (height * scale).round() as i32 + frame.1);
    if (settled.width - outer.0).abs() <= 1 && (settled.height - outer.1).abs() <= 1 {
        return None;
    }
    let (x, y) = clamp_into((settled.x, settled.y), outer, work);
    Some(Rect { x, y, width: outer.0, height: outer.1 })
}

// --- the window itself ---

/// What lies round the client area: the window's size less the client's.
fn frame(hwnd: Handle) -> (i32, i32) {
    match (window_rect(hwnd), client_size(hwnd)) {
        (Some(outer), Some(client)) => ((outer.width - client.0).max(0), (outer.height - client.1).max(0)),
        _ => (0, 0),
    }
}

/// Physical pixels to the window's effective ones: the screen's DPI and Windows' text size, as the window lays
/// itself out.
fn scale(hwnd: Handle) -> f64 {
    dpi_scale(hwnd) * UI_ZOOM.get() as f64
}

thread_local! {
    /// The interface's own size on top of the display's: Settings › Interface size.
    static UI_ZOOM: std::cell::Cell<f32> = const { std::cell::Cell::new(1.0) };
}

impl AlptraApp {
    /// Settings › Interface size: the whole window drawn larger or smaller, 130 as designed.
    pub(super) fn set_interface_size(&mut self, percent: i32, cx: &mut Context<Self>) {
        self.tv.settings.font_scale = percent;
        let zoom = percent.clamp(80, 200) as f32 / 130.0;
        UI_ZOOM.set(zoom);
        log::info!("interface size {percent}%: zoom {zoom:.3}");
        cx.defer(move |cx| {
            super::shell::with_window(cx, move |app, window, cx| {
                window.set_ui_zoom(zoom);
                app.shape.fitted_shape = 0.;
                app.fit_docked_window(true, cx);
                cx.notify();
            })
        });
    }

    /// The window fitted again to the picture, its last fit forgotten.
    pub(super) fn refit_window(&mut self, cx: &mut Context<Self>) {
        self.shape.fitted_shape = 0.;
        self.fit_docked_window(true, cx);
    }

    /// Settings › Panel transparency.
    pub(super) fn set_transparency(&mut self, percent: i32, cx: &mut Context<Self>) {
        self.tv.settings.transparency = percent;
        super::glass::set_transparency(percent);
        cx.notify();
    }

    /// The interface's size given to a window just opened.
    pub(super) fn zoom_window_opened(window: &mut Window) {
        window.set_ui_zoom(UI_ZOOM.get());
    }
}

/// The shape a border drag keeps; none frees it.
fn lock(aspect: Option<f64>, min_width: i32) {
    LOCK_SCALE.store(0, Ordering::Relaxed);
    LOCK_MIN_WIDTH.store(min_width, Ordering::Relaxed);
    LOCK_ASPECT.store(aspect.filter(|a| *a > 0.).map_or(0, f64::to_bits), Ordering::Relaxed);
}

/// The framed window's shape for the border drag: the picture's, with what lies round it.
fn lock_docked(shape: f64, sidebar: Option<f64>, scale: f64) {
    LOCK_SIDEBAR.store(sidebar.unwrap_or(-1.).to_bits(), Ordering::Relaxed);
    LOCK_SCALE.store(scale.to_bits(), Ordering::Relaxed);
    LOCK_MIN_WIDTH.store((DOCKED_MIN_WIDTH * scale).round() as i32, Ordering::Relaxed);
    LOCK_ASPECT.store(shape.to_bits(), Ordering::Relaxed);
}

/// The kept shape's two rules in client pixels: the height for a width, and the width for a height.
type Rule = Box<dyn Fn(f64) -> f64>;

fn locked_rules(aspect: f64) -> (Rule, Rule) {
    let scale = f64::from_bits(LOCK_SCALE.load(Ordering::Relaxed));
    if scale <= 0. {
        return (Box::new(move |w| w / aspect), Box::new(move |h| h * aspect));
    }
    let sidebar = Some(f64::from_bits(LOCK_SIDEBAR.load(Ordering::Relaxed))).filter(|p| *p >= 0.);
    (
        Box::new(move |w| docked_height(w / scale, aspect, sidebar) * scale),
        Box::new(move |h| docked_width(h / scale, aspect, sidebar) * scale),
    )
}

/// Runs window work outside the application's update, then hands what it found back to the window.
fn on_window<R: 'static>(
    cx: &mut Context<AlptraApp>,
    work: impl FnOnce() -> R + 'static,
    then: impl FnOnce(&mut AlptraApp, R, &mut Context<AlptraApp>) + 'static,
) {
    cx.spawn(async move |this, cx| {
        let found = work();
        let _ = this.update(cx, |app, cx| then(app, found, cx));
    })
    .detach();
}

/// How long the window takes to ease into a new shape.
const EASE: std::time::Duration = std::time::Duration::from_millis(250);

/// The window eased into its new place and size, or moved at once when Settings › Animate the window's shape
/// is off. A newer move takes over from one under way.
fn ease_later(app: &mut AlptraApp, cx: &mut Context<AlptraApp>, hwnd: Handle, to: Rect) {
    let Some(from) = window_rect(hwnd).filter(|_| app.tv.settings.animate_window_shape) else {
        return place_later(cx, hwnd, Some(to), None);
    };
    if from == to {
        return;
    }
    app.shape.easing += 1;
    let run = app.shape.easing;
    let raw = hwnd.0 as isize;
    let began = std::time::Instant::now();
    cx.spawn(async move |this, cx| loop {
        let t = (began.elapsed().as_secs_f64() / EASE.as_secs_f64()).min(1.0);
        let eased = 1.0 - (1.0 - t).powi(3);
        let mix = |a: i32, b: i32| a + ((b - a) as f64 * eased).round() as i32;
        let step = Rect { x: mix(from.x, to.x), y: mix(from.y, to.y), width: mix(from.width, to.width), height: mix(from.height, to.height) };
        let current = this.update(cx, |app, _| app.shape.easing == run).unwrap_or(false);
        if !current {
            return;
        }
        set_pos(handle(raw), Some(step), None);
        if t >= 1.0 {
            return;
        }
        cx.background_executor().timer(std::time::Duration::from_millis(15)).await;
    })
    .detach();
}

/// Moves the window outside the application's update.
fn place_later(cx: &mut Context<AlptraApp>, hwnd: Handle, rect: Option<Rect>, topmost: Option<bool>) {
    let raw = hwnd.0 as isize;
    on_window(cx, move || set_pos(handle(raw), rect, topmost), |_, _, _| {});
}

impl WindowShape {
    fn hwnd(&self) -> Option<Handle> {
        (self.hwnd != 0).then(|| handle(self.hwnd))
    }

    /// The bar lies over the picture: no frame round the window, or the picture in picture.
    pub fn bare(&self) -> bool {
        self.pip || self.frameless
    }
}

impl AlptraApp {
    /// A new window: its handle kept, and the shape lock hooked in.
    pub(super) fn shape_window_opened(&mut self, window: &Window) {
        let Some(hwnd) = native::of(window) else { return };
        self.shape.hwnd = hwnd.0 as isize;
        lock(None, 0);
        if !native::hook(hwnd) {
            log::warn!("window shape: the border drag cannot keep a shape");
        }
    }

    pub(super) fn toggle_pip(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let on = !self.shape.pip;
        self.set_pip(on, window, cx);
    }

    /// A small window of the picture alone above everything else, with the picture's shape kept while it
    /// is resized; the two buttons a title bar would carry sit in the corner of the picture.
    pub(super) fn set_pip(&mut self, on: bool, window: &mut Window, cx: &mut Context<Self>) {
        if on == self.shape.pip {
            return;
        }
        if on {
            if window.is_fullscreen() {
                // Full screen gives the window back on its own time; picture in picture follows it.
                window.toggle_fullscreen();
                tv::after(cx, std::time::Duration::from_millis(400), |_, cx| {
                    cx.defer(|cx| super::shell::with_window(cx, |app, window, cx| app.set_pip(true, window, cx)));
                });
                return;
            }
            if self.shape.frameless {
                self.set_frameless(false, window, cx);
            }
            self.set_guide_visible(false, cx);
            self.close_manager(cx);
            self.close_settings(cx);
        }
        self.shape.pip = on;
        self.tv.overlay_list = false;
        let Some(hwnd) = self.shape.hwnd() else { return };
        let raw = hwnd.0 as isize;
        if on {
            on_window(
                cx,
                move || {
                    // A maximised window is restored first, so its restored place is what comes back.
                    let hwnd = handle(raw);
                    let maximized = zoomed(hwnd);
                    if maximized {
                        native::restore(hwnd);
                    }
                    let bounds = window_rect(hwnd);
                    set_pos(hwnd, None, Some(true));
                    (maximized, bounds)
                },
                |app, (maximized, bounds), cx| {
                    app.shape.normal_maximized = maximized;
                    app.shape.normal_bounds = bounds;
                    app.fit_pip_window(true, cx);
                },
            );
        } else {
            let client = client_size(hwnd);
            let at = window_rect(hwnd);
            if let (Some(client), Some(at)) = (client, at) {
                self.shape.pip_bounds = Some(Rect { x: at.x, y: at.y, width: client.0, height: client.1 });
            }
            lock(None, 0);
            let normal = self.shape.normal_bounds.take();
            let maximized = self.shape.normal_maximized;
            on_window(
                cx,
                move || {
                    let hwnd = handle(raw);
                    set_pos(hwnd, normal, Some(false));
                    if maximized {
                        native::maximise(hwnd);
                    }
                },
                |_, _, _| {},
            );
        }
        log::info!("pip {}", if on { "on" } else { "off" });
        // The button pressed for it was under the pointer; the window moved away from under it with no leave.
        self.tv.pointer_on_bar = false;
        self.show_controls(None, cx);
        cx.notify();
    }

    /// The picture in picture window's shape, from the picture's.
    fn current_pip_aspect(&self) -> f64 {
        let stream = self.tv.media.as_ref().and_then(|m| m.video.as_ref()).map(|v| (v.width, v.height));
        pip_aspect(self.tv.settings.aspect, stream)
    }

    /// Gives picture in picture the picture's shape; placed, it goes where it was last left.
    fn fit_pip_window(&mut self, place: bool, cx: &mut Context<Self>) {
        if !self.shape.pip {
            return;
        }
        let Some(hwnd) = self.shape.hwnd() else { return };
        let aspect = self.current_pip_aspect();
        let scale = scale(hwnd);
        let min_width = (PIP_MIN_WIDTH * scale).round() as i32;
        lock(Some(aspect), min_width);
        let frame = frame(hwnd);
        let Some(now) = window_rect(hwnd) else { return };
        let Some(client) = client_size(hwnd) else { return };
        let (width, at, work, corner) = if place {
            let width = self.shape.pip_bounds.map_or((PIP_WIDTH * scale).round() as i32, |b| b.width);
            match self.shape.pip_bounds {
                Some(last) => (width, (last.x, last.y), work_at(last.x, last.y), None),
                None => (width, (now.x, now.y), work_of_window(hwnd), Some((PIP_MARGIN * scale).round() as i32)),
            }
        } else {
            (client.0, (now.x, now.y), work_of_window(hwnd), None)
        };
        let Some(work) = work else { return };
        let rect = pip_rect(width, aspect, min_width, frame, at, work, corner);
        if !place && rect.width == now.width && (rect.height - now.height).abs() <= 1 {
            return;
        }
        place_later(cx, hwnd, Some(rect), None);
        if !place {
            log::info!("pip fitted: {}x{}, aspect {aspect:.3}", rect.width - frame.0, rect.height - frame.1);
        }
    }

    /// The picture's shape may have changed: the window follows it.
    pub(super) fn follow_picture_shape(&mut self, cx: &mut Context<Self>) {
        if self.shape.pip {
            self.fit_pip_window(false, cx);
        } else {
            self.fit_window_shape(cx);
        }
    }

    pub(super) fn toggle_frameless(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let on = !self.shape.frameless;
        self.set_frameless(on, window, cx);
    }

    /// A window with nothing round it: the picture to every edge, like full screen but still a window. The title
    /// bar's buttons come up in the corner with the bar; the list goes with the frame and comes back with it.
    pub(super) fn set_frameless(&mut self, on: bool, window: &mut Window, cx: &mut Context<Self>) {
        if on == self.shape.frameless {
            return;
        }
        if on {
            if window.is_fullscreen() {
                window.toggle_fullscreen();
                tv::after(cx, std::time::Duration::from_millis(400), |_, cx| {
                    cx.defer(|cx| super::shell::with_window(cx, |app, window, cx| app.set_frameless(true, window, cx)));
                });
                return;
            }
            if self.shape.pip {
                self.set_pip(false, window, cx);
            }
            self.shape.sidebar_before_frameless = self.tv.sidebar_visible;
        }
        self.tv.sidebar_visible = if on { false } else { self.shape.sidebar_before_frameless };
        self.shape.frameless = on;
        self.tv.overlay_list = false;
        if let Some(hwnd) = self.shape.hwnd() {
            if on {
                self.shape.framed_bounds = (!zoomed(hwnd)).then(|| window_rect(hwnd)).flatten();
                self.shape.fitted_shape = 0.;
                self.fit_window_shape(cx);
            } else {
                lock(None, 0);
                let framed = self.shape.framed_bounds.take();
                self.shape.fitted_shape = 0.;
                if let Some(framed) = framed {
                    place_later(cx, hwnd, Some(framed), None);
                }
                self.fit_docked_window(false, cx);
            }
        }
        log::info!("frameless {}", if on { "on" } else { "off" });
        self.tv.pointer_on_bar = false;
        self.show_controls(None, cx);
        cx.notify();
    }

    /// The window without a frame is the picture: its shape, kept while its border is dragged. Left free
    /// while the list, the guide or the manager is open. Framed, see `fit_docked_window`.
    pub(super) fn fit_window_shape(&mut self, cx: &mut Context<Self>) {
        if self.shape.pip {
            return;
        }
        if !self.shape.frameless {
            self.fit_docked_window(true, cx);
            return;
        }
        let Some(hwnd) = self.shape.hwnd() else { return };
        let shape = self.frameless_shape();
        if self.tv.sidebar_visible || self.guide_open() || self.manager_open() || shape <= 0. {
            lock(None, 0);
            if shape > 0. {
                self.shape.fitted_shape = 0.;
            }
            return;
        }
        lock(Some(shape), (FRAMELESS_MIN_WIDTH * scale(hwnd)).round() as i32);
        if (shape - self.shape.fitted_shape).abs() <= 0.001 || self.shape.fit_queued {
            return;
        }
        self.shape.fit_queued = true;
        // Once the layout the change caused has settled.
        on_window(cx, || (), move |app, (), cx| {
            app.shape.fit_queued = false;
            let shape = app.frameless_shape();
            if !app.shape.frameless || app.tv.sidebar_visible || app.guide_open() || app.manager_open() || shape <= 0. || zoomed(hwnd) {
                return;
            }
            app.shape.fitted_shape = shape;
            let (Some(settled), Some(client), Some(work)) = (window_rect(hwnd), client_size(hwnd), work_of_window(hwnd)) else {
                return;
            };
            let min_width = FRAMELESS_MIN_WIDTH * scale(hwnd);
            if let Some(rect) = frameless_rect(settled, client, frame(hwnd), work, shape, min_width) {
                ease_later(app, cx, hwnd, rect);
                log::info!("window shape: frameless picture {shape:.3}, window to {}x{}", rect.width, rect.height);
            }
        });
    }

    /// The framed window with the picture's shape beside the list and over the bar, kept while the border is
    /// dragged (moved there when `place`). Free when the picture fills any space, or the guide, manager or tiles
    /// take the stage.
    pub(super) fn fit_docked_window(&mut self, place: bool, cx: &mut Context<Self>) {
        if self.shape.bare() || self.tv.was_fullscreen {
            return;
        }
        let Some(hwnd) = self.shape.hwnd() else { return };
        let shape = self.frameless_shape();
        if shape <= 0. || self.stage_covered() {
            lock(None, 0);
            self.shape.fitted_shape = 0.;
            return;
        }
        let sidebar = self.tv.sidebar_visible.then_some(self.tv.panel_width as f64);
        lock_docked(shape, sidebar, scale(hwnd));
        let key = shape + sidebar.unwrap_or(-1.) * 1000.;
        if !place || (key - self.shape.fitted_shape).abs() <= 0.001 || self.shape.fit_queued {
            return;
        }
        self.shape.fit_queued = true;
        on_window(cx, || (), move |app, (), cx| {
            app.shape.fit_queued = false;
            if app.shape.bare() || app.tv.was_fullscreen || app.stage_covered() || zoomed(hwnd) || native::iconic(hwnd) {
                return;
            }
            let (Some(settled), Some(client), Some(work)) = (window_rect(hwnd), client_size(hwnd), work_of_window(hwnd)) else {
                return;
            };
            app.shape.fitted_shape = key;
            let scale = scale(hwnd);
            if let Some(rect) = docked_rect(settled, client, frame(hwnd), work, scale, shape, sidebar) {
                ease_later(app, cx, hwnd, rect);
                log::info!("window shape: picture {shape:.3}, window {}x{} to {}x{}", settled.width, settled.height, rect.width, rect.height);
            }
        });
    }

    /// A page, the guide, the manager or the tiles in the picture's place.
    fn stage_covered(&self) -> bool {
        self.vod.open || self.recordings_page_open() || self.guide_open() || self.manager_open() || self.multiview.on
    }

    /// The shape the picture fills the window without a frame with; 0 where the stream's is not known yet.
    fn frameless_shape(&self) -> f64 {
        // Not following the picture, the window keeps a 16:9 frame.
        if !self.tv.settings.window_follows_picture {
            return 16.0 / 9.0;
        }
        let stream = self.tv.media.as_ref().and_then(|m| m.video.as_ref()).and_then(|v| v.display_aspect());
        match self.tv.settings.aspect {
            3 => 4.0 / 3.0,
            0 | 4 => stream.filter(|s| (0.5..=4.0).contains(s)).unwrap_or(0.),
            _ => 16.0 / 9.0,
        }
    }

    /// Fills the screen, or gives the size back.
    pub(super) fn toggle_maximised(&mut self) {
        let Some(hwnd) = self.shape.hwnd() else { return };
        native::toggle_maximised(hwnd);
    }

    fn minimise_window(&mut self) {
        if let Some(hwnd) = self.shape.hwnd() {
            native::minimise(hwnd);
        }
    }

    /// Closing from a corner button goes the way the title bar's close does.
    fn close_window(&mut self) {
        if let Some(hwnd) = self.shape.hwnd() {
            native::close(hwnd);
        }
    }

    /// The window went to the notification area: it comes back framed.
    pub(super) fn reset_shape_for_background(&mut self) {
        if self.shape.frameless {
            self.tv.sidebar_visible = self.shape.sidebar_before_frameless;
        }
        self.shape.pip = false;
        self.shape.frameless = false;
        self.shape.normal_bounds = None;
        self.shape.framed_bounds = None;
        self.shape.drag = None;
        self.shape.hwnd = 0;
        lock(None, 0);
    }

    // --- dragging the window by its picture ---

    /// A press on the picture: the start of a drag, while nothing round the window can be pulled instead.
    pub(super) fn shape_press(&mut self) {
        self.shape.drag_moved = false;
        self.shape.drag = None;
        if !self.shape.bare() || self.tv.pointer_on_bar {
            return;
        }
        let Some(hwnd) = self.shape.hwnd() else { return };
        // A window filling the screen is not dragged.
        if self.shape.frameless && zoomed(hwnd) {
            return;
        }
        let Some(at) = window_rect(hwnd) else { return };
        self.shape.drag = Some(Drag { cursor: cursor(), window: (at.x, at.y) });
    }

    /// The pointer moved with the button down: past a few pixels the window follows it.
    pub(super) fn shape_drag(&mut self, cx: &mut Context<Self>) {
        let Some(drag) = self.shape.drag else { return };
        let Some(hwnd) = self.shape.hwnd() else { return };
        let now = cursor();
        let (dx, dy) = (now.0 - drag.cursor.0, now.1 - drag.cursor.1);
        if !self.shape.drag_moved && dx.abs() < DRAG_THRESHOLD && dy.abs() < DRAG_THRESHOLD {
            return;
        }
        self.shape.drag_moved = true;
        let Some(size) = window_rect(hwnd) else { return };
        let to = Rect { x: drag.window.0 + dx, y: drag.window.1 + dy, width: size.width, height: size.height };
        place_later(cx, hwnd, Some(to), None);
    }

    pub(super) fn shape_release(&mut self) {
        self.shape.drag = None;
    }

    /// The corner buttons a title bar would carry, over the picture while the bar is up.
    pub(super) fn shape_caption(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if !self.tv.controls_visible || !self.shape.bare() {
            return None;
        }
        let weak = cx.entity().downgrade();
        let over = crate::theme::Palette::picture();
        let button = |id: &'static str, name: &'static str, tooltip: &str, act: fn(&mut AlptraApp, &mut Window, &mut Context<AlptraApp>)| {
            let weak = weak.clone();
            let hover = if id.ends_with("close") { over.close_hover } else { super::glass::over_picture_hover() };
            let bright = over.text;
            div()
                .id(id)
                .size(px(30.))
                .flex()
                .items_center()
                .justify_center()
                .rounded(px(super::ui::RADIUS_CONTROL))
                .cursor_pointer()
                .text_color(over.text_secondary)
                .hover(move |s| s.bg(hover).text_color(bright))
                .tooltip(super::ui::tip(tooltip.to_owned(), over))
                .on_click(move |_, window, cx| {
                    cx.stop_propagation();
                    let _ = weak.update(cx, |app, cx| act(app, window, cx));
                })
                .child(icon(name, 15.))
        };
        let mut row = super::ui::floating_glass()
            .absolute()
            .top(px(10.))
            .right(px(10.))
            .p(px(3.))
            .rounded(px(super::ui::RADIUS_CONTROL + 3.))
            .flex()
            .items_center()
            .gap(px(2.));
        if self.shape.pip {
            row = row
                .child(button("pip-back", "app-window", t("Back to window (Esc)"), |app, window, cx| app.set_pip(false, window, cx)))
                .child(button("pip-close", "x", t("Close"), |app, _, _| app.close_window()));
        } else {
            let filled = self.shape.hwnd().is_some_and(zoomed);
            row = row
                .child(button("frameless-back", "app-window", t("Back to window (Esc)"), |app, window, cx| {
                    app.set_frameless(false, window, cx)
                }))
                .child(button("frameless-min", "win-min", t("Minimise"), |app, _, _| app.minimise_window()))
                .child(button(
                    "frameless-max",
                    if filled { "win-restore" } else { "win-max" },
                    if filled { t("Restore") } else { t("Maximise") },
                    |app, _, cx| {
                        app.toggle_maximised();
                        cx.notify();
                    },
                ))
                .child(button("frameless-close", "x", t("Close"), |app, _, _| app.close_window()));
        }
        Some(row.into_any_element())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pip_shapes() {
        assert!((pip_aspect(3, Some((1920, 1080))) - 4. / 3.).abs() < 1e-9);
        assert!((pip_aspect(2, Some((720, 576))) - 16. / 9.).abs() < 1e-9);
        assert!((pip_aspect(1, None) - 16. / 9.).abs() < 1e-9);
        assert!((pip_aspect(0, Some((720, 576))) - 1.25).abs() < 1e-9);
        assert!((pip_aspect(4, Some((3840, 1200))) - 2.4).abs() < 1e-9);
        assert!((pip_aspect(0, Some((400, 800))) - 1.0).abs() < 1e-9);
        assert!((pip_aspect(4, None) - 16. / 9.).abs() < 1e-9);
    }

    #[test]
    fn sizing_keeps_the_shape() {
        let frame = (16, 8);
        let proposed = Edges { left: 100, top: 100, right: 100 + 816, bottom: 100 + 400 };
        // The right edge: the width stays, the height follows.
        let r = correct_sizing(WMSZ_RIGHT, proposed, frame, 2.0, 100);
        assert_eq!((r.right - r.left - 16, r.bottom - r.top - 8), (800, 400));
        assert_eq!((r.left, r.top), (100, 100));
        // The top edge: the height stays, the width follows, the bottom stays put.
        let r = correct_sizing(WMSZ_TOP, Edges { top: 50, ..proposed }, frame, 2.0, 100);
        assert_eq!((r.right - r.left - 16, r.bottom - r.top - 8), (884, 442));
        assert_eq!(r.bottom, 500);
        // The top left corner: the larger move wins, the bottom right corner stays.
        let r = correct_sizing(WMSZ_TOPLEFT, Edges { left: 0, top: 90, ..proposed }, frame, 2.0, 100);
        assert_eq!((r.right, r.bottom), (916, 500));
        assert_eq!((r.right - r.left - 16, r.bottom - r.top - 8), (900, 450));
        // Never narrower than the least.
        let r = correct_sizing(WMSZ_BOTTOMLEFT, Edges { left: 800, bottom: 250, ..proposed }, frame, 2.0, 400);
        assert_eq!((r.right - r.left - 16, r.bottom - r.top - 8), (400, 200));
        assert_eq!(r.right, 916);
    }

    #[test]
    fn pip_placement() {
        let work = Rect { x: 0, y: 0, width: 1920, height: 1040 };
        // The first time: the bottom right corner, the margin in.
        let r = pip_rect(480, 16. / 9., 400, (2, 2), (500, 500), work, Some(24));
        assert_eq!((r.width, r.height), (482, 272));
        assert_eq!((r.x, r.y), (1920 - 482 - 24, 1040 - 272 - 24));
        // Where it was left, kept on the screen, and no narrower than the least.
        let r = pip_rect(300, 2.0, 400, (0, 0), (1800, -50), work, None);
        assert_eq!((r.width, r.height), (400, 200));
        assert_eq!((r.x, r.y), (1520, 0));
    }

    #[test]
    fn frameless_follows_the_shape() {
        let work = Rect { x: 0, y: 0, width: 1920, height: 1040 };
        let settled = Rect { x: 100, y: 100, width: 1016, height: 608 };
        // A 4:3 picture: the height stays, the width follows about the centre.
        let r = frameless_rect(settled, (1000, 600), (16, 8), work, 4. / 3., 400.).unwrap();
        assert_eq!((r.width, r.height), (816, 608));
        assert_eq!((r.x, r.y), (200, 100));
        // Already that shape.
        assert_eq!(frameless_rect(r, (800, 600), (16, 8), work, 4. / 3., 400.), None);
        // Too wide for the screen: the width gives way and the height follows.
        let r = frameless_rect(settled, (1000, 1000), (0, 0), work, 2.4, 400.).unwrap();
        assert_eq!((r.width, r.height), (1920, 800));
        assert_eq!(r.x, 0);
    }

    #[test]
    fn docked_window_leaves_no_ground() {
        use super::super::stage::stage_size;
        let shape = 16. / 9.;
        for sidebar in [None, Some(25.)] {
            for width in [900., 1280., 1700.] {
                let height = docked_height(width, shape, sidebar);
                let side = sidebar.map(|p| super::super::stage::sidebar_width(width as f32, p as f32));
                let (w, h) = stage_size(width as f32, height as f32, side, false);
                assert!((w as f64 / h as f64 - shape).abs() < 0.01, "{width} {sidebar:?}: {w}x{h}");
                assert!((docked_width(height, shape, sidebar) - width).abs() < 0.5);
            }
        }
        // The height kept, the width follows; then already that size.
        let work = Rect { x: 0, y: 0, width: 1920, height: 1040 };
        let settled = Rect { x: 100, y: 100, width: 1416, height: 808 };
        let r = docked_rect(settled, (1400, 800), (16, 8), work, 1.0, shape, Some(25.)).unwrap();
        assert_eq!(r.height, 808);
        assert_eq!(r.x, 100);
        assert_eq!(docked_rect(r, (r.width - 16, 800), (16, 8), work, 1.0, shape, Some(25.)), None);
    }

    #[test]
    fn kept_on_the_screen() {
        let work = Rect { x: -1920, y: 0, width: 1920, height: 1080 };
        assert_eq!(clamp_into((-3000, 500), (400, 300), work), (-1920, 500));
        assert_eq!(clamp_into((100, 900), (400, 300), work), (-400, 780));
        // Larger than the screen: its left and top edges stay on it.
        assert_eq!(clamp_into((50, 50), (4000, 300), work), (-1920, 50));
    }
}
