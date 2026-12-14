//! The browser window through WebView2, in a Win32 window of its own.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use futures::channel::mpsc::UnboundedSender;
use webview2_com::Microsoft::Web::WebView2::Win32::{
    CreateCoreWebView2EnvironmentWithOptions, ICoreWebView2, ICoreWebView2Controller, ICoreWebView2_2,
};
use webview2_com::{
    take_pwstr, CreateCoreWebView2ControllerCompletedHandler, CreateCoreWebView2EnvironmentCompletedHandler,
    GetCookiesCompletedHandler, NavigationCompletedEventHandler, NewWindowRequestedEventHandler,
};
use windows::core::{w, Interface, BOOL, HSTRING, PCWSTR, PWSTR};
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{DwmSetWindowAttribute, DWMWA_USE_IMMERSIVE_DARK_MODE};
use windows::Win32::Graphics::Gdi::{
    CreateFontW, CreateSolidBrush, DeleteObject, FillRect, GetStockObject, SetBkColor, SetTextColor, HBRUSH, HDC,
    HFONT, HGDIOBJ, NULL_BRUSH,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, GetClientRect, GetWindowRect, LoadCursorW, MoveWindow,
    RegisterClassW, SendMessageW, SetWindowTextW, ShowWindow, CS_HREDRAW, CS_VREDRAW, IDC_ARROW, SW_SHOW,
    WINDOW_EX_STYLE, WM_CLOSE, WM_CTLCOLORSTATIC, WM_DESTROY, WM_ERASEBKGND, WM_SETFONT, WM_SIZE, WNDCLASSW,
    WS_CHILD, WS_OVERLAPPEDWINDOW, WS_VISIBLE,
};

use super::{Options, WebCookie, WebEvent};

const CLASS: PCWSTR = w!("AlptraWebWindow");
const MARGIN: i32 = 16;
const LABEL_HEIGHT: i32 = 44;

struct Inner {
    hwnd: HWND,
    label: HWND,
    font: HFONT,
    ground: HBRUSH,
    ink: COLORREF,
    ground_color: COLORREF,
    controller: Option<ICoreWebView2Controller>,
    webview: Option<ICoreWebView2>,
    events: UnboundedSender<WebEvent>,
}

thread_local! {
    static OPEN: RefCell<HashMap<isize, Rc<RefCell<Inner>>>> = RefCell::new(HashMap::new());
}

/// An open browser window; dropping the handle leaves it open, `close` closes it.
#[derive(Clone)]
pub struct WebWindow {
    hwnd: HWND,
}

fn inner(hwnd: HWND) -> Option<Rc<RefCell<Inner>>> {
    OPEN.with(|open| open.borrow().get(&(hwnd.0 as isize)).cloned())
}

fn rgb(r: u8, g: u8, b: u8) -> COLORREF {
    COLORREF(r as u32 | (g as u32) << 8 | (b as u32) << 16)
}

fn register() {
    use std::sync::Once;
    static ONCE: Once = Once::new();
    ONCE.call_once(|| unsafe {
        let class = WNDCLASSW {
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(window_proc),
            hInstance: GetModuleHandleW(None).map(Into::into).unwrap_or_default(),
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            lpszClassName: CLASS,
            ..Default::default()
        };
        RegisterClassW(&class);
    });
}

fn layout(inner: &Inner) {
    unsafe {
        let mut client = RECT::default();
        let _ = GetClientRect(inner.hwnd, &mut client);
        let dpi = GetDpiForWindow(inner.hwnd).max(96) as i32;
        let scale = |v: i32| v * dpi / 96;
        let (margin, label) = (scale(MARGIN), scale(LABEL_HEIGHT));
        let _ = MoveWindow(inner.label, margin, margin, (client.right - 2 * margin).max(0), label, true);
        if let Some(controller) = &inner.controller {
            let bounds = RECT {
                left: margin,
                top: margin + label,
                right: (client.right - margin).max(margin),
                bottom: (client.bottom - margin).max(margin + label),
            };
            let _ = controller.SetBounds(bounds);
        }
    }
}

