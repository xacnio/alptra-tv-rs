//! The ring round a radio channel's logo that moves with its sound: the newest samples the player played,
//! turned into bands on a logarithmic scale, the same bands running both ways round the ring.

use std::cell::RefCell;
use std::f32::consts::{PI, TAU};
use std::sync::Arc;
use std::time::{Duration, Instant};

use alptra_player::tap::{SampleTap, TAP_SIZE};
use gpui::{canvas, point, prelude::*, px, rgba, AnyElement, Bounds, Context, PathBuilder, Pixels};

use super::tv;
use super::AlptraApp;

const BANDS: usize = 36;
/// Where the bars start from the centre, how long they can grow, and the side the ring is drawn for.
const RING_SIDE: f32 = 430.;
const RADIUS: f32 = 124.;
const BAR: f32 = 36.;
const FRAME: Duration = Duration::from_millis(33);

struct Spectrum {
    tap: Arc<SampleTap>,
    samples: Box<[f32; TAP_SIZE]>,
    real: Vec<f32>,
    imaginary: Vec<f32>,
    window: Vec<f32>,
    levels: [f32; BANDS],
    shown: [f32; BANDS],
    version: u64,
    ticking: bool,
}

thread_local! {
    static SPECTRUM: RefCell<Option<Spectrum>> = const { RefCell::new(None) };
}

impl Spectrum {
    fn new() -> Self {
        let window = (0..TAP_SIZE).map(|i| 0.5 - 0.5 * (TAU * i as f32 / (TAP_SIZE - 1) as f32).cos()).collect();
        Self {
            tap: Arc::new(SampleTap::default()),
            samples: Box::new([0.; TAP_SIZE]),
            real: vec![0.; TAP_SIZE],
            imaginary: vec![0.; TAP_SIZE],
            window,
            levels: [0.; BANDS],
            shown: [0.; BANDS],
            version: u64::MAX,
            ticking: false,
        }
    }

    /// The newest bands, or the old ones falling away when no sound has come for a moment.
    fn analyse(&mut self) {
        let latest = self.tap.latest(&mut self.samples);
        let fresh = latest.count >= TAP_SIZE / 2 && latest.at.is_some_and(|at| at.elapsed() < Duration::from_millis(250));
        if fresh && latest.version != self.version {
            self.version = latest.version;
            self.transform(latest.rate);
        } else if !fresh {
            self.levels.iter_mut().for_each(|level| *level *= 0.72);
        }
        for (shown, level) in self.shown.iter_mut().zip(self.levels) {
            *shown += (level - *shown) * 0.42;
        }
    }

    fn transform(&mut self, rate: u32) {
        let mean = self.samples.iter().sum::<f32>() / TAP_SIZE as f32;
        for i in 0..TAP_SIZE {
            self.real[i] = (self.samples[i] - mean) * self.window[i];
            self.imaginary[i] = 0.;
        }
        fft(&mut self.real, &mut self.imaginary);
        let rate = rate as f32;
        let low = 55f32;
        let high = 18_000f32.min(rate * 0.46);
        let ratio = high / low;
        // Makes up for the window.
        let scale = 4. / TAP_SIZE as f32;
        for band in 0..BANDS {
            let lower = low * ratio.powf(band as f32 / BANDS as f32);
            let upper = low * ratio.powf((band + 1) as f32 / BANDS as f32);
            let first = ((lower * TAP_SIZE as f32 / rate).floor() as usize).clamp(1, TAP_SIZE / 2 - 1);
            let last = ((upper * TAP_SIZE as f32 / rate).ceil() as usize).clamp(first + 1, TAP_SIZE / 2);
            let power: f32 = (first..last).map(|bin| self.real[bin].powi(2) + self.imaginary[bin].powi(2)).sum();
            let magnitude = (power / (last - first) as f32).sqrt() * scale;
            let decibels = 20. * (magnitude + 1e-7).log10();
            let mut target = ((decibels + 68.) / 54.).clamp(0., 1.).powf(0.72);
            if !target.is_finite() {
                target = 0.;
            }
            // Quick to rise with a beat, slower to fall, so the ring flows rather than flickers.
            let response = if target > self.levels[band] { 0.68 } else { 0.16 };
            self.levels[band] += (target - self.levels[band]) * response;
        }
    }
}

/// A circle filled and edged as asked.
fn circle(window: &mut gpui::Window, centre: gpui::Point<Pixels>, radius: f32, fill: Option<gpui::Rgba>, edge: Option<(gpui::Rgba, f32)>) {
    let points: Vec<_> = (0..96)
        .map(|i| {
            let angle = i as f32 * TAU / 96.;
            point(centre.x + px(angle.cos() * radius), centre.y + px(angle.sin() * radius))
        })
        .collect();
    if let Some(colour) = fill {
        let mut path = PathBuilder::fill();
        path.add_polygon(&points, true);
        if let Ok(path) = path.build() {
            window.paint_path(path, colour);
        }
    }
    if let Some((colour, width)) = edge {
        let mut path = PathBuilder::stroke(px(width));
        path.add_polygon(&points, true);
        if let Ok(path) = path.build() {
            window.paint_path(path, colour);
        }
    }
}

