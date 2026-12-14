//! The window background and surface styles: glass panels, hairlines, accent gradients, sheets and overlays.
//! Uses the system acrylic on Windows 11 when transparency effects are on; elsewhere the ground is opaque.

use std::sync::atomic::{AtomicBool, Ordering};

use gpui::{linear_color_stop, linear_gradient, point, px, Background, BoxShadow, Hsla, Window};
#[cfg(windows)]
use windows::Win32::Foundation::HWND;

use crate::theme::*;

static FROSTED: AtomicBool = AtomicBool::new(false);

#[cfg(windows)]
pub fn hwnd(window: &Window) -> Option<HWND> {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    match HasWindowHandle::window_handle(window).ok()?.as_raw() {
        RawWindowHandle::Win32(handle) => Some(HWND(handle.hwnd.get() as *mut _)),
        _ => None,
    }
}

/// Whether the system blurs what is behind the main window.
pub fn frosted() -> bool {
    FROSTED.load(Ordering::Relaxed)
}

/// Whether Windows draws transparency effects, which the acrylic needs.
#[cfg(windows)]
pub fn transparency_enabled() -> bool {
    use windows::core::w;
    use windows::Win32::System::Registry::{RegGetValueW, HKEY_CURRENT_USER, RRF_RT_REG_DWORD};
    let mut value = 0u32;
    let mut size = std::mem::size_of::<u32>() as u32;
    let status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            w!(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize"),
            w!("EnableTransparency"),
            RRF_RT_REG_DWORD,
            None,
            Some(&mut value as *mut u32 as *mut _),
            Some(&mut size),
        )
    };
    // Missing means the default, which is on.
    status.is_err() || value != 0
}

/// Puts the acrylic behind the main window and remembers whether it took.
pub fn frost(window: &Window) -> bool {
    let frosted = acrylic(window);
    if !frosted {
        log::info!("theme: no acrylic behind the window, a plain ground instead");
    }
    FROSTED.store(frosted, Ordering::Relaxed);
    frosted
}

/// Puts the system acrylic behind a window; false where unsupported or turned off.
#[cfg(windows)]
pub fn acrylic(window: &Window) -> bool {
    use windows::Win32::Graphics::Dwm::{
        DwmExtendFrameIntoClientArea, DwmSetWindowAttribute, DWMSBT_TRANSIENTWINDOW, DWMWA_SYSTEMBACKDROP_TYPE,
    };
    use windows::Win32::UI::Controls::MARGINS;
    let Some(hwnd) = hwnd(window).filter(|_| transparency_enabled()) else { return false };
    let backdrop = DWMSBT_TRANSIENTWINDOW;
    let everywhere = MARGINS { cxLeftWidth: -1, cxRightWidth: -1, cyTopHeight: -1, cyBottomHeight: -1 };
    unsafe {
        DwmExtendFrameIntoClientArea(hwnd, &everywhere).is_ok()
            && DwmSetWindowAttribute(
                hwnd,
                DWMWA_SYSTEMBACKDROP_TYPE,
                &backdrop as *const _ as *const _,
                std::mem::size_of_val(&backdrop) as u32,
            )
            .is_ok()
    }
}

/// Dark or light frame, so the acrylic takes the theme's tint.
#[cfg(windows)]
pub fn set_dark(window: &Window, dark: bool) {
    use windows::Win32::Graphics::Dwm::{DwmSetWindowAttribute, DWMWA_USE_IMMERSIVE_DARK_MODE};
    let Some(hwnd) = hwnd(window) else { return };
    let value = windows::core::BOOL::from(dark);
    unsafe {
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_USE_IMMERSIVE_DARK_MODE,
            &value as *const _ as *const _,
            std::mem::size_of_val(&value) as u32,
        );
    }
}

/// Brings the window up from the taskbar or the tray.
#[cfg(windows)]
pub fn reveal(window: &mut Window, cx: &mut gpui::App) {
    use windows::Win32::UI::WindowsAndMessaging::{IsIconic, ShowWindowAsync, SW_RESTORE, SW_SHOW};
    if let Some(hwnd) = hwnd(window) {
        // Async: a synchronous show would re-enter while the window is borrowed.
        unsafe {
            let command = if IsIconic(hwnd).as_bool() { SW_RESTORE } else { SW_SHOW };
            let _ = ShowWindowAsync(hwnd, command);
        }
    }
    cx.activate(true);
    window.activate_window();
}

