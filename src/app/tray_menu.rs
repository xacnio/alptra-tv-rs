//! The notification area icon's menu, drawn by the program: a small navy sheet by the pointer with what the
//! program is doing at its top.

use std::cell::{Cell, RefCell};
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui::{
    div, img, point, prelude::*, px, size, AnyElement, AnyWindowHandle, App, Bounds, Context, FocusHandle,
    FontWeight, Hsla, Image, KeyDownEvent, SharedString, Subscription, Window, WindowBackgroundAppearance,
    WindowBounds, WindowKind, WindowOptions,
};

use super::desktop::Command;
use super::ui::{self, icon};
use super::{glass, shell, theme, AlptraApp};
use crate::i18n::t;
use crate::theme::Palette;

const WIDTH: f32 = 268.;
const PAD: f32 = 6.;
const HEADER_H: f32 = 58.;
const ITEM_H: f32 = 34.;
const SEPARATOR_H: f32 = 9.;
const OPEN_MS: f32 = 140.;

thread_local! {
    static OPEN: RefCell<Option<AnyWindowHandle>> = const { RefCell::new(None) };
    static CLOSED: Cell<Option<Instant>> = const { Cell::new(None) };
}

enum Row {
    Item { label: &'static str, icon: &'static str, command: Command, danger: bool },
    Separator,
}

impl Row {
    fn height(&self) -> f32 {
        match self {
            Row::Separator => SEPARATOR_H,
            Row::Item { .. } => ITEM_H,
        }
    }
}

/// What the header says under the name, and its dot's colour.
struct Status {
    text: String,
    dot: Hsla,
}

pub struct TrayMenu {
    rows: Vec<Row>,
    status: Status,
    palette: Palette,
    logo: Arc<Image>,
    focus: FocusHandle,
    opened: Instant,
    seen_active: bool,
    _activation: Option<Subscription>,
}

impl AlptraApp {
    /// The menu at `at` (physical screen pixels), or closed when it is open.
    pub(super) fn toggle_tray_menu(&mut self, at: (i32, i32), cx: &mut Context<Self>) {
        // The click that closed the menu by taking the focus away does not open it again.
        if CLOSED.get().is_some_and(|at| at.elapsed() < Duration::from_millis(300)) {
            return;
        }
        if let Some(open) = OPEN.with(|slot| slot.borrow_mut().take()) {
            let closed = open;
            cx.defer(move |cx| {
                let _ = closed.update(cx, |_, window, _| window.remove_window());
            });
            return;
        }
        let palette = Palette::new(theme::is_dark(self.theme_mode, cx.window_appearance()));
        let status = self.tray_status(&palette);
        let recording = self.recording_running();
        let mut rows = vec![
            Row::Item { label: t("Open Alptra TV"), icon: "app-window", command: Command::Show, danger: false },
            Row::Item { label: t("Recordings..."), icon: "videocam", command: Command::Recordings, danger: false },
        ];
        if recording {
            rows.push(Row::Separator);
            rows.push(Row::Item { label: t("Stop recording"), icon: "stop", command: Command::StopRecording, danger: true });
        }
        rows.push(Row::Separator);
        rows.push(Row::Item { label: t("Exit"), icon: "x", command: Command::Exit, danger: true });
        let logo = self.logo.clone();
        // Opened outside this update: the new window's first draw reads nothing of it, but must not nest in it.
        cx.defer(move |cx| open(at, rows, status, palette, logo, cx));
    }

    /// The header's line: recording, sharing, playing, or waiting.
    fn tray_status(&self, palette: &Palette) -> Status {
        let plain = |text: String| text.trim_start_matches("Alptra TV — ").to_owned();
        if let Some(text) = self.recording_tip() {
            return Status { text: plain(text), dot: ui::live(palette) };
        }
        if let Some(text) = self.sharing_tip() {
            return Status { text: plain(text), dot: palette.sky };
        }
        if self.in_background {
            return Status { text: t("In the background").to_owned(), dot: palette.text_tertiary };
        }
        match &self.tv.current {
            Some(row) => Status { text: row.name.clone(), dot: ui::success(palette) },
            None => Status { text: t("Ready").to_owned(), dot: palette.text_tertiary },
        }
    }
}