/// In-place radix-2 FFT.
fn fft(real: &mut [f32], imaginary: &mut [f32]) {
    let n = real.len();
    let mut j = 0;
    for i in 1..n {
        let mut bit = n >> 1;
        while j & bit != 0 {
            j ^= bit;
            bit >>= 1;
        }
        j ^= bit;
        if i < j {
            real.swap(i, j);
            imaginary.swap(i, j);
        }
    }
    let mut length = 2;
    while length <= n {
        let angle = -TAU / length as f32;
        let (step_re, step_im) = (angle.cos(), angle.sin());
        for start in (0..n).step_by(length) {
            let (mut re, mut im) = (1f32, 0f32);
            let half = length / 2;
            for offset in 0..half {
                let (even, odd) = (start + offset, start + offset + half);
                let odd_re = real[odd] * re - imaginary[odd] * im;
                let odd_im = real[odd] * im + imaginary[odd] * re;
                real[odd] = real[even] - odd_re;
                imaginary[odd] = imaginary[even] - odd_im;
                real[even] += odd_re;
                imaginary[even] += odd_im;
                let next = re * step_re - im * step_im;
                im = re * step_im + im * step_re;
                re = next;
            }
        }
        length <<= 1;
    }
}

impl AlptraApp {
    /// The ring for the radio screen; the player is given the tap and the ring kept moving while it is drawn.
    pub(super) fn spectrum_ring(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let (tap, start) = SPECTRUM.with(|s| {
            let mut s = s.borrow_mut();
            let spectrum = s.get_or_insert_with(Spectrum::new);
            let start = !spectrum.ticking;
            spectrum.ticking = true;
            (spectrum.tap.clone(), start)
        });
        if let Some(playing) = &self.tv.player {
            let mut slot = playing.player.shared.tap.lock().unwrap_or_else(|e| e.into_inner());
            if slot.as_ref().is_none_or(|t| !Arc::ptr_eq(t, &tap)) {
                *slot = Some(tap);
            }
        }
        if start {
            self.spectrum_tick(Instant::now(), cx);
        }
        let shown = SPECTRUM.with(|s| s.borrow().as_ref().map(|s| s.shown)).unwrap_or([0.; BANDS]);
        canvas(|_, _, _| {}, move |bounds: Bounds<Pixels>, _, window, _| {
            let centre = bounds.center();
            let side = f32::from(bounds.size.width.min(bounds.size.height));
            let k = (side / RING_SIDE).min(1.);
            // Faint guide rings under the bars give the spectrum a continuous base.
            circle(window, centre, 128. * k, None, Some((rgba(0x4bcbff40), 2. * k.max(0.5))));
            circle(window, centre, 133. * k, None, Some((rgba(0x5f7eff18), k.max(0.5))));
            let count = BANDS * 2;
            for i in 0..count {
                let angle = i as f32 * TAU / count as f32;
                let (dx, dy) = (angle.cos(), angle.sin());
                // Low notes meet at the right, high ones at the left.
                let band = if i < BANDS { i } else { count - 1 - i };
                let length = BAR * (0.16 + shown[band] * 2.15) * k;
                let from = point(centre.x + px(dx * RADIUS * k), centre.y + px(dy * RADIUS * k));
                let to = point(from.x + px(dx * length), from.y + px(dy * length));
                // One gradient from cyan to violet round the ring.
                let blend = 0.5 + 0.5 * (angle - PI / 3.).sin();
                let mix = |a: f32, b: f32| (a + (b - a) * blend).round() as u32;
                let colour = rgba((mix(0x42 as f32, 0x9b as f32) << 24) | (mix(0xd5 as f32, 0x78 as f32) << 16) | (0xff << 8) | 0xee);
                let mut path = PathBuilder::stroke(px(2.25 * k.max(0.5)));
                path.move_to(from);
                path.line_to(to);
                if let Ok(path) = path.build() {
                    window.paint_path(path, colour);
                }
            }
            // The dark disc the logo and its lines stand on.
            circle(window, centre, RADIUS * k, Some(rgba(0x0a111dd9)), Some((rgba(0x52d4ffb0), 1.5 * k.max(0.5))));
        })
        .absolute()
        .size_full()
        .into_any_element()
    }

    /// Moves the ring on while a radio channel is on screen; then the player lets go of the tap.
    fn spectrum_tick(&mut self, _: Instant, cx: &mut Context<Self>) {
        tv::after(cx, FRAME, |app, cx| {
            let radio = app.tv.current.as_ref().is_some_and(|row| row.is_radio()) && !app.multiview.on && !app.in_background;
            if !radio {
                SPECTRUM.with(|s| s.borrow_mut().take());
                if let Some(playing) = &app.tv.player {
                    playing.player.shared.tap.lock().unwrap_or_else(|e| e.into_inner()).take();
                }
                return;
            }
            SPECTRUM.with(|s| {
                if let Some(spectrum) = s.borrow_mut().as_mut() {
                    spectrum.analyse();
                }
            });
            cx.notify();
            app.spectrum_tick(Instant::now(), cx);
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_tone_lights_its_band() {
        let mut spectrum = Spectrum::new();
        for (i, sample) in spectrum.samples.iter_mut().enumerate() {
            *sample = (TAU * 1000. * i as f32 / 48_000.).sin() * 0.5;
        }
        spectrum.transform(48_000);
        let loudest = (0..BANDS).max_by(|a, b| spectrum.levels[*a].total_cmp(&spectrum.levels[*b])).unwrap();
        let ratio = (18_000f32 / 55.).ln();
        let expected = ((1000f32 / 55.).ln() / ratio * BANDS as f32) as usize;
        assert!(loudest.abs_diff(expected) <= 1, "{loudest} vs {expected}");
    }
}