/// No acrylic here; the ground is opaque.
#[cfg(not(windows))]
pub fn acrylic(_: &Window) -> bool {
    false
}

/// The window manager draws the frame in its own theme.
#[cfg(not(windows))]
pub fn set_dark(_: &Window, _: bool) {}

/// Brings the window up from the tray.
#[cfg(not(windows))]
pub fn reveal(window: &mut Window, cx: &mut gpui::App) {
    cx.activate(true);
    window.activate_window();
}

thread_local! {
    /// How solid the panels over the picture are against the default look: Settings › Panel transparency.
    static SOLIDITY: std::cell::Cell<f32> = const { std::cell::Cell::new(1.0) };
}

/// Settings › Panel transparency, 0 to 90 percent; 20, the default, draws the panels as designed.
pub fn set_transparency(percent: i32) {
    let opacity = 1.0 - percent.clamp(0, 90) as f32 / 100.0;
    SOLIDITY.set(opacity / 0.8);
}

/// An alpha of the designed look made as solid as the setting says.
fn solid(alpha: f32) -> f32 {
    (alpha * SOLIDITY.get()).clamp(0.0, 1.0)
}

/// The dock under the picture: the panel's navy glass, as see-through as the setting says.
pub fn dock_fill(p: &Palette) -> Background {
    if p.dark {
        angled(160., a(PANEL_TOP, solid(0.4)), a(PANEL_BOTTOM, solid(0.55)))
    } else {
        angled(160., a(WHITE, solid(0.8)), a(WHITE, solid(0.55)))
    }
}

/// The ground under the list laid over the picture in full screen.
pub fn list_over_picture() -> Hsla {
    shade(solid(0.35))
}

/// A two-colour gradient from top to bottom.
pub fn gradient(top: Hsla, bottom: Hsla) -> Background {
    angled(180., top, bottom)
}

/// A two-colour gradient at `angle` degrees, 0 pointing up and turning clockwise.
pub fn angled(angle: f32, from: Hsla, to: Hsla) -> Background {
    linear_gradient(angle, linear_color_stop(from, 0.), linear_color_stop(to, 1.))
}

// ---------------------------------------------------------------- the ground

/// The window's ground: navy from the top left into the deep, translucent over the acrylic.
pub fn backdrop(p: &Palette) -> Background {
    let alpha = if frosted() { 0.9 } else { 1. };
    if p.dark {
        angled(150., a(NAVY_800, alpha), a(NAVY_950, alpha))
    } else {
        angled(150., a(MIST_50, alpha), a(MIST_200, alpha))
    }
}

/// The channel panel's ground: darker than the window's, docked at its left.
pub fn side_ground(p: &Palette) -> Hsla {
    if p.dark { a(SIDE, 0.38) } else { a(WHITE, 0.42) }
}

/// A hairline: under the title bar, beside the channel panel, between groups.
pub fn hairline(p: &Palette) -> Hsla {
    p.line
}

// ---------------------------------------------------------------- edges

/// The thin edge round glass panels and controls.
pub fn edge(p: &Palette) -> Hsla {
    p.stroke
}

/// A stronger edge: menus, dialogs, a focused field.
pub fn edge_strong(p: &Palette) -> Hsla {
    if p.dark { a(EDGE, 0.26) } else { a(NAVY_700, 0.24) }
}

/// The edge of a field that has the keyboard.
pub fn focus_edge(p: &Palette) -> Hsla {
    p.sky.opacity(0.7)
}

/// The sky edge of a lit control or chosen chip.
pub fn lit_edge(p: &Palette) -> Hsla {
    p.sky.opacity(if p.dark { 0.38 } else { 0.5 })
}

// ---------------------------------------------------------------- panels and fills

/// A quiet fill laid over the ground: pill groups, buttons under the pointer.
pub fn pane(p: &Palette) -> Background {
    if p.dark { gradient(a(WHITE, 0.06), a(WHITE, 0.035)) } else { gradient(a(WHITE, 0.72), a(WHITE, 0.55)) }
}

