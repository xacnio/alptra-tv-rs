//! Catch-up: playing a channel from its provider's archive, so back, forward and live reach back days.

use std::time::{Duration, Instant};

use alptra_engine::iptv::catchup;
use chrono::{DateTime, TimeDelta, Utc};
use gpui::Context;

use super::recordings::text::timeshift_clock;
use super::tv::Severity;
use super::AlptraApp;
use crate::i18n::f;

const STEP: Duration = Duration::from_secs(10);
/// Closer to the live edge than this is live.
const LIVE_MARGIN: Duration = Duration::from_secs(2);
/// A step that lands this close to now goes back to live.
const LIVE_SNAP: Duration = Duration::from_secs(5);
/// How long an archive is asked for when no programme says.
const DEFAULT_LENGTH: TimeDelta = TimeDelta::hours(4);

/// Where the archive is being watched from, or nothing at the live edge.
#[derive(Default)]
pub struct Catchup {
    behind: Duration,
    /// The player's position and the clock when the archive opened.
    played_at: Option<f64>,
    opened: Option<Instant>,
}

impl AlptraApp {
    /// Whether the channel on now has an archive to go back through.
    pub(super) fn catchup_on(&self) -> bool {
        !self.vod_on_screen() && self.tv.current_is_iptv() && self.tv.current_internet().is_some_and(catchup::has)
    }

    fn catchup_held(&self) -> Duration {
        self.tv
            .current_internet()
            .and_then(|channel| catchup::window(channel).to_std().ok())
            .unwrap_or_default()
    }

    /// How far the picture is behind live; constant while playing, growing while paused.
    pub(super) fn catchup_behind(&self) -> Duration {
        let state = &self.catchup;
        if state.behind.is_zero() {
            return Duration::ZERO;
        }
        let position = self.tv.player.as_ref().and_then(|p| p.player.position()).unwrap_or(0.);
        let played = (position - state.played_at.unwrap_or(position)).max(0.);
        let elapsed = state.opened.map_or(0., |at| at.elapsed().as_secs_f64());
        let seconds = (state.behind.as_secs_f64() + elapsed - played).max(0.);
        Duration::from_secs_f64(seconds).min(self.catchup_held())
    }

    /// Forgotten as a channel opens: it starts at its live edge.
    pub(super) fn forget_catchup(&mut self) {
        self.catchup = Catchup::default();
    }

    /// Whether the archive can go back and forward a step; none where the channel keeps no archive.
    pub(super) fn catchup_steps(&self) -> Option<(bool, bool)> {
        if !self.catchup_on() {
            return None;
        }
        let behind = self.catchup_behind();
        Some((behind + STEP <= self.catchup_held(), behind > LIVE_MARGIN))
    }

    /// Back (`back`) or forward a step through the archive; a step past the live edge goes back to live.
    pub(super) fn step_catchup(&mut self, back: bool, cx: &mut Context<Self>) {
        let Some(row) = self.tv.current.clone() else { return };
        let behind = self.catchup_behind();
        let wanted = if back { behind + STEP } else { behind.saturating_sub(STEP) };
        if wanted <= LIVE_SNAP {
            if !behind.is_zero() {
                self.catchup_go_live(cx);
            }
            return;
        }
        let held = self.catchup_held();
        if wanted > held {
            self.notify_user(f("{0} keeps {1} of this channel.", &[&row.name, &timeshift_clock(held)]), Severity::Informational, false, cx);
            return;
        }
        let start = Utc::now() - TimeDelta::from_std(wanted).unwrap_or_default();
        self.play_catchup(start, None, cx);
    }

    /// The current channel played out of the archive from `start`.
    pub(super) fn play_catchup(&mut self, start: DateTime<Utc>, length: Option<TimeDelta>, cx: &mut Context<Self>) {
        let Some(row) = self.tv.current.clone() else { return };
        let Some(channel) = self.tv.current_internet().cloned() else { return };
        let held = self.catchup_held();
        let behind = (Utc::now() - start).to_std().unwrap_or_default().min(held);
        let start = Utc::now() - TimeDelta::from_std(behind).unwrap_or_default();
        let Some(url) = catchup::address(&channel, start, length.unwrap_or(DEFAULT_LENGTH)) else {
            self.notify_user(f("{0} could not be opened", &[&row.name]), Severity::Warning, false, cx);
            return;
        };
        log::info!("catchup: {} from {} UTC, {} behind", row.name, start.format("%Y-%m-%d %H:%M"), timeshift_clock(behind));
        self.catchup = Catchup { behind, played_at: None, opened: None };
        self.tv.paused = false;
        self.play_recorded(url, &channel, cx);
        self.show_controls(None, cx);
    }

    /// The archive's clocks start once its picture is there.
    pub(super) fn catchup_picture_ready(&mut self) {
        if self.catchup.behind.is_zero() || self.catchup.opened.is_some() {
            return;
        }
        self.catchup.played_at = self.tv.player.as_ref().and_then(|p| p.player.position());
        self.catchup.opened = Some(Instant::now());
    }

    /// Carries on at the same distance from live after a pause.
    pub(super) fn resume_catchup(&mut self) -> bool {
        if self.catchup.behind.is_zero() {
            return false;
        }
        let Some(playing) = &self.tv.player else { return false };
        playing.player.resume();
        true
    }

    /// Back to the channel as it is going out.
    pub(super) fn catchup_go_live(&mut self, cx: &mut Context<Self>) {
        let Some(row) = self.tv.current.clone() else { return };
        self.forget_catchup();
        log::info!("catchup: back to the live broadcast");
        self.open_channel(row, "catchup", cx);
    }
}
