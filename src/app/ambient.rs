//! Ambient light: the picture's edge colours laid behind the window. Sampled twice a second at 24x14, blurred,
//! saturated, mixed into the theme's ground and eased towards each new sample every frame.

use std::time::{Duration, Instant};

use gpui::{div, linear_color_stop, linear_gradient, prelude::*, relative, AnyElement, Context, Hsla, Rgba, Window};

use super::{tv, AlptraApp};
use crate::theme::Palette;

pub const SAMPLE_W: u32 = 24;
pub const SAMPLE_H: u32 = 14;
const EVERY: Duration = Duration::from_millis(500);

/// The ground the light rises out of: dark, and the light theme's.
const DARK_GROUND: [f32; 3] = [14., 17., 22.];
const LIGHT_GROUND: [f32; 3] = [243., 243., 243.];
/// How far the colour is pushed from grey first: an average of a strip is greyer than anything in it.
const SATURATION: f32 = 1.8;
/// How much of the picture's colour the window takes: dark theme, light theme.
const DARK_TINT: f32 = 0.85;
const LIGHT_TINT: f32 = 0.5;
/// The brightest a dark window may get, and the darkest a light one, as luminance out of 255.
const CEILING: f32 = 120.;
const FLOOR: f32 = 190.;
/// How strongly the top and bottom colours come in over the colour across.
const EDGE_ALPHA: f32 = 210.;
/// The light covers this share of the way each frame: 1 - e^(-ms/this).
const APPROACH_MS: f32 = 300.;

type Rgb = [f32; 3];

#[derive(Default)]
pub struct Ambient {
    pub on: bool,
    /// 0 to 0.9 of the light taken away.
    pub dim: f32,
    /// The picture's edges as sampled: left, right, top, bottom.
    sample: Option<[Rgb; 4]>,
    /// Each region's alpha and colour: as shown, and where it is heading.
    now: [[f32; 4]; 4],
    goal: [[f32; 4]; 4],
    shown: bool,
    dark: bool,
    last_frame: Option<Instant>,
    sampling: bool,
    ticking: bool,
}

/// Two passes of a 3x3 box blur over the BGRA sample.
pub fn blur(pixels: &mut [u8], width: usize, height: usize) {
    let mut source = pixels.to_vec();
    for _ in 0..2 {
        source.copy_from_slice(pixels);
        for y in 0..height {
            for x in 0..width {
                for channel in 0..3 {
                    let (mut sum, mut count) = (0u32, 0u32);
                    for dy in -1i32..=1 {
                        for dx in -1i32..=1 {
                            let (sx, sy) = (x as i32 + dx, y as i32 + dy);
                            if sx >= 0 && sy >= 0 && (sx as usize) < width && (sy as usize) < height {
                                sum += source[(sy as usize * width + sx as usize) * 4 + channel] as u32;
                                count += 1;
                            }
                        }
                    }
                    pixels[(y * width + x) * 4 + channel] = (sum / count) as u8;
                }
            }
        }
    }
}

/// The average colour of a block of the BGRA sample, as RGB.
fn average(pixels: &[u8], width: usize, (x0, y0, w, h): (usize, usize, usize, usize)) -> Rgb {
    let mut sum = [0f32; 3];
    for y in y0..y0 + h {
        for x in x0..x0 + w {
            let at = (y * width + x) * 4;
            sum[0] += pixels[at + 2] as f32;
            sum[1] += pixels[at + 1] as f32;
            sum[2] += pixels[at] as f32;
        }
    }
    let count = (w * h) as f32;
    sum.map(|v| v / count)
}

/// The left, right, top and bottom edges of the blurred sample.
pub fn edges(pixels: &[u8]) -> [Rgb; 4] {
    let (w, h) = (SAMPLE_W as usize, SAMPLE_H as usize);
    [average(pixels, w, (0, 0, 6, h)), average(pixels, w, (w - 6, 0, 6, h)), average(pixels, w, (0, 0, w, 4)), average(pixels, w, (0, h - 4, w, 4))]
}

fn luminance([r, g, b]: Rgb) -> f32 {
    0.2126 * r + 0.7152 * g + 0.0722 * b
}

fn saturated(colour: Rgb) -> Rgb {
    let grey = luminance(colour);
    colour.map(|c| (grey + (c - grey) * SATURATION).clamp(0., 255.))
}

