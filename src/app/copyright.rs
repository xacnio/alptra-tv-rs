//! Copyright mode: broadcast content (picture, teletext, subtitles) is blurred so the window can be captured.
//! The player surface is not drawn; a small Gaussian-blurred copy is stretched in its place ten times a second.
//! Enabled in Settings, Picture, or for one run with --copyright-mode.

use std::cell::Cell;
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use alptra_player::SurfaceInfo;
use gpui::{div, img, prelude::*, px, AnyElement, Context, ObjectFit, RenderImage};

use super::{tv, AlptraApp};

pub const SETTING_KEY: &str = "copyright_mode";

/// The width the picture is copied at while on; its height follows the picture's shape.
const SAMPLE_W: u32 = 192;
/// The blur on that copy, in its pixels: about a twentieth of the picture's width.
const SIGMA: f64 = 9.5;
const EVERY: Duration = Duration::from_millis(100);

thread_local! {
    static STORED: Cell<bool> = const { Cell::new(false) };
    static FORCED: Cell<Option<bool>> = const { Cell::new(None) };
}

fn forced() -> bool {
    FORCED.get().unwrap_or_else(|| {
        let forced = crate::args::get().has("--copyright-mode");
        FORCED.set(Some(forced));
        forced
    })
}

pub fn on() -> bool {
    forced() || STORED.get()
}

#[derive(Default)]
pub struct Copyright {
    /// The blurred copy of each surface on screen, by its id.
    pictures: HashMap<u64, Arc<RenderImage>>,
    sampling: bool,
    ticking: bool,
}

/// Straight or premultiplied BGRA shrunk by a whole factor and blurred: a smaller image, to be stretched back.
pub fn obscure(bgra: &[u8], width: u32, height: u32, factor: u32, sigma: f64) -> (Vec<u8>, u32, u32) {
    let (w, h) = (width as usize, height as usize);
    let f = factor.max(1) as usize;
    let (sw, sh) = ((w / f).max(1), (h / f).max(1));
    let mut small = vec![0u8; sw * sh * 4];
    for sy in 0..sh {
        for sx in 0..sw {
            let mut sum = [0u64; 4];
            let mut count = 0u64;
            for y in sy * f..((sy + 1) * f).min(h) {
                for x in sx * f..((sx + 1) * f).min(w) {
                    let at = (y * w + x) * 4;
                    if at + 3 >= bgra.len() {
                        continue;
                    }
                    for (channel, total) in sum.iter_mut().enumerate() {
                        *total += u64::from(bgra[at + channel]);
                    }
                    count += 1;
                }
            }
            let to = (sy * sw + sx) * 4;
            for (channel, total) in sum.iter().enumerate() {
                small[to + channel] = total.checked_div(count).unwrap_or(0) as u8;
            }
        }
    }
    gaussian_blur(&mut small, sw, sh, sigma);
    (small, sw as u32, sh as u32)
}

/// A Gaussian blur of every channel, in place: one pass along the rows, one down the columns, edges held.
pub fn gaussian_blur(pixels: &mut [u8], width: usize, height: usize, sigma: f64) {
    if width == 0 || height == 0 || pixels.len() < width * height * 4 {
        return;
    }
    let radius = ((sigma * 3.).ceil() as isize).max(1);
    let mut kernel: Vec<f64> = (-radius..=radius).map(|i| (-((i * i) as f64) / (2. * sigma * sigma)).exp()).collect();
    let sum: f64 = kernel.iter().sum();
    kernel.iter_mut().for_each(|k| *k /= sum);

    let pass = |from: &[u8], to: &mut [u8], across: bool| {
        for y in 0..height {
            for x in 0..width {
                let mut total = [0f64; 4];
                for k in -radius..=radius {
                    let (sx, sy) = if across {
                        ((x as isize + k).clamp(0, width as isize - 1) as usize, y)
                    } else {
                        (x, (y as isize + k).clamp(0, height as isize - 1) as usize)
                    };
                    let at = (sy * width + sx) * 4;
                    let weight = kernel[(k + radius) as usize];
                    for (channel, value) in total.iter_mut().enumerate() {
                        *value += f64::from(from[at + channel]) * weight;
                    }
                }
                let at = (y * width + x) * 4;
                for (channel, value) in total.iter().enumerate() {
                    to[at + channel] = value.round().clamp(0., 255.) as u8;
                }
            }
        }
    };
    let mut across = vec![0u8; width * height * 4];
    pass(pixels, &mut across, true);
    pass(&across, pixels, false);
}

/// The picture of `info`, small, opaque and blurred, as BGRA rows.
fn blurred_frame(info: &SurfaceInfo, width: u32, sigma: f64) -> Option<(u32, u32, Vec<u8>)> {
    let height = ((width as f64 * info.height as f64 / info.width.max(1) as f64).round() as u32).clamp(1, width * 4);
    let mut pixels = alptra_player::capture::sample(info, width, height).ok()?;
    // The copy's own alpha is not the picture's.
    pixels.iter_mut().skip(3).step_by(4).for_each(|alpha| *alpha = 255);
    gaussian_blur(&mut pixels, width as usize, height as usize, sigma);
    Some((width, height, pixels))
}

