//! Live-edge delay of locally read internet channels, and the button that jumps to live. A press waits for
//! picture newer than the newest seen at the press, so bursty servers do not land on the same moment each time.

use std::time::{Duration, Instant};

use alptra_engine::iptv::live_ts::{LiveKeyframe, LiveTransportStream};
use gpui::{div, prelude::*, px, AnyElement, Context, FontWeight};

use super::glass;
use super::playback::Source;
use super::tv;
use super::ui;
use super::AlptraApp;
use crate::i18n::{f, t};
use crate::theme::Palette;

const TICK: Duration = Duration::from_millis(250);
/// Closer than this past the margin counts as live.
const AT_LIVE: f64 = 1.5;
/// With nothing newer by then, the edge there is will do.
const LONGEST_WAIT: Duration = Duration::from_secs(12);

#[derive(Default)]
pub struct LiveFollow {
    /// When the key frame the player's reader starts at is shown, in seconds.
    start: Option<f64>,
    behind: Option<f64>,
    /// The seconds the button shows, moved only by a whole second so it does not flicker.
    shown: Option<f64>,
    /// Pressed: the newest picture there was at the press, and when.
    waiting: Option<(f64, Instant)>,
    ticking: bool,
}

/// How far behind the newest audio the channel is played: what its bursts have been seen to need, and a little over.
fn margin(live: &LiveTransportStream) -> f64 {
    (live.arrival_jitter() + 0.4).clamp(1.0, 8.0)
}

impl LiveFollow {
    /// A new stream: nothing known of it yet, the ticking left as it is.
    pub fn forget(&mut self) {
        let ticking = self.ticking;
        *self = Self { ticking, ..Default::default() };
    }
}

impl AlptraApp {
    /// A reader from `start` on was given to the player.
    pub(super) fn live_reader_opened(&mut self, start: f64, cx: &mut Context<Self>) {
        let follow = &mut self.tv.live_follow;
        follow.start = Some(start);
        follow.behind = None;
        follow.shown = None;
        follow.waiting = None;
        if !follow.ticking {
            follow.ticking = true;
            self.live_tick(cx);
        }
    }

    fn live_tick(&mut self, cx: &mut Context<Self>) {
        tv::after(cx, TICK, |app, cx| {
            let Some(live) = app.tv.live.clone().filter(|_| app.tv.current_is_iptv() && !app.catchup_on()) else {
                app.tv.live_follow = Default::default();
                cx.notify();
                return;
            };
            let before = (app.tv.live_follow.shown, app.tv.live_follow.waiting.is_some(), app.live_behind_enough(&live));
            app.follow_live(&live, cx);
            if before != (app.tv.live_follow.shown, app.tv.live_follow.waiting.is_some(), app.live_behind_enough(&live)) {
                cx.notify();
            }
            app.live_tick(cx);
        });
    }

    fn follow_live(&mut self, live: &LiveTransportStream, cx: &mut Context<Self>) {
        if let Some((after, since)) = self.tv.live_follow.waiting {
            if let Some(fresh) = live.first_keyframe_after(after, 0.2) {
                log::info!("iptv live: new picture after {} ms of waiting", since.elapsed().as_millis());
                self.go_live_at(live, fresh, cx);
                return;
            }
            if since.elapsed() > LONGEST_WAIT {
                log::info!("iptv live: no new key frame in 12 s; going to the edge there is");
                match live.find_edge(margin(live)) {
                    Some(edge) => self.go_live_at(live, edge.keyframe, cx),
                    None => self.tv.live_follow.waiting = None,
                }
                return;
            }
        }
        let Some(start) = self.tv.live_follow.start else { return };
        let Some(position) = self.tv.player.as_ref().and_then(|p| p.player.position()) else { return };
        let live_pts = live.estimated_live_pts(None);
        if !live_pts.is_finite() {
            return;
        }
        let behind = live_pts - (start + position);
        let follow = &mut self.tv.live_follow;
        follow.behind = Some(behind);
        if follow.shown.is_none_or(|shown| (behind - shown).abs() >= 1.) {
            follow.shown = Some(behind.round().max(1.));
        }
    }