pub fn pane_hover(p: &Palette) -> Background {
    if p.dark { gradient(a(WHITE, 0.1), a(WHITE, 0.06)) } else { gradient(a(WHITE, 0.95), a(WHITE, 0.8)) }
}

/// Navy glass: the picture's panel, the dock, page columns.
pub fn panel_fill(p: &Palette) -> Background {
    if p.dark {
        angled(160., a(PANEL_TOP, 0.4), a(PANEL_BOTTOM, 0.55))
    } else {
        angled(160., a(WHITE, 0.8), a(WHITE, 0.55))
    }
}

/// The soft depth under a glass panel.
pub fn panel_depth(p: &Palette) -> Vec<BoxShadow> {
    vec![BoxShadow {
        color: if p.dark { a(0x02040c, 0.35) } else { a(NAVY_700, 0.1) },
        offset: point(px(0.), px(6.)),
        blur_radius: px(18.),
        spread_radius: px(-6.),
    }]
}

/// A selected or active surface: a row, a menu entry, a lit button. Blue fading to violet.
pub fn lit(p: &Palette) -> Background {
    if p.dark {
        angled(90., a(BLUE_500, 0.3), a(VIOLET_500, 0.1))
    } else {
        angled(90., a(BLUE_500, 0.2), a(VIOLET_500, 0.07))
    }
}

/// A chosen tab chip: a blue tint.
pub fn tint(p: &Palette) -> Hsla {
    if p.dark { a(BLUE_500, 0.22) } else { a(BLUE_500, 0.14) }
}

/// The setup's welcome card: deep blue into violet, in both themes.
pub fn hero_fill(_: &Palette) -> Background {
    angled(140., c(0x1e3a9a), c(0x3a2a8f))
}

/// The accent gradient for primary and active things: blue into violet.
pub fn accent_fill(_: &Palette) -> Background {
    angled(135., c(BLUE_500), c(VIOLET_500))
}

/// The accent gradient under the pointer.
pub fn accent_fill_hover(_: &Palette) -> Background {
    angled(135., c(BLUE_400), c(0x8d74ff))
}

/// A soft glow of `colour` round an element, `radius` wide.
pub fn glow(colour: Hsla, radius: f32) -> Vec<BoxShadow> {
    vec![BoxShadow { color: colour, offset: point(px(0.), px(0.)), blur_radius: px(radius), spread_radius: px(0.) }]
}

/// The blue glow round the accent gradient.
pub fn accent_glow(p: &Palette) -> Vec<BoxShadow> {
    glow(a(0x5078ff, if p.dark { 0.5 } else { 0.35 }), 18.)
}

/// The glow of the selected row's bar and the active tab's underline.
pub fn sky_glow(p: &Palette) -> Vec<BoxShadow> {
    glow(p.sky.opacity(0.8), 8.)
}

/// Cards stay readable over busy grounds.
pub fn card(p: &Palette) -> Background {
    match (p.dark, frosted()) {
        (true, true) => angled(160., a(0x1c2c66, 0.78), a(0x0d1434, 0.86)),
        (true, false) => angled(160., c(0x1a2a62), c(0x0e1638)),
        (false, true) => gradient(a(WHITE, 0.85), a(0xf5f8fd, 0.88)),
        (false, false) => gradient(c(WHITE), c(0xf6f8fc)),
    }
}

pub fn card_hover(p: &Palette) -> Background {
    match (p.dark, frosted()) {
        (true, true) => angled(160., a(0x24367a, 0.84), a(0x111a40, 0.88)),
        (true, false) => angled(160., c(0x213372), c(0x121c44)),
        (false, true) => gradient(a(WHITE, 0.96), a(0xfafbfe, 0.94)),
        (false, false) => gradient(c(WHITE), c(0xfbfcfe)),
    }
}

/// The ground of a page that covers the window: dense enough to hide what is under it.
pub fn page_ground(p: &Palette) -> Hsla {
    match (p.dark, frosted()) {
        (true, true) => a(NAVY_900, 0.95),
        (true, false) => c(NAVY_900),
        (false, true) => a(MIST_100, 0.96),
        (false, false) => p.window,
    }
}

// ---------------------------------------------------------------- form controls