impl AlptraApp {
    /// From the settings: the stored choice; --copyright-mode keeps it on whatever is stored.
    pub(super) fn set_copyright_stored(&mut self, stored: bool, cx: &mut Context<Self>) {
        let before = on();
        STORED.set(stored);
        if on() != before {
            log::info!("copyright mode {}", if on() { "on" } else { "off" });
            self.copyright_changed(cx);
        }
    }

    fn copyright_changed(&mut self, cx: &mut Context<Self>) {
        if on() {
            self.start_copyright(cx);
        } else {
            for (_, image) in self.copyright.pictures.drain() {
                cx.defer(move |cx| cx.drop_image(image, None));
            }
        }
        // The page and the subtitle on screen drawn again, blurred or not.
        if self.teletext.open {
            self.show_teletext_page(self.teletext.page, cx);
        }
        self.redraw_subtitle(cx);
        cx.notify();
    }

    /// The sampling loop, started once it is first wanted; it samples only while the mode is on.
    pub(super) fn start_copyright(&mut self, cx: &mut Context<Self>) {
        if self.copyright.ticking || !on() {
            return;
        }
        self.copyright.ticking = true;
        self.copyright_tick(cx);
    }

    fn copyright_tick(&mut self, cx: &mut Context<Self>) {
        tv::after(cx, EVERY, |app, cx| {
            if !on() {
                app.copyright.ticking = false;
                return;
            }
            app.copyright_sample(cx);
            app.copyright_tick(cx);
        });
    }

    /// Every picture on screen, with the width its copy is taken at.
    fn surfaces_on_screen(&self) -> Vec<(SurfaceInfo, u32, f64)> {
        let mut found = Vec::new();
        let main_shown = self.tv.picture_ready || self.tv.paused || self.tv.still_frame;
        if self.multiview.on {
            // A tile is at most half the stage: half the copy keeps the same softness.
            for tile in &self.multiview.tiles {
                let (player, ready) =
                    if tile.borrowed { (self.tv.player.as_ref(), main_shown) } else { (tile.player.as_ref(), tile.picture) };
                if let Some(info) = player.and_then(|p| p.player.surface()).filter(|_| ready) {
                    found.push((info, SAMPLE_W / 2, SIGMA / 2.));
                }
            }
        } else if let Some(info) = self.tv.player.as_ref().and_then(|p| p.player.surface()).filter(|_| main_shown) {
            found.push((info, SAMPLE_W, SIGMA));
        }
        found
    }

    fn copyright_sample(&mut self, cx: &mut Context<Self>) {
        if self.copyright.sampling || self.in_background {
            return;
        }
        let surfaces = self.surfaces_on_screen();
        let ids: Vec<u64> = surfaces.iter().map(|(info, _, _)| info.id).collect();
        let gone: Vec<u64> = self.copyright.pictures.keys().copied().filter(|id| !ids.contains(id)).collect();
        for id in gone {
            if let Some(image) = self.copyright.pictures.remove(&id) {
                cx.defer(move |cx| cx.drop_image(image, None));
            }
        }
        if surfaces.is_empty() {
            return;
        }
        self.copyright.sampling = true;
        tv::work(
            cx,
            move || {
                surfaces
                    .into_iter()
                    .filter_map(|(info, width, sigma)| blurred_frame(&info, width, sigma).map(|frame| (info.id, frame)))
                    .collect::<Vec<_>>()
            },
            |app, frames, cx| {
                app.copyright.sampling = false;
                if !on() {
                    return;
                }
                for (id, (width, height, bgra)) in frames {
                    let Some(buffer) = image::RgbaImage::from_raw(width, height, bgra) else { continue };
                    let image = Arc::new(RenderImage::new(vec![image::Frame::new(buffer)]));
                    if let Some(old) = app.copyright.pictures.insert(id, image) {
                        cx.defer(move |cx| cx.drop_image(old, None));
                    }
                }
                cx.notify();
            },
        );
    }

    /// Whether the blurred copy of a surface has been made.
    pub(super) fn copyright_has(&self, id: u64) -> bool {
        self.copyright.pictures.contains_key(&id)
    }

    /// Where a surface is drawn while the mode is on: its blurred copy, or nothing until the first one is made.
    pub(super) fn blurred_picture(&self, info: &SurfaceInfo, fit: ObjectFit, corner: f32) -> AnyElement {
        match self.copyright.pictures.get(&info.id) {
            Some(image) => img(image.clone()).size_full().object_fit(fit).rounded(px(corner)).into_any_element(),
            None => div().size_full().into_any_element(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn obscure_shrinks_and_keeps_a_flat_colour() {
        let bgra: Vec<u8> = [10u8, 20, 30, 255].repeat(16 * 8);
        let (small, w, h) = obscure(&bgra, 16, 8, 4, 3.);
        assert_eq!((w, h), (4, 2));
        assert!(small.chunks(4).all(|p| p == [10, 20, 30, 255]));
    }

    #[test]
    fn blur_spreads_a_bright_point() {
        let mut pixels = vec![0u8; 9 * 9 * 4];
        pixels[(4 * 9 + 4) * 4] = 255;
        gaussian_blur(&mut pixels, 9, 9, 1.5);
        assert!(pixels[(4 * 9 + 4) * 4] < 255);
        assert!(pixels[(4 * 9 + 5) * 4] > 0);
    }
}
