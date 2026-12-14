//! The channel-change effect. The next channel opens without waiting; the effect starts once its picture is up,
//! using the old channel's last frame copied as the change begins: crossfade, slide (from the right towards
//! higher numbers), zoom, wipe, or through black. Off, the last frame stays until the next picture comes.

use std::rc::Rc;
use std::time::{Duration, Instant};

use alptra_player::capture::{self, Still};
use gpui::{div, point, prelude::*, px, size, AnyElement, Bounds, ObjectFit, SharedTexture, Window};
use gpui::surface;

use super::rows::Row;
use super::AlptraApp;

/// The longest the old frame waits for the next channel's picture.
const LONGEST_WAIT: Duration = Duration::from_secs(12);
/// The most channels shown passing in a slide: more go by too fast to be told apart.
const MOST_PASSING: usize = 6;

/// A channel a slide passes on its way.
pub struct Passing {
    number: i32,
    name: String,
    logo: Option<std::sync::Arc<gpui::Image>>,
    initials: String,
}

/// A few of the channels between two places in the list, spread evenly however far the jump, in the order
/// they pass.
fn passing_between(start: usize, end: usize) -> Vec<usize> {
    let between = start.abs_diff(end).saturating_sub(1);
    if between == 0 {
        return Vec::new();
    }
    let shown = between.min(MOST_PASSING);
    (1..=shown)
        .map(|i| {
            let offset = ((i * (between + 1)) as f64 / (shown + 1) as f64).round() as usize;
            let offset = offset.clamp(1, between);
            if end > start { start + offset } else { start - offset }
        })
        .collect()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Effect {
    /// The last frame stays until the next picture, then is gone.
    Cut,
    Crossfade,
    Black,
    Slide,
    Zoom,
    Wipe,
}

impl Effect {
    /// The setting's value as an effect: 0 off, 1 crossfade, 2 black, 3 slide, 4 zoom, 5 wipe.
    pub fn from_setting(value: i32) -> Self {
        match value {
            1 => Self::Crossfade,
            2 => Self::Black,
            3 => Self::Slide,
            4 => Self::Zoom,
            5 => Self::Wipe,
            _ => Self::Cut,
        }
    }
}

/// The effect's length for the speed setting: fast, normal, slow.
pub fn effect_seconds(speed: i32) -> f32 {
    match speed {
        0 => 0.25,
        2 => 0.7,
        _ => 0.4,
    }
}

/// Eased at both ends.
pub(super) fn ease(t: f32) -> f32 {
    let t = t.clamp(0., 1.);
    if t < 0.5 {
        4. * t * t * t
    } else {
        1. - (-2. * t + 2.).powi(3) / 2.
    }
}

pub struct Switch {
    still: Rc<Still>,
    effect: Effect,
    seconds: f32,
    /// +1 to a higher number, -1 to a lower one.
    direction: f32,
    /// Where the old picture was on the stage: left, top, width, height.
    from: (f32, f32, f32, f32),
    /// The stage's size then: another size puts the old picture somewhere it no longer is.
    stage: (f32, f32),
    covered_at: Instant,
    revealed_at: Option<Instant>,
    passing: Vec<Passing>,
}

/// Where the new picture is drawn while the effect runs: moved across, and scaled about its centre.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Moved {
    pub dx: f32,
    pub scale: f32,
}

impl Switch {
    /// How far the slide goes: a picture's width, and one more for each channel passed.
    fn slide_distance(&self) -> f32 {
        self.direction * self.from.2 * 1.02 * (self.passing.len() + 1) as f32
    }

    fn progress(&self) -> Option<f32> {
        self.revealed_at.map(|at| at.elapsed().as_secs_f32() / self.seconds.max(0.01))
    }

    /// The new picture's movement at this moment.
    pub fn moved(&self) -> Moved {
        let still = Moved { dx: 0., scale: 1. };
        let Some(t) = self.progress() else { return still };
        let e = ease(t);
        match self.effect {
            Effect::Slide => Moved { dx: self.slide_distance() * (1. - e), scale: 1. },
            Effect::Zoom => Moved { dx: 0., scale: 0.9 + 0.1 * e },
            _ => still,
        }
    }
}

