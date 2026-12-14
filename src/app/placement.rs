//! The window's size at start: 72 % of the primary screen's work area wide, with the height a picture of the
//! chosen shape and its bars need, so nothing changes once the first channel shows.

/// A rectangle in physical pixels.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

/// How much of the screen's width the window takes at start.
const START_WIDTH_SHARE: f64 = 0.72;
/// The most of the screen's height the window may take at start.
const START_HEIGHT_SHARE: f64 = 0.9;

/// The smallest the window may be made, in logical pixels.
pub const MIN_WIDTH: f32 = 640.;
pub const MIN_HEIGHT: f32 = 400.;

/// The client size, in effective pixels, that fits a picture of `shape` beside the list and over the bar with
/// no margin: 72 % of the work area's width, less on short screens. `work` is in effective pixels too.
pub fn start_size_shaped(work: (f64, f64), shape: f64, sidebar: Option<f64>) -> (f64, f64) {
    use super::window_shape::{docked_height, docked_width};
    let mut width = work.0 * START_WIDTH_SHARE;
    let mut height = docked_height(width, shape, sidebar);
    let tallest = work.1 * START_HEIGHT_SHARE;
    if height > tallest {
        width = docked_width(tallest, shape, sidebar);
        height = docked_height(width, shape, sidebar);
    }
    (width.round(), height.round())
}

/// The primary screen's work area and its scale (1.0 at 96 DPI and Windows' text at its usual size).
#[cfg(windows)]
pub fn primary_work_area() -> Option<(Rect, f32)> {
    use windows::Win32::Foundation::{POINT, RECT};
    use windows::Win32::Graphics::Gdi::{MonitorFromPoint, MONITOR_DEFAULTTOPRIMARY};
    use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
    use windows::Win32::UI::WindowsAndMessaging::{
        SystemParametersInfoW, SPI_GETWORKAREA, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS,
    };
    let mut area = RECT::default();
    unsafe {
        SystemParametersInfoW(
            SPI_GETWORKAREA,
            0,
            Some(&mut area as *mut _ as *mut _),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        )
        .ok()?;
    }
    let monitor = unsafe { MonitorFromPoint(POINT { x: area.left, y: area.top }, MONITOR_DEFAULTTOPRIMARY) };
    let (mut dpi_x, mut dpi_y) = (96u32, 96u32);
    if unsafe { GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut dpi_x, &mut dpi_y) }.is_err() {
        dpi_x = 96;
    }
    let rect = Rect { x: area.left, y: area.top, width: area.right - area.left, height: area.bottom - area.top };
    Some((rect, dpi_x as f32 / 96. * gpui::text_scale()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn opens_at_the_shape() {
        let (w, h) = start_size_shaped((1920., 1032.), 16. / 9., Some(25.));
        assert_eq!(w, 1382.);
        assert!((super::super::window_shape::docked_height(w, 16. / 9., Some(25.)) - h).abs() < 1.);
    }

    #[test]
    fn short_screen_caps_the_height() {
        let (w, h) = start_size_shaped((2560., 700.), 16. / 9., None);
        assert!(h <= 630. && w < 2560. * 0.72);
    }
}