unsafe extern "system" fn window_proc(hwnd: HWND, message: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match message {
        WM_SIZE => {
            if let Some(inner) = inner(hwnd) {
                layout(&inner.borrow());
            }
            LRESULT(0)
        }
        WM_ERASEBKGND => {
            if let Some(inner) = inner(hwnd) {
                let inner = inner.borrow();
                let mut client = RECT::default();
                let _ = GetClientRect(hwnd, &mut client);
                FillRect(HDC(wparam.0 as *mut _), &client, inner.ground);
                return LRESULT(1);
            }
            DefWindowProcW(hwnd, message, wparam, lparam)
        }
        WM_CTLCOLORSTATIC => {
            if let Some(inner) = inner(hwnd) {
                let inner = inner.borrow();
                let dc = HDC(wparam.0 as *mut _);
                SetTextColor(dc, inner.ink);
                SetBkColor(dc, inner.ground_color);
                return LRESULT(inner.ground.0 as isize);
            }
            DefWindowProcW(hwnd, message, wparam, lparam)
        }
        WM_CLOSE => {
            let _ = DestroyWindow(hwnd);
            LRESULT(0)
        }
        WM_DESTROY => {
            let gone = OPEN.with(|open| open.borrow_mut().remove(&(hwnd.0 as isize)));
            if let Some(inner) = gone {
                let mut inner = inner.borrow_mut();
                if let Some(controller) = inner.controller.take() {
                    let _ = controller.Close();
                }
                inner.webview = None;
                let _ = DeleteObject(HGDIOBJ(inner.font.0));
                let _ = DeleteObject(HGDIOBJ(inner.ground.0));
                let _ = inner.events.unbounded_send(WebEvent::Closed);
            }
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, message, wparam, lparam),
    }
}

