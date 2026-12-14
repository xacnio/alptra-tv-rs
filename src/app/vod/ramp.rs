//! Film seek keys: each press moves 10 seconds and presses accumulate; when held, the jump grows faster the
//! longer it is held. The timeline previews the target, and a single seek is issued only on release.

use std::time::{Duration, Instant};

use gpui::Context;

use crate::app::tv;
use crate::app::AlptraApp;

/// A key event this soon after the last means the key is still held.
const HELD: Duration = Duration::from_millis(150);
/// After release for this long, the jump is made.
const COMMIT: Duration = Duration::from_millis(450);
const TICK: Duration = Duration::from_millis(30);
const STEP: f64 = 10.0;

#[derive(Default)]
pub struct Ramp {
    direction: i32,
    seconds: f64,
    from: f64,
    last_key: Option<Instant>,
    held_since: Option<Instant>,
    tick_at: Option<Instant>,
    serial: u64,
    ticking: bool,
}

/// Seek speed of a held key, in seconds per second, by how long it has been held.
pub fn held_speed(held_for: f64) -> f64 {
    if held_for < 1.5 {
        20.0
    } else if held_for < 4.0 {
        40.0
    } else {
        90.0
    }
}

impl Ramp {
    /// Target position within a film `length` long, clamping the jump to fit.
    fn target(&mut self, length: f64) -> f64 {
        let target = (self.from + f64::from(self.direction) * self.seconds).clamp(0.0, (length - 1.0).max(0.0));
        self.seconds = (target - self.from).abs();
        target
    }
}

impl AlptraApp {
    pub(super) fn vod_ramp_key(&mut self, direction: i32, _held: bool, cx: &mut Context<Self>) {
        let Some((position, _)) = self.seek_span() else { return };
        let now = Instant::now();
        if self.vod.ramp.direction != direction {
            if self.vod.ramp.direction != 0 {
                self.vod_ramp_commit(cx);
            }
            let ramp = &mut self.vod.ramp;
            ramp.direction = direction;
            ramp.seconds = 0.0;
            ramp.from = position;
            ramp.last_key = None;
        }
        let ramp = &mut self.vod.ramp;
        let held = ramp.last_key.is_some_and(|last| now - last < HELD);
        if !held {
            ramp.seconds += STEP;
            ramp.held_since = Some(now);
        }
        ramp.last_key = Some(now);
        if !ramp.ticking {
            ramp.ticking = true;
            ramp.tick_at = Some(now);
            ramp.serial += 1;
            let serial = ramp.serial;
            self.vod_ramp_tick(serial, cx);
        }
        self.vod_ramp_show();
        self.show_controls(None, cx);
    }

    fn vod_ramp_tick(&mut self, serial: u64, cx: &mut Context<Self>) {
        tv::after(cx, TICK, move |app, cx| {
            if app.vod.ramp.serial != serial || !app.vod.ramp.ticking {
                return;
            }
            if app.seek_span().is_none() {
                app.vod_ramp_cancel();
                cx.notify();
                return;
            }
            let now = Instant::now();
            let ramp = &mut app.vod.ramp;
            let elapsed = ramp.tick_at.map_or(0.0, |at| (now - at).as_secs_f64());
            ramp.tick_at = Some(now);
            let last = ramp.last_key.unwrap_or(now);
            if now - last < HELD {
                let held_for = ramp.held_since.map_or(0.0, |at| (now - at).as_secs_f64());
                ramp.seconds += held_speed(held_for) * elapsed;
                app.vod_ramp_show();
                cx.notify();
            } else if now - last >= COMMIT {
                app.vod_ramp_commit(cx);
                return;
            }
            app.vod_ramp_tick(serial, cx);
        });
    }

    /// Shows the jump target on the timeline.
    fn vod_ramp_show(&mut self) {
        let Some((_, length)) = self.seek_span() else { return };
        let target = self.vod.ramp.target(length);
        self.seek.dragging = Some(target);
    }

    fn vod_ramp_commit(&mut self, cx: &mut Context<Self>) {
        self.vod.ramp.ticking = false;
        if self.vod.ramp.direction == 0 {
            return;
        }
        self.seek.dragging = None;
        if let Some((_, length)) = self.seek_span() {
            let target = self.vod.ramp.target(length);
            self.seek_media_to(target, cx);
        }
        self.vod.ramp.direction = 0;
        cx.notify();
    }

    pub(super) fn vod_ramp_cancel(&mut self) {
        if self.vod.ramp.direction != 0 {
            self.seek.dragging = None;
        }
        self.vod.ramp.ticking = false;
        self.vod.ramp.direction = 0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn held_keys_go_faster() {
        assert_eq!(held_speed(0.5), 20.0);
        assert_eq!(held_speed(2.0), 40.0);
        assert_eq!(held_speed(10.0), 90.0);
    }

    #[test]
    fn jumps_stay_within_the_film() {
        let mut ramp = Ramp { direction: -1, seconds: 50.0, from: 30.0, ..Default::default() };
        assert_eq!(ramp.target(600.0), 0.0);
        assert_eq!(ramp.seconds, 30.0);
        let mut ramp = Ramp { direction: 1, seconds: 50.0, from: 580.0, ..Default::default() };
        assert_eq!(ramp.target(600.0), 599.0);
        assert_eq!(ramp.seconds, 19.0);
    }
}
