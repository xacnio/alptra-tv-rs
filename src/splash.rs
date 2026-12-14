//! A plain splash window on its own thread for a slow cold start. It appears only if the main window has not
//! shown by `SHOW_AFTER`, and goes when that window draws its first frame.

use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
use std::sync::{Condvar, Mutex};
use std::time::{Duration, Instant};

use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{DwmSetWindowAttribute, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, CreateFontW, CreateSolidBrush, DeleteObject, DrawTextW, EndPaint, FillRect, SelectObject, SetBkMode,
    SetTextColor, CLEARTYPE_QUALITY, DEFAULT_CHARSET, DT_CENTER, DT_SINGLELINE, DT_TOP, FONT_CLIP_PRECISION,
    FONT_OUTPUT_PRECISION, HBRUSH, HDC, HFONT, PAINTSTRUCT, TRANSPARENT,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    AnimateWindow, CreateWindowExW, DefWindowProcW, DestroyIcon, DestroyWindow, DispatchMessageW, DrawIconEx,
    GetClientRect, GetMessageW, LoadCursorW, LoadImageW, PostMessageW, PostQuitMessage, RegisterClassExW, ShowWindow,
    TranslateMessage, AW_BLEND, DI_NORMAL, HICON, IDC_APPSTARTING, IMAGE_ICON, IMAGE_FLAGS, MSG, SW_SHOWNOACTIVATE,
    WM_CLOSE, WM_DESTROY, WM_ERASEBKGND, WM_PAINT, WM_PRINTCLIENT, WNDCLASSEXW, WS_EX_TOOLWINDOW, WS_POPUP,
};

/// Past a warm start's usual second, so only a slow one shows it.
const SHOW_AFTER: Duration = Duration::from_millis(1200);
const WIDTH: f32 = 340.;
const HEIGHT: f32 = 240.;
const ICON: f32 = 96.;

static HWND_NOW: AtomicIsize = AtomicIsize::new(0);
static DONE: AtomicBool = AtomicBool::new(false);
static WAKE: (Mutex<()>, Condvar) = (Mutex::new(()), Condvar::new());

struct Paint {
    brush: HBRUSH,
    font: HFONT,
    icon: HICON,
    icon_size: i32,
}

static mut PAINT: Option<Paint> = None;

pub fn start() {
    let started = Instant::now();
    let _ = std::thread::Builder::new().name("splash".into()).spawn(move || run(started));
}

/// The main window is on screen: the splash goes, or never comes.
pub fn close() {
    if DONE.swap(true, Ordering::SeqCst) {
        return;
    }
    WAKE.1.notify_all();
    let hwnd = HWND_NOW.load(Ordering::SeqCst);
    if hwnd != 0 {
        let _ = unsafe { PostMessageW(Some(HWND(hwnd as *mut _)), WM_CLOSE, WPARAM(0), LPARAM(0)) };
    }
}

fn rgb(r: u8, g: u8, b: u8) -> COLORREF {
    COLORREF(r as u32 | (g as u32) << 8 | (b as u32) << 16)
}