impl WebWindow {
    /// Opens the window over `owner`, centred on it, and its page once the browser is ready.
    pub fn open(owner: Option<HWND>, options: Options, events: UnboundedSender<WebEvent>) -> anyhow::Result<Self> {
        register();
        let _ = std::fs::create_dir_all(&options.profile);
        unsafe {
            let dpi = owner.map_or(96, |o| GetDpiForWindow(o).max(96)) as i32;
            let scale = |v: i32| v * dpi / 96;
            let width = scale(options.width + 2 * MARGIN) + scale(16);
            let height = scale(options.height + 2 * MARGIN + LABEL_HEIGHT) + scale(40);
            let (mut x, mut y) = (100, 100);
            if let Some(owner) = owner {
                let mut at = RECT::default();
                if GetWindowRect(owner, &mut at).is_ok() {
                    x = at.left + ((at.right - at.left) - width) / 2;
                    y = at.top + ((at.bottom - at.top) - height) / 2;
                }
            }
            let instance = GetModuleHandleW(None)?;
            let hwnd = CreateWindowExW(
                WINDOW_EX_STYLE::default(),
                CLASS,
                &HSTRING::from(options.title),
                WS_OVERLAPPEDWINDOW,
                x.max(0),
                y.max(0),
                width,
                height,
                owner,
                None,
                Some(instance.into()),
                None,
            )?;
            let dark = BOOL::from(options.dark);
            let _ = DwmSetWindowAttribute(
                hwnd,
                DWMWA_USE_IMMERSIVE_DARK_MODE,
                &dark as *const BOOL as *const _,
                std::mem::size_of::<BOOL>() as u32,
            );
            let label = CreateWindowExW(
                WINDOW_EX_STYLE::default(),
                w!("STATIC"),
                &HSTRING::from(options.said),
                WS_CHILD | WS_VISIBLE,
                0,
                0,
                0,
                0,
                Some(hwnd),
                None,
                Some(instance.into()),
                None,
            )?;
            let font = CreateFontW(-scale(14), 0, 0, 0, 400, 0, 0, 0, Default::default(), Default::default(), Default::default(), Default::default(), 0, w!("Segoe UI"));
            SendMessageW(label, WM_SETFONT, Some(WPARAM(font.0 as usize)), Some(LPARAM(1)));
            let (ground_color, ink) =
                if options.dark { (rgb(0x20, 0x20, 0x24), rgb(0xE8, 0xE8, 0xEC)) } else { (rgb(0xF6, 0xF6, 0xF8), rgb(0x20, 0x20, 0x24)) };
            let ground = CreateSolidBrush(ground_color);
            let _ = GetStockObject(NULL_BRUSH);
            let state = Rc::new(RefCell::new(Inner {
                hwnd,
                label,
                font,
                ground,
                ink,
                ground_color,
                controller: None,
                webview: None,
                events: events.clone(),
            }));
            OPEN.with(|open| open.borrow_mut().insert(hwnd.0 as isize, state.clone()));
            layout(&state.borrow());
            let _ = ShowWindow(hwnd, SW_SHOW);

            let url = options.url;
            let fresh = options.fresh;
            let failed = events.clone();
            let started = CreateCoreWebView2EnvironmentWithOptions(
                PCWSTR::null(),
                &HSTRING::from(options.profile.as_os_str()),
                None,
                &CreateCoreWebView2EnvironmentCompletedHandler::create(Box::new(move |result, environment| {
                    let environment = match (result, environment) {
                        (Ok(()), Some(environment)) => environment,
                        (Err(e), _) => {
                            let _ = failed.unbounded_send(WebEvent::Failed(e.message()));
                            return Ok(());
                        }
                        _ => return Ok(()),
                    };
                    let failed = failed.clone();
                    environment.CreateCoreWebView2Controller(
                        hwnd,
                        &CreateCoreWebView2ControllerCompletedHandler::create(Box::new(move |result, controller| {
                            let controller = match (result, controller) {
                                (Ok(()), Some(controller)) => controller,
                                (Err(e), _) => {
                                    let _ = failed.unbounded_send(WebEvent::Failed(e.message()));
                                    return Ok(());
                                }
                                _ => return Ok(()),
                            };
                            // Closed meanwhile: nothing to show it in.
                            let Some(state) = inner(hwnd) else {
                                let _ = controller.Close();
                                return Ok(());
                            };
                            let webview = controller.CoreWebView2()?;
                            let navigated = state.borrow().events.clone();
                            let mut token = 0i64;
                            webview.add_NavigationCompleted(
                                &NavigationCompletedEventHandler::create(Box::new(move |sender, args| {
                                    let (Some(sender), Some(args)) = (sender, args) else { return Ok(()) };
                                    let mut ok = BOOL::default();
                                    let _ = args.IsSuccess(&mut ok);
                                    let mut source = PWSTR::null();
                                    let _ = sender.Source(&mut source);
                                    let url = take_pwstr(source);
                                    let _ = navigated.unbounded_send(WebEvent::Navigated { url, ok: ok.as_bool() });
                                    Ok(())
                                })),
                                &mut token,
                            )?;
                            // A page asking for a window of its own opens in this one.
                            let same = webview.clone();
                            webview.add_NewWindowRequested(
                                &NewWindowRequestedEventHandler::create(Box::new(move |_, args| {
                                    let Some(args) = args else { return Ok(()) };
                                    let mut uri = PWSTR::null();
                                    args.Uri(&mut uri)?;
                                    let uri = take_pwstr(uri);
                                    args.SetHandled(true)?;
                                    same.Navigate(&HSTRING::from(uri))?;
                                    Ok(())
                                })),
                                &mut token,
                            )?;
                            if fresh {
                                if let Ok(cookies) = webview.cast::<ICoreWebView2_2>().and_then(|w| w.CookieManager()) {
                                    let _ = cookies.DeleteAllCookies();
                                }
                            }
                            {
                                let mut state = state.borrow_mut();
                                state.controller = Some(controller.clone());
                                state.webview = Some(webview.clone());
                                layout(&state);
                            }
                            let _ = controller.SetIsVisible(true);
                            webview.Navigate(&HSTRING::from(url.as_str()))?;
                            Ok(())
                        })),
                    )
                })),
            );
            if let Err(e) = started {
                let _ = events.unbounded_send(WebEvent::Failed(e.message()));
            }
            Ok(Self { hwnd })
        }
    }