/// The colour toned for a dark window: saturated, mixed into the dark ground, capped in brightness.
pub fn tone_dark(colour: Rgb) -> Rgb {
    let mut c = saturated(colour);
    for (v, ground) in c.iter_mut().zip(DARK_GROUND) {
        *v = ground * (1. - DARK_TINT) + *v * DARK_TINT;
    }
    let l = luminance(c);
    if l > CEILING {
        c = c.map(|v| v * CEILING / l);
    }
    c.map(|v| v.clamp(0., 255.))
}

/// The colour toned for a light window: half mixed into the light ground, lifted towards white.
pub fn tone_light(colour: Rgb) -> Rgb {
    let mut c = saturated(colour);
    for (v, ground) in c.iter_mut().zip(LIGHT_GROUND) {
        *v = ground * (1. - LIGHT_TINT) + *v * LIGHT_TINT;
    }
    let l = luminance(c);
    if l < FLOOR {
        let lift = (FLOOR - l) / (255. - l).max(1.);
        c = c.map(|v| v + (255. - v) * lift);
    }
    c.map(|v| v.clamp(0., 255.))
}

impl Ambient {
    fn ground(&self) -> Rgb {
        if self.dark { DARK_GROUND } else { LIGHT_GROUND }
    }

    fn tone_goals(&mut self) {
        let Some(sample) = self.sample else { return };
        for (region, colour) in sample.into_iter().enumerate() {
            let toned = if self.dark { tone_dark(colour) } else { tone_light(colour) };
            let alpha = if region < 2 { 255. } else { EDGE_ALPHA };
            self.goal[region] = [alpha, toned[0], toned[1], toned[2]];
        }
    }

    fn sampled(&mut self, sample: [Rgb; 4]) {
        self.sample = Some(sample);
        self.tone_goals();
        if !self.shown {
            // Rising out of the ground rather than appearing at full colour.
            let [r, g, b] = self.ground();
            self.now = [[255., r, g, b], [255., r, g, b], [0., r, g, b], [0., r, g, b]];
            self.shown = true;
            self.last_frame = None;
        }
    }

    pub fn hide(&mut self) {
        self.shown = false;
        self.sample = None;
    }

    /// One frame's move towards the goal; true while it is still moving.
    fn step(&mut self) -> bool {
        let now = Instant::now();
        let since = self.last_frame.map_or(16., |at| (now - at).as_secs_f32() * 1000.).clamp(1., 250.);
        self.last_frame = Some(now);
        let share = 1. - (-since / APPROACH_MS).exp();
        let mut moving = false;
        for (shown, goal) in self.now.iter_mut().zip(self.goal) {
            for (v, g) in shown.iter_mut().zip(goal) {
                if (g - *v).abs() > 0.25 {
                    *v += (g - *v) * share;
                    moving = true;
                } else {
                    *v = g;
                }
            }
        }
        moving
    }

    /// A region's colour as painted, the dimming laid on.
    fn colour(&self, region: usize, alpha: Option<f32>) -> Hsla {
        let [a, r, g, b] = self.now[region];
        let towards = if self.dark { [0., 0., 0.] } else { LIGHT_GROUND };
        let mix = |v: f32, t: f32| (v + (t - v) * self.dim) / 255.;
        Rgba { r: mix(r, towards[0]), g: mix(g, towards[1]), b: mix(b, towards[2]), a: alpha.unwrap_or(a / 255.) }.into()
    }
}

impl AlptraApp {
    /// The sampling loop, started once; it samples only while the light is on and a picture plays.
    pub(super) fn start_ambient(&mut self, cx: &mut Context<Self>) {
        if self.ambient.ticking {
            return;
        }
        self.ambient.ticking = true;
        self.ambient_tick(cx);
    }

    fn ambient_tick(&mut self, cx: &mut Context<Self>) {
        tv::after(cx, EVERY, |app, cx| {
            app.ambient_sample(cx);
            app.ambient_tick(cx);
        });
    }

    fn ambient_sample(&mut self, cx: &mut Context<Self>) {
        if !self.ambient.on || self.in_background || self.ambient.sampling {
            return;
        }
        let playing = self.tv.picture_ready && !self.tv.paused && !self.multiview.on;
        let info = self.tv.player.as_ref().filter(|_| playing).and_then(|p| p.player.surface());
        let Some(info) = info else {
            // Nothing on screen: the light goes back to the window's own ground.
            if self.tv.current.is_none() && !self.vod_on_screen() && self.ambient.shown {
                self.ambient.hide();
                cx.notify();
            }
            return;
        };
        self.ambient.sampling = true;
        tv::work(
            cx,
            move || {
                let mut pixels = alptra_player::capture::sample(&info, SAMPLE_W, SAMPLE_H).ok()?;
                blur(&mut pixels, SAMPLE_W as usize, SAMPLE_H as usize);
                Some(edges(&pixels))
            },
            |app, sample, cx| {
                app.ambient.sampling = false;
                if let Some(sample) = sample.filter(|_| app.ambient.on) {
                    app.ambient.sampled(sample);
                    cx.notify();
                }
            },
        );
    }