fn open(at: (i32, i32), rows: Vec<Row>, status: Status, palette: Palette, logo: Arc<Image>, cx: &mut App) {
    let height = PAD * 2. + HEADER_H + rows.iter().map(Row::height).sum::<f32>();
    let (x, y, scale) = place(at, WIDTH, height);
    let bounds = Bounds::new(point(px(x as f32 / scale), px(y as f32 / scale)), size(px(WIDTH), px(height)));
    let options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(bounds)),
        titlebar: None,
        kind: WindowKind::PopUp,
        is_movable: false,
        is_resizable: false,
        is_minimizable: false,
        focus: true,
        show: true,
        window_background: WindowBackgroundAppearance::Transparent,
        ..Default::default()
    };
    let opened = cx.open_window(options, |window, cx| {
        settle(window, x, y, cx);
        cx.new(|cx: &mut Context<TrayMenu>| {
            let focus = cx.focus_handle();
            window.focus(&focus);
            // Away from it, it closes, as a menu does.
            let activation = cx.observe_window_activation(window, |menu, window, _| {
                if window.is_window_active() {
                    menu.seen_active = true;
                } else if menu.seen_active {
                    close(window);
                }
            });
            TrayMenu {
                rows,
                status,
                palette,
                logo,
                focus,
                opened: Instant::now(),
                seen_active: false,
                _activation: Some(activation),
            }
        })
    });
    match opened {
        Ok(handle) => OPEN.with(|slot| *slot.borrow_mut() = Some(handle.into())),
        Err(e) => log::warn!("tray menu could not be opened: {e}"),
    }
}

fn close(window: &mut Window) {
    CLOSED.set(Some(Instant::now()));
    OPEN.with(|slot| slot.borrow_mut().take());
    window.remove_window();
}

/// The top-left corner in physical pixels, growing up and to the left of the pointer as the system's menus
/// do, kept inside the work area of its monitor; and that monitor's scale.
fn place(at: (i32, i32), width: f32, height: f32) -> (i32, i32, f32) {
    use windows::Win32::Foundation::POINT;
    use windows::Win32::Graphics::Gdi::{GetMonitorInfoW, MonitorFromPoint, MONITORINFO, MONITOR_DEFAULTTONEAREST};
    use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
    // SAFETY: plain queries about the monitor under the pointer.
    unsafe {
        let monitor = MonitorFromPoint(POINT { x: at.0, y: at.1 }, MONITOR_DEFAULTTONEAREST);
        let (mut dpi, mut dpi_y) = (96u32, 96u32);
        let _ = GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut dpi, &mut dpi_y);
        let scale = dpi as f32 / 96. * gpui::text_scale();
        let mut info = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
        let _ = GetMonitorInfoW(monitor, &mut info);
        let work = info.rcWork;
        let (w, h) = ((width * scale).round() as i32, (height * scale).round() as i32);
        let margin = (8. * scale) as i32;
        let x = (at.0 - w).clamp(work.left + margin, (work.right - w - margin).max(work.left));
        let y = (at.1 - h).clamp(work.top + margin, (work.bottom - h - margin).max(work.top));
        (x, y, scale)
    }
}

/// The exact place, rounded corners, above everything, and the keyboard.
fn settle(window: &mut Window, x: i32, y: i32, cx: &mut App) {
    window.defer(cx, move |window, _| {
        use windows::Win32::Graphics::Dwm::{DwmSetWindowAttribute, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND};
        use windows::Win32::System::Threading::{AttachThreadInput, GetCurrentThreadId};
        use windows::Win32::UI::WindowsAndMessaging::{
            BringWindowToTop, GetForegroundWindow, GetWindowThreadProcessId, SetForegroundWindow, SetWindowPos,
            HWND_TOPMOST, SWP_NOACTIVATE, SWP_NOSIZE, SWP_SHOWWINDOW,
        };
        let Some(hwnd) = glass::hwnd(window) else { return };
        let corners = DWMWCP_ROUND;
        // SAFETY: calls on this program's own window; the input queues are attached only for the moment
        // the foreground is taken.
        unsafe {
            let _ = DwmSetWindowAttribute(
                hwnd,
                DWMWA_WINDOW_CORNER_PREFERENCE,
                &corners as *const _ as *const _,
                std::mem::size_of_val(&corners) as u32,
            );
            let _ = SetWindowPos(hwnd, Some(HWND_TOPMOST), x, y, 0, 0, SWP_NOSIZE | SWP_NOACTIVATE | SWP_SHOWWINDOW);
            // A window from a tray click may not take the foreground by itself; without it, it never closes.
            let current = GetCurrentThreadId();
            let foreground = GetWindowThreadProcessId(GetForegroundWindow(), None);
            let attached = foreground != 0 && foreground != current && AttachThreadInput(current, foreground, true).as_bool();
            let _ = BringWindowToTop(hwnd);
            let _ = SetForegroundWindow(hwnd);
            if attached {
                let _ = AttachThreadInput(current, foreground, false);
            }
        }
    });
}