    pub fn is_open(&self) -> bool {
        inner(self.hwnd).is_some()
    }

    /// The line above the page.
    pub fn say(&self, text: &str) {
        if let Some(inner) = inner(self.hwnd) {
            let label = inner.borrow().label;
            unsafe {
                let _ = SetWindowTextW(label, &HSTRING::from(text));
            }
        }
    }

    pub fn close(&self) {
        if self.is_open() {
            unsafe {
                let _ = DestroyWindow(self.hwnd);
            }
        }
    }

    /// The cookies the profile holds for each address, read one after another.
    pub fn cookies(&self, sites: Vec<String>, done: impl FnOnce(Vec<WebCookie>) + 'static) {
        let webview = inner(self.hwnd).and_then(|inner| inner.borrow().webview.clone());
        let Some(manager) = webview.and_then(|w| w.cast::<ICoreWebView2_2>().ok()).and_then(|w| unsafe { w.CookieManager().ok() })
        else {
            return done(Vec::new());
        };
        read_cookies(manager, sites, Vec::new(), Box::new(done));
    }
}

fn read_cookies(
    manager: webview2_com::Microsoft::Web::WebView2::Win32::ICoreWebView2CookieManager,
    mut sites: Vec<String>,
    mut found: Vec<WebCookie>,
    done: Box<dyn FnOnce(Vec<WebCookie>)>,
) {
    if sites.is_empty() {
        return done(found);
    }
    let site = sites.remove(0);
    let next = manager.clone();
    // The handler runs once; the rest of the work moves into it and back out on failure.
    let pending = Rc::new(RefCell::new(Some((sites, done))));
    let handler_pending = pending.clone();
    let asked = unsafe {
        manager.GetCookies(
            &HSTRING::from(site.as_str()),
            &GetCookiesCompletedHandler::create(Box::new(move |_, list| {
                let Some((sites, done)) = handler_pending.borrow_mut().take() else { return Ok(()) };
                if let Some(list) = list {
                    let mut count = 0u32;
                    let _ = list.Count(&mut count);
                    for index in 0..count {
                        let Ok(cookie) = list.GetValueAtIndex(index) else { continue };
                        let text = |read: &dyn Fn(*mut PWSTR) -> windows::core::Result<()>| {
                            let mut value = PWSTR::null();
                            match read(&mut value) {
                                Ok(()) => take_pwstr(value),
                                Err(_) => String::new(),
                            }
                        };
                        let flag = |read: &dyn Fn(*mut BOOL) -> windows::core::Result<()>| {
                            let mut value = BOOL::default();
                            read(&mut value).is_ok() && value.as_bool()
                        };
                        let mut expires = 0f64;
                        let _ = cookie.Expires(&mut expires);
                        found.push(WebCookie {
                            name: text(&|v| cookie.Name(v)),
                            value: text(&|v| cookie.Value(v)),
                            domain: text(&|v| cookie.Domain(v)),
                            path: text(&|v| cookie.Path(v)),
                            expires,
                            http_only: flag(&|v| cookie.IsHttpOnly(v)),
                            secure: flag(&|v| cookie.IsSecure(v)),
                            session: flag(&|v| cookie.IsSession(v)),
                        });
                    }
                }
                read_cookies(next, sites, found, done);
                Ok(())
            })),
        )
    };
    if asked.is_err() {
        if let Some((_, done)) = pending.borrow_mut().take() {
            done(Vec::new());
        }
    }
}