impl AlptraApp {
    /// The change to `next` begins with a picture on the stage: its last frame is copied for the effect.
    pub(super) fn begin_transition(&mut self, next: &Row) {
        let settings = &self.tv.settings;
        let same = self.tv.current.as_ref().is_some_and(|c| c.key == next.key);
        if settings.blank_on_switch || self.multiview.on || same {
            self.tv.switch = None;
            return;
        }
        let radio = self.tv.current.as_ref().is_some_and(|r| r.is_radio()) || next.is_radio();
        // A change made while the last one still waits: what is up stays up, and waits for this one.
        if let Some(switch) = self.tv.switch.as_mut().filter(|s| s.revealed_at.is_none()) {
            if !radio {
                switch.covered_at = Instant::now();
                return;
            }
        }
        self.tv.switch = None;
        if radio || !self.tv.picture_ready || super::copyright::on() {
            return;
        }
        let (Some(playing), Some(from), Some(stage)) = (&self.tv.player, self.tv.picture_box, self.tv.stage_size) else {
            return;
        };
        let Some(info) = playing.player.surface() else { return };
        let started = Instant::now();
        let still = match capture::still(&info) {
            Ok(still) => still,
            Err(e) => {
                log::info!("channel transition: no last frame: {e:#}");
                return;
            }
        };
        log::debug!("channel transition: last frame copied in {} ms", started.elapsed().as_millis());
        let direction = match &self.tv.current {
            Some(now) if next.number < now.number => -1.,
            _ => 1.,
        };
        let effect = Effect::from_setting(settings.channel_transition);
        let seconds = effect_seconds(settings.channel_transition_speed);
        let mut passing = Vec::new();
        if effect == Effect::Slide {
            let place = |key: &str| self.tv.visible.iter().position(|row| row.key == key);
            let current = self.tv.current.as_ref().and_then(|c| place(&c.key));
            if let (Some(start), Some(end)) = (current, place(&next.key)) {
                for index in passing_between(start, end) {
                    let row = self.tv.visible[index].clone();
                    let url = row.iptv.as_ref().or(row.backup.as_ref()).map(|c| c.logo_url.clone()).filter(|u| !u.is_empty());
                    let logo = self.tv.logos.get(&row.key, &row.name, url.as_deref());
                    passing.push(Passing { number: row.number, name: row.name.clone(), logo, initials: row.initials() });
                }
            }
        }
        self.tv.switch = Some(Switch {
            still: Rc::new(still),
            effect,
            seconds,
            direction,
            from,
            stage,
            covered_at: Instant::now(),
            revealed_at: None,
            passing,
        });
    }

    /// The next channel's picture is up: the effect starts.
    pub(super) fn reveal_transition(&mut self) {
        if let Some(switch) = self.tv.switch.as_mut() {
            if switch.effect == Effect::Cut {
                self.tv.switch = None;
            } else if switch.revealed_at.is_none() {
                switch.revealed_at = Some(Instant::now());
            }
        }
    }

    pub(super) fn end_channel_transition(&mut self) {
        self.tv.switch = None;
    }

    /// The old frame is up and the next picture not yet: nothing else is drawn under it.
    pub(super) fn transition_covers(&self) -> bool {
        self.tv.switch.as_ref().is_some_and(|s| s.revealed_at.is_none())
    }

    /// The new picture's movement for the effect on now.
    pub(super) fn transition_moved(&self) -> Option<Moved> {
        self.tv.switch.as_ref().map(Switch::moved)
    }

    /// What the effect lays over the stage at this moment; it ends itself when done or waited out.
    pub(super) fn transition_layer(&mut self, corner: f32, (stage_w, stage_h): (f32, f32), window: &mut Window) -> Option<AnyElement> {
        // The picture came without the news of it, as a reopening of the same stream can.
        if self.tv.picture_ready && !self.tv.opening {
            self.reveal_transition();
        }
        let switch = self.tv.switch.as_ref()?;
        let resized = (switch.stage.0 - stage_w).abs() > 1. || (switch.stage.1 - stage_h).abs() > 1.;
        let finished = match switch.progress() {
            Some(t) => t >= 1.,
            None => switch.covered_at.elapsed() > LONGEST_WAIT,
        };
        let done = finished || resized || self.tv.paused;
        if done || self.multiview.on || self.tv.current.is_none() || self.vod_on_screen() {
            self.tv.switch = None;
            return None;
        }
        window.request_animation_frame();
        let switch = self.tv.switch.as_ref()?;
        let info = switch.still.info();
        let texture = SharedTexture { handle: info.handle, id: info.id, width: info.width, height: info.height };
        let (left, top, w, h) = switch.from;
        let progress = switch.progress();
        let e = progress.map_or(0., ease);
        // Only the part on the stage is drawn, so a frame moved past its edge keeps round corners there.
        let frame = |opacity: f32, l: f32, t: f32| {
            surface(texture)
                .size_full()
                .object_fit(ObjectFit::Fill)
                .surface_opacity(opacity)
                .rounded(px(corner))
                .visible_part(Bounds::new(point(px(-l), px(-t)), size(px(stage_w), px(stage_h))))
        };
        let placed = |l: f32, t: f32, w: f32, h: f32| div().absolute().left(px(l)).top(px(t)).w(px(w)).h(px(h));
        // Waiting, nothing is drawn under the old frame but this.
        let grounded = |l: f32, t: f32, w: f32, h: f32| placed(l, t, w, h).rounded(px(corner)).bg(super::glass::picture_ground());
        let layer = match (switch.effect, progress) {
            (Effect::Black, None) => {
                // Into the black over the first half, the old frame still under it.
                let dark = (switch.covered_at.elapsed().as_secs_f32() / (switch.seconds / 2.)).min(1.);
                grounded(left, top, w, h)
                    .child(frame(1., left, top))
                    .child(div().absolute().inset_0().rounded(px(corner)).bg(gpui::black().opacity(dark)))
            }
            (Effect::Black, Some(t)) => {
                // Out of the black over the second half, over the whole stage's picture.
                let light = (t * 2.).min(1.);
                div().absolute().inset_0().rounded(px(corner)).bg(gpui::black().opacity(1. - light))
            }
            (_, None) => grounded(left, top, w, h).child(frame(1., left, top)),
            (Effect::Crossfade | Effect::Cut, Some(_)) => placed(left, top, w, h).child(frame(1. - e, left, top)),
            (Effect::Slide, Some(_)) => {
                let dx = -switch.slide_distance() * e;
                let old = placed(left + dx, top, w, h).child(frame(1., left + dx, top));
                if switch.passing.is_empty() {
                    old
                } else {
                    // The channels between come between the two pictures, and the whole row goes by together.
                    let step = switch.direction * w * 1.02;
                    let cards = switch.passing.iter().enumerate().map(|(i, passing)| {
                        let at = left + dx + step * (i + 1) as f32;
                        passing_card(passing, w, h).absolute().left(px(at)).top(px(top)).rounded(px(corner)).into_any_element()
                    });
                    div().absolute().inset_0().overflow_hidden().child(old).children(cards.collect::<Vec<_>>())
                }
            }
            (Effect::Zoom, Some(_)) => {
                let scale = 1. + 0.12 * e;
                let (sw, sh) = (w * scale, h * scale);
                let (l, t) = (left - (sw - w) / 2., top - (sh - h) / 2.);
                placed(l, t, sw, sh).child(frame(1. - e, l, t))
            }
            (Effect::Wipe, Some(_)) => {
                // The old frame cut back by an edge crossing the way the change goes.
                let kept = w * (1. - e);
                let start = if switch.direction > 0. { 0. } else { w - kept };
                placed(left + start, top, kept, h)
                    .overflow_hidden()
                    .child(div().absolute().left(px(-start)).top_0().w(px(w)).h(px(h)).child(frame(1., left, top)))
            }
        };
        Some(layer.into_any_element())
    }
}