impl TrayMenu {
    fn header(&self) -> AnyElement {
        let p = &self.palette;
        div()
            .h(px(HEADER_H))
            .flex()
            .items_center()
            .gap(px(11.))
            .px(px(10.))
            .mb(px(2.))
            .border_b_1()
            .border_color(glass::hairline(p))
            .child(img(self.logo.clone()).size(px(30.)).flex_none())
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap(px(2.))
                    .child(ui::spaced_caps("ALPTRA TV", 1.2).text_size(px(12.5)).font_weight(FontWeight::EXTRA_BOLD).text_color(p.text))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(6.))
                            .text_size(px(11.5))
                            .text_color(p.text_secondary)
                            .child(div().size(px(7.)).flex_none().rounded_full().bg(self.status.dot).shadow(glass::glow(self.status.dot.opacity(0.6), 6.)))
                            .child(div().truncate().child(self.status.text.clone())),
                    ),
            )
            .into_any_element()
    }

    fn row(&self, ix: usize, row: &Row) -> AnyElement {
        let p = &self.palette;
        match row {
            Row::Separator => div().my(px(4.)).mx(px(8.)).h(px(1.)).bg(glass::hairline(p)).into_any_element(),
            Row::Item { label, icon: name, command, danger } => {
                let command = *command;
                let (text, mark) = if *danger { (ui::critical(p), ui::critical(p)) } else { (p.text, p.text_secondary) };
                let hover = glass::sheet_hover(p);
                div()
                    .id(SharedString::from(format!("tray-{ix}")))
                    .h(px(ITEM_H))
                    .flex()
                    .items_center()
                    .gap(px(10.))
                    .px(px(10.))
                    .rounded(px(ui::RADIUS_ROW))
                    .cursor_pointer()
                    .text_size(px(13.))
                    .text_color(text)
                    .hover(move |s| s.bg(hover))
                    .on_click(move |_, window, cx| {
                        close(window);
                        if let Some(app) = shell::app() {
                            cx.defer(move |cx| app.update(cx, |app, cx| app.run(command, cx)));
                        }
                    })
                    .child(icon(*name, 15.).text_color(mark))
                    .child(div().flex_1().min_w_0().truncate().child(*label))
                    .into_any_element()
            }
        }
    }
}

impl Render for TrayMenu {
    fn render(&mut self, window: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let t = (self.opened.elapsed().as_secs_f32() * 1000. / OPEN_MS).min(1.);
        let shown = 1. - (1. - t).powi(3);
        if t < 1. {
            window.request_animation_frame();
        }
        let rows: Vec<AnyElement> = self.rows.iter().enumerate().map(|(ix, row)| self.row(ix, row)).collect();
        let p = &self.palette;
        div()
            .id("tray-menu")
            .track_focus(&self.focus)
            .size_full()
            .p(px(PAD))
            .font_family(super::FONT)
            .bg(glass::sheet(p))
            .border_1()
            .border_color(glass::edge_strong(p))
            .text_color(p.text)
            .on_key_down(|event: &KeyDownEvent, window, _| {
                if event.keystroke.key == "escape" {
                    close(window);
                }
            })
            .child(div().relative().top(px(6. * (1. - shown))).opacity(shown).child(self.header()).children(rows))
    }
}