    fn live_behind_enough(&self, live: &LiveTransportStream) -> bool {
        self.tv.paused || self.tv.live_follow.behind.is_some_and(|behind| behind - margin(live) >= AT_LIVE)
    }

    /// The button: waits for new picture, or stops waiting when pressed again.
    pub(super) fn jump_to_live(&mut self, cx: &mut Context<Self>) {
        let Some(live) = self.tv.live.clone() else { return };
        let follow = &mut self.tv.live_follow;
        if follow.waiting.take().is_some() {
            log::info!("iptv live: waiting for new picture given up");
        } else {
            let newest = live.newest_video();
            if newest.is_nan() {
                return;
            }
            log::info!("iptv live: waiting for picture newer than {newest:.2}");
            follow.waiting = Some((newest, Instant::now()));
        }
        self.show_controls(None, cx);
        cx.notify();
    }

    fn go_live_at(&mut self, live: &LiveTransportStream, keyframe: LiveKeyframe, cx: &mut Context<Self>) {
        let Some(channel) = self.tv.current_internet().cloned() else { return };
        let generation = self.tv.next_generation();
        self.tv.paused = false;
        let reader = live.open_reader(keyframe);
        let start = reader.start_pts();
        let options = self.player_options(Some(&channel), true);
        self.start_player(Source::Reader(Box::new(reader)), options, generation, cx);
        self.live_reader_opened(start, cx);
        cx.notify();
    }

    /// Beside the transport while an internet channel read here is behind live, or the button waits.
    pub(super) fn iptv_live_button(&self, palette: &Palette, cx: &mut Context<Self>) -> Option<AnyElement> {
        let live = self.tv.live.as_ref().filter(|_| self.tv.current_is_iptv() && !self.catchup_on())?;
        let follow = &self.tv.live_follow;
        let waiting = follow.waiting.is_some();
        if !waiting && !self.live_behind_enough(live) {
            return None;
        }
        let (text, tip) = if waiting {
            (t("Waiting for live...").to_owned(), t("Goes live the moment new picture arrives; press again to stop waiting").to_owned())
        } else if let Some(shown) = follow.shown {
            let seconds = format!("{shown:.0}");
            (f("Jump to live · {0:0} s", &[&seconds]), f("{0:0} s behind live", &[&seconds]))
        } else {
            (t("Jump to live").to_owned(), t("Jump to live").to_owned())
        };
        let colour = if waiting { palette.text_tertiary } else { ui::live(palette) };
        let weak = cx.entity().downgrade();
        let chip = div()
                .id("iptv-live")
                .flex_none()
                .h(px(28.))
                .px(px(9.))
                .mx(px(2.))
                .flex()
                .items_center()
                .gap(px(7.))
                .rounded(px(ui::RADIUS_CHIP))
                .bg(colour.opacity(0.16))
                .border_1()
                .border_color(colour.opacity(0.45))
                .cursor_pointer()
                .hover(move |s| s.bg(colour.opacity(0.26)))
                .tooltip(ui::tip(tip, *palette))
                .on_click(move |_, _, cx| {
                    let _ = weak.update(cx, |app, cx| app.jump_to_live(cx));
                })
                .child(div().size(px(7.)).flex_none().rounded_full().bg(colour).shadow(glass::glow(colour.opacity(0.7), 6.)))
                .child(
                    ui::tabular(div())
                        .text_size(px(12.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .whitespace_nowrap()
                        .text_color(palette.text)
                        .child(text),
                );
        // Ringed after its own border, which would hide the ring.
        Some(crate::app::dock_focus::walkable(&self.tv.dock_cursor, "iptv-live", chip, palette).into_any_element())
    }
}