    pub(super) fn set_ambient_on(&mut self, on: bool, cx: &mut Context<Self>) {
        self.ambient.on = on;
        if !on {
            self.ambient.hide();
        }
        log::info!("ambient light: {}", if on { "whole window" } else { "off" });
        cx.notify();
    }

    pub(super) fn set_ambient_dim(&mut self, percent: i32, cx: &mut Context<Self>) {
        self.ambient.dim = percent.clamp(0, 90) as f32 / 100.;
        cx.notify();
    }

    /// Whether the light is up behind the window.
    /// Lit only while a picture fills the window; a page over it keeps the window's own ground.
    pub(super) fn ambient_lit(&self) -> bool {
        self.ambient.on
            && self.ambient.shown
            && !self.vod.open
            && !self.recordings_page_open()
            && !self.guide_open()
            && !self.manager_open()
            && !self.settings_cover()
            && self.setup.is_none()
            && self.tour.is_none()
    }

    /// The light behind everything, moved a frame towards the last sample.
    pub(super) fn ambient_layer(&mut self, palette: &Palette, window: &mut Window) -> Option<AnyElement> {
        if !self.ambient_lit() {
            return None;
        }
        if self.ambient.dark != palette.dark {
            // A change of theme is toned again and put up at once.
            self.ambient.dark = palette.dark;
            self.ambient.tone_goals();
            self.ambient.now = self.ambient.goal;
        }
        if self.ambient.step() {
            window.request_animation_frame();
        }
        let a = &self.ambient;
        let (left, right, top, bottom) = (a.colour(0, None), a.colour(1, None), a.colour(2, None), a.colour(3, None));
        let fade = |c: Hsla| c.opacity(0.);
        Some(
            div()
                .absolute()
                .inset_0()
                .bg(linear_gradient(90., linear_color_stop(left, 0.), linear_color_stop(right, 1.)))
                // The top and bottom colours fade in from their edges.
                .child(div().absolute().top_0().left_0().right_0().h(relative(0.5)).bg(linear_gradient(
                    180.,
                    linear_color_stop(top, 0.),
                    linear_color_stop(fade(top), 1.),
                )))
                .child(div().absolute().bottom_0().left_0().right_0().h(relative(0.5)).bg(linear_gradient(
                    180.,
                    linear_color_stop(fade(bottom), 0.),
                    linear_color_stop(bottom, 1.),
                )))
                .into_any_element(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dark_tone_keeps_white_text_readable() {
        let toned = tone_dark([255., 255., 255.]);
        assert!(luminance(toned) <= CEILING + 0.5);
        let red = tone_dark([200., 20., 20.]);
        assert!(red[0] > red[1] && red[0] > red[2]);
    }

    #[test]
    fn light_tone_keeps_dark_text_readable() {
        assert!(luminance(tone_light([0., 0., 0.])) >= FLOOR - 0.5);
        let blue = tone_light([20., 40., 220.]);
        assert!(blue[2] > blue[0]);
    }

    #[test]
    fn edges_follow_the_picture() {
        let (w, h) = (SAMPLE_W as usize, SAMPLE_H as usize);
        let mut pixels = vec![0u8; w * h * 4];
        for y in 0..h {
            for x in 0..w {
                let at = (y * w + x) * 4;
                // Red on the left half, blue on the right, as BGRA.
                if x < w / 2 {
                    pixels[at + 2] = 200;
                } else {
                    pixels[at] = 200;
                }
            }
        }
        let [left, right, ..] = edges(&pixels);
        assert_eq!(left, [200., 0., 0.]);
        assert_eq!(right, [0., 0., 200.]);
    }

    #[test]
    fn the_light_settles_on_its_goal() {
        let mut ambient = Ambient { dark: true, ..Default::default() };
        ambient.sampled([[100., 50., 20.]; 4]);
        for _ in 0..400 {
            ambient.last_frame = Some(Instant::now() - Duration::from_millis(16));
            ambient.step();
        }
        assert_eq!(ambient.now, ambient.goal);
    }
}