fn run(started: Instant) {
    {
        let guard = WAKE.0.lock().unwrap_or_else(|e| e.into_inner());
        let wait = SHOW_AFTER.saturating_sub(started.elapsed());
        let _ = WAKE.1.wait_timeout_while(guard, wait, |_| !DONE.load(Ordering::SeqCst));
    }
    if DONE.load(Ordering::SeqCst) {
        return;
    }
    let Some((area, scale)) = crate::app::placement::primary_work_area() else { return };
    let scaled = |value: f32| (value * scale).round() as i32;
    unsafe {
        let Ok(module) = GetModuleHandleW(None) else { return };
        let brush = CreateSolidBrush(rgb(20, 30, 52));
        let icon_size = scaled(ICON);
        // The program's own icon, from its resources.
        let icon = LoadImageW(Some(module.into()), PCWSTR(1 as *const u16), IMAGE_ICON, icon_size, icon_size, IMAGE_FLAGS(0))
            .map(|h| HICON(h.0))
            .unwrap_or_default();
        let font = CreateFontW(
            -scaled(22.),
            0,
            0,
            0,
            600,
            0,
            0,
            0,
            DEFAULT_CHARSET,
            FONT_OUTPUT_PRECISION(0),
            FONT_CLIP_PRECISION(0),
            CLEARTYPE_QUALITY,
            0,
            w!("Segoe UI Semibold"),
        );
        PAINT = Some(Paint { brush, font, icon, icon_size });
        let class = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(window_proc),
            hInstance: module.into(),
            hCursor: LoadCursorW(None, IDC_APPSTARTING).unwrap_or_default(),
            hbrBackground: brush,
            lpszClassName: w!("AlptraSplash"),
            ..Default::default()
        };
        RegisterClassExW(&class);
        let (w, h) = (scaled(WIDTH), scaled(HEIGHT));
        let x = area.x + (area.width - w) / 2;
        let y = area.y + (area.height - h) / 2;
        let Ok(hwnd) =
            CreateWindowExW(WS_EX_TOOLWINDOW, w!("AlptraSplash"), w!("Alptra TV"), WS_POPUP, x, y, w, h, None, None, Some(module.into()), None)
        else {
            return;
        };
        let round = DWMWCP_ROUND;
        let _ = DwmSetWindowAttribute(hwnd, DWMWA_WINDOW_CORNER_PREFERENCE, &round as *const _ as *const _, 4);
        HWND_NOW.store(hwnd.0 as isize, Ordering::SeqCst);
        // The main window may have appeared while this one was being made.
        if DONE.load(Ordering::SeqCst) {
            let _ = DestroyWindow(hwnd);
        } else {
            // A short fade, not activated: the focus belongs to the main window.
            if AnimateWindow(hwnd, 150, AW_BLEND).is_err() {
                let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
            }
            log::info!("splash shown");
        }
        let mut message = MSG::default();
        while GetMessageW(&mut message, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&message);
            DispatchMessageW(&message);
        }
        HWND_NOW.store(0, Ordering::SeqCst);
        if let Some(paint) = (*std::ptr::addr_of_mut!(PAINT)).take() {
            if !paint.icon.is_invalid() {
                let _ = DestroyIcon(paint.icon);
            }
            let _ = DeleteObject(paint.font.into());
            let _ = DeleteObject(paint.brush.into());
        }
    }
}

unsafe extern "system" fn window_proc(hwnd: HWND, message: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match message {
        WM_PAINT => {
            let mut paint = PAINTSTRUCT::default();
            let dc = BeginPaint(hwnd, &mut paint);
            draw(hwnd, dc);
            let _ = EndPaint(hwnd, &paint);
            LRESULT(0)
        }
        // The fade asks for the picture this way, not by WM_PAINT.
        WM_PRINTCLIENT => {
            draw(hwnd, HDC(wparam.0 as *mut _));
            LRESULT(0)
        }
        WM_ERASEBKGND => LRESULT(1),
        WM_CLOSE => {
            let _ = DestroyWindow(hwnd);
            LRESULT(0)
        }
        WM_DESTROY => {
            PostQuitMessage(0);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, message, wparam, lparam),
    }
}

unsafe fn draw(hwnd: HWND, dc: HDC) {
    let Some(paint) = (*std::ptr::addr_of!(PAINT)).as_ref() else { return };
    let mut client = RECT::default();
    let _ = GetClientRect(hwnd, &mut client);
    FillRect(dc, &client, paint.brush);
    let (width, height) = (client.right - client.left, client.bottom - client.top);
    let size = paint.icon_size;
    let icon_top = height / 2 - size / 2 - size / 5;
    if !paint.icon.is_invalid() {
        let _ = DrawIconEx(dc, (width - size) / 2, icon_top, paint.icon, size, size, 0, None, DI_NORMAL);
    }
    let old = SelectObject(dc, paint.font.into());
    SetBkMode(dc, TRANSPARENT);
    SetTextColor(dc, rgb(235, 240, 250));
    let mut text = RECT { left: 0, right: width, top: icon_top + size + size / 8, bottom: height };
    let mut name: Vec<u16> = "Alptra TV".encode_utf16().collect();
    DrawTextW(dc, &mut name, &mut text, DT_CENTER | DT_TOP | DT_SINGLELINE);
    SelectObject(dc, old);
}
