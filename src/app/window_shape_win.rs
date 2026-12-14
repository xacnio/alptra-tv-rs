//! The window through Win32: its rectangles, its monitor's work area, moves, and the border drag hooked so
//! it keeps a shape.

use std::sync::atomic::Ordering;

use gpui::Window;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{GetMonitorInfoW, MonitorFromPoint, MonitorFromWindow, MONITORINFO, MONITOR_DEFAULTTONEAREST};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Shell::{DefSubclassProc, SetWindowSubclass};
use windows::Win32::UI::WindowsAndMessaging::{
    GetClientRect, GetCursorPos, GetWindowRect, IsIconic, IsZoomed, PostMessageW, SetWindowPos, ShowWindow,
    ShowWindowAsync, HWND_NOTOPMOST, HWND_TOPMOST, MINMAXINFO, SWP_NOACTIVATE,
    SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER, SW_MAXIMIZE, SW_MINIMIZE, SW_RESTORE, WM_CLOSE, WM_GETMINMAXINFO,
    WM_SIZING,
};

use super::{correct_to, frame, locked_rules, Edges, Rect, LOCK_ASPECT, LOCK_MIN_WIDTH};

pub type Handle = HWND;

pub fn of(window: &Window) -> Option<Handle> {
    super::super::glass::hwnd(window)
}

pub fn handle(hwnd: isize) -> Handle {
    HWND(hwnd as *mut _)
}

pub fn window_rect(hwnd: Handle) -> Option<Rect> {
    let mut r = RECT::default();
    unsafe { GetWindowRect(hwnd, &mut r) }.ok()?;
    Some(Rect { x: r.left, y: r.top, width: r.right - r.left, height: r.bottom - r.top })
}

pub fn client_size(hwnd: Handle) -> Option<(i32, i32)> {
    let mut r = RECT::default();
    unsafe { GetClientRect(hwnd, &mut r) }.ok()?;
    Some((r.right - r.left, r.bottom - r.top))
}

fn monitor_work(monitor: windows::Win32::Graphics::Gdi::HMONITOR) -> Option<Rect> {
    let mut info = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
    unsafe { GetMonitorInfoW(monitor, &mut info) }.ok().ok()?;
    let r = info.rcWork;
    Some(Rect { x: r.left, y: r.top, width: r.right - r.left, height: r.bottom - r.top })
}

pub fn work_of_window(hwnd: Handle) -> Option<Rect> {
    monitor_work(unsafe { MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST) })
}

pub fn work_at(x: i32, y: i32) -> Option<Rect> {
    monitor_work(unsafe { MonitorFromPoint(POINT { x, y }, MONITOR_DEFAULTTONEAREST) })
}

/// Physical pixels to effective ones: the screen's DPI and Windows' text size.
pub fn dpi_scale(hwnd: Handle) -> f64 {
    let dpi = unsafe { GetDpiForWindow(hwnd) };
    (if dpi == 0 { 1.0 } else { dpi as f64 / 96.0 }) * gpui::text_scale() as f64
}

pub fn cursor() -> (i32, i32) {
    let mut at = POINT::default();
    let _ = unsafe { GetCursorPos(&mut at) };
    (at.x, at.y)
}

pub fn zoomed(hwnd: Handle) -> bool {
    unsafe { IsZoomed(hwnd) }.as_bool()
}

pub fn set_pos(hwnd: Handle, rect: Option<Rect>, topmost: Option<bool>) {
    let mut flags = SWP_NOACTIVATE;
    let (x, y, w, h) = rect.map_or((0, 0, 0, 0), |r| (r.x, r.y, r.width, r.height));
    if rect.is_none() {
        flags |= SWP_NOMOVE | SWP_NOSIZE;
    }
    let after = match topmost {
        Some(true) => Some(HWND_TOPMOST),
        Some(false) => Some(HWND_NOTOPMOST),
        None => {
            flags |= SWP_NOZORDER;
            None
        }
    };
    let _ = unsafe { SetWindowPos(hwnd, after, x, y, w, h, flags) };
}

pub fn restore(hwnd: Handle) {
    let _ = unsafe { ShowWindow(hwnd, SW_RESTORE) };
}

pub fn maximise(hwnd: Handle) {
    let _ = unsafe { ShowWindow(hwnd, SW_MAXIMIZE) };
}

pub fn iconic(hwnd: Handle) -> bool {
    unsafe { IsIconic(hwnd) }.as_bool()
}

pub fn toggle_maximised(hwnd: Handle) {
    let command = if zoomed(hwnd) { SW_RESTORE } else { SW_MAXIMIZE };
    let _ = unsafe { ShowWindowAsync(hwnd, command) };
}

pub fn minimise(hwnd: Handle) {
    let _ = unsafe { ShowWindowAsync(hwnd, SW_MINIMIZE) };
}

pub fn close(hwnd: Handle) {
    let _ = unsafe { PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0)) };
}

/// Hooks the border drag so it keeps the locked shape; false when it could not be.
pub fn hook(hwnd: Handle) -> bool {
    unsafe { SetWindowSubclass(hwnd, Some(shape_proc), 1, 0) }.as_bool()
}

unsafe extern "system" fn shape_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM, _: usize, _: usize) -> LRESULT {
    let aspect = f64::from_bits(LOCK_ASPECT.load(Ordering::Relaxed));
    if aspect > 0. && msg == WM_SIZING && lparam.0 != 0 {
        let proposed = unsafe { &mut *(lparam.0 as *mut RECT) };
        let edges = Edges { left: proposed.left, top: proposed.top, right: proposed.right, bottom: proposed.bottom };
        let (height_for, width_for) = locked_rules(aspect);
        let min_width = LOCK_MIN_WIDTH.load(Ordering::Relaxed);
        let fixed = correct_to(wparam.0 as u32, edges, frame(hwnd), min_width, height_for, width_for);
        *proposed = RECT { left: fixed.left, top: fixed.top, right: fixed.right, bottom: fixed.bottom };
    }
    let result = unsafe { DefSubclassProc(hwnd, msg, wparam, lparam) };
    // The window's own smallest size is the framed window's; the shape has its own.
    if aspect > 0. && msg == WM_GETMINMAXINFO && lparam.0 != 0 && !unsafe { IsIconic(hwnd) }.as_bool() {
        let info = unsafe { &mut *(lparam.0 as *mut MINMAXINFO) };
        let (fw, fh) = frame(hwnd);
        let min_width = LOCK_MIN_WIDTH.load(Ordering::Relaxed);
        let (height_for, _) = locked_rules(aspect);
        info.ptMinTrackSize.x = min_width + fw;
        info.ptMinTrackSize.y = height_for(min_width as f64).round() as i32 + fh;
    }
    result
}