/// A form control's fill at rest and under the pointer: fields, drop-downs, tick boxes.
pub fn control(p: &Palette) -> Hsla {
    if p.dark { a(WHITE, 0.05) } else { a(WHITE, 0.78) }
}

pub fn control_hover(p: &Palette) -> Hsla {
    if p.dark { a(WHITE, 0.09) } else { a(WHITE, 0.98) }
}

/// A form control's edge.
pub fn control_edge(p: &Palette) -> Hsla {
    p.line
}

// ---------------------------------------------------------------- sheets

/// Popups, menus and tool tips: navy sheets, nearly opaque so text over them stays sharp.
pub fn sheet(p: &Palette) -> Background {
    if p.dark {
        angled(160., a(0x18275c, 0.98), a(0x0b1336, 0.98))
    } else {
        gradient(a(WHITE, 0.99), a(0xf3f6fc, 0.99))
    }
}

/// A sheet's entry under the pointer: an accent tint.
pub fn sheet_hover(p: &Palette) -> Hsla {
    if p.dark { a(BLUE_500, 0.2) } else { a(BLUE_500, 0.1) }
}

/// Dialogs over the dimmed window.
pub fn modal(p: &Palette) -> Background {
    if p.dark {
        angled(160., a(0x1a2a62, 0.98), a(0x0a1132, 0.99))
    } else {
        gradient(a(WHITE, 0.99), a(0xf1f5fb, 0.99))
    }
}

/// The dimming behind a dialog.
pub fn scrim(p: &Palette) -> Hsla {
    if p.dark { a(0x02040c, 0.6) } else { a(NAVY_900, 0.32) }
}

// ---------------------------------------------------------------- over the picture

/// Glass over the picture: overlays, the floating dock. Navy in both themes.
pub fn over_picture() -> Background {
    angled(160., a(0x1c2c66, solid(0.8)), a(0x080e28, solid(0.88)))
}

/// Text, rules and tracks drawn straight on the picture: light whatever the theme.
pub fn ink(alpha: f32) -> Hsla {
    a(WHITE, alpha)
}

/// A shade laid over the picture so what is on it reads.
pub fn shade(alpha: f32) -> Hsla {
    a(0x02040c, alpha)
}

/// Behind a picture, where it does not fill its frame.
pub fn picture_ground() -> Hsla {
    c(BLACK)
}

/// The edge of glass over the picture.
pub fn picture_edge() -> Hsla {
    a(EDGE, 0.2)
}

/// Glass over the picture under the pointer.
pub fn over_picture_hover() -> Hsla {
    a(0x2a3d80, 0.92)
}

/// A chip on the picture: LIVE's neighbours, HD, TTX.
pub fn picture_chip() -> Hsla {
    a(SIDE, 0.6)
}

/// The ground of the picture's panel where no picture is.
pub fn stage_ground(p: &Palette) -> Hsla {
    if p.dark { a(0x02040c, 0.6) } else { a(0x02040c, 0.88) }
}

/// Dim text on a picture chip.
pub fn picture_text() -> Hsla {
    a(INK_200, 0.8)
}

/// A navy fade laid over a poster or a still, under text drawn with `ink`.
pub fn picture_fade(alpha: f32) -> Hsla {
    a(NAVY_950, alpha)
}

// ---------------------------------------------------------------- marks

/// Selected text in a field.
pub fn selection() -> Hsla {
    a(BLUE_500, 0.35)
}

/// A mark on a sky fill: navy on the dark ground, white on the light.
pub fn on_sky(p: &Palette) -> Hsla {
    if p.dark { c(NAVY_950) } else { p.on_accent }
}

/// The red gradient of a live or recording bar.
pub fn live_fill(_: &Palette) -> Background {
    angled(90., c(LIVE_600), c(LIVE_500))
}

/// A slider's or timeline's knob.
pub fn knob() -> Hsla {
    c(WHITE)
}

/// Where the pointer is on a track: light on navy, ink on the light ground.
pub fn track_marker(p: &Palette) -> Hsla {
    if p.dark { a(WHITE, 0.55) } else { p.text.opacity(0.45) }
}

/// A plate that reads like print in both themes: an address or a code to copy.
pub fn paper() -> Hsla {
    c(WHITE)
}

pub fn paper_ink() -> Hsla {
    c(BLACK)
}