/// A passing channel as a card the size of the picture: its logo, number and name.
fn passing_card(passing: &Passing, w: f32, h: f32) -> gpui::Div {
    let white = gpui::white();
    let logo_h = h * 0.22;
    let logo: AnyElement = match &passing.logo {
        Some(image) => gpui::img(gpui::ImageSource::Image(image.clone()))
            .h(px(logo_h))
            .max_w(px(w * 0.5))
            .object_fit(ObjectFit::Contain)
            .into_any_element(),
        None => div()
            .text_size(px((h * 0.08).max(12.)))
            .font_weight(gpui::FontWeight::SEMIBOLD)
            .text_color(white.opacity(0.5))
            .child(passing.initials.clone())
            .into_any_element(),
    };
    div()
        .w(px(w))
        .h(px(h))
        .flex()
        .flex_col()
        .items_center()
        .justify_center()
        .gap(px(h * 0.03))
        .bg(gpui::linear_gradient(
            135.,
            gpui::linear_color_stop(gpui::rgb(0x1B202B), 0.),
            gpui::linear_color_stop(gpui::rgb(0x0B0D12), 1.),
        ))
        .child(logo)
        .when(passing.number > 0, |s| {
            s.child(
                div()
                    .text_size(px((h * 0.13).max(14.)))
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .text_color(white)
                    .child(passing.number.to_string()),
            )
        })
        .child(
            div()
                .max_w(px(w * 0.8))
                .overflow_hidden()
                .text_ellipsis()
                .whitespace_nowrap()
                .text_size(px((h * 0.05).max(11.)))
                .text_color(white.opacity(0.7))
                .child(passing.name.clone()),
        )
}

#[cfg(test)]
mod tests {
    #[test]
    fn passing_channels_are_spread_between() {
        assert!(super::passing_between(3, 4).is_empty());
        assert_eq!(super::passing_between(0, 4), vec![1, 2, 3]);
        assert_eq!(super::passing_between(10, 6), vec![9, 8, 7]);
        let far = super::passing_between(0, 100);
        assert_eq!(far.len(), 6);
        assert!(far.windows(2).all(|p| p[0] < p[1]) && far[0] > 0 && far[5] < 100);
    }

    use super::*;

    #[test]
    fn settings_map_to_effects() {
        assert_eq!(Effect::from_setting(0), Effect::Cut);
        assert_eq!(Effect::from_setting(1), Effect::Crossfade);
        assert_eq!(Effect::from_setting(5), Effect::Wipe);
        assert_eq!(effect_seconds(0), 0.25);
        assert_eq!(effect_seconds(1), 0.4);
        assert_eq!(effect_seconds(2), 0.7);
    }

    #[test]
    fn easing_runs_from_nought_to_one() {
        assert_eq!(ease(0.), 0.);
        assert_eq!(ease(1.), 1.);
        assert!((ease(0.5) - 0.5).abs() < 1e-6);
        assert!(ease(0.25) < 0.25 && ease(0.75) > 0.75);
    }
}
