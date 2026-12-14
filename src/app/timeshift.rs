//! Pausing live satellite TV and going back over its last minutes: the receiver's stream goes into an in-memory
//! ring of small blocks the player reads, so the broadcast keeps being held while the picture is paused.

use std::cell::Cell;
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use alptra_engine::catalog::ChannelCatalog;
use alptra_engine::iptv::timeshift_buffer::TimeshiftBuffer;
use alptra_engine::iptv::timeshift_feed::TimeshiftFeed;
use gpui::{
    canvas, div, prelude::*, px, relative, AnyElement, Bounds, Context, FontWeight, MouseButton, MouseDownEvent,
    MouseMoveEvent, MouseUpEvent, Pixels,
};

use super::playback::{satellite_stream, Source};
use super::recordings::text::{timeshift_behind_at, timeshift_clock, timeshift_share, timeshift_target};
use super::glass;
use super::ui;
use super::AlptraApp;
use crate::i18n::{f, t};
use crate::theme::Palette;

/// How much memory is held by default, and the setting that says otherwise.
pub const DEFAULT_TIMESHIFT_MB: i32 = 128;
const TIMESHIFT_KEY: &str = "timeshift_mb";
/// How far one press of back or forward moves, as a receiver does it.
const STEP_SECONDS: i64 = 10;
/// Closer to the live edge than this is live.
const LIVE_MARGIN: Duration = Duration::from_secs(2);

/// What holds the broadcast once the old player has let the port go.
struct Held {
    buffer: TimeshiftBuffer,
    feed: TimeshiftFeed,
}

#[derive(Default)]
pub struct Timeshift {
    held: Arc<Mutex<Option<Held>>>,
    /// The picture's distance from live, not the reader's: the player reads ahead into its own buffer.
    behind: Duration,
    paused_at: Option<Instant>,
    /// Where the pointer holds the line while dragging, as a share of it.
    dragging: Option<f64>,
    hover: Option<f64>,
}

impl Timeshift {
    fn buffer(&self) -> Option<TimeshiftBuffer> {
        let held = self.held.lock().unwrap_or_else(|e| e.into_inner());
        held.as_ref().filter(|h| h.feed.running()).map(|h| h.buffer.clone())
    }

    /// Where the picture is relative to live: fixed while playing, growing with the clock while paused.
    fn playback_behind(&self, held: Duration) -> Duration {
        let mut behind = self.behind;
        if let Some(at) = self.paused_at {
            behind += at.elapsed();
        }
        behind.min(held)
    }
}

impl AlptraApp {
    /// The source a satellite channel plays from: the broadcast held in memory when the settings give it room,
    /// else the receiver's port. The feed takes the port once the old player has let it go.
    pub(super) fn satellite_source(&mut self) -> Source {
        self.stop_timeshift();
        let port = self.local_stream_port();
        let slot = self.timeshift.held.clone();
        Source::After(Box::new(move || {
            let megabytes = ChannelCatalog::open(None).map_or(DEFAULT_TIMESHIFT_MB, |c| c.setting_int(TIMESHIFT_KEY, DEFAULT_TIMESHIFT_MB));
            if megabytes <= 0 {
                log::info!("timeshift: disabled in playback settings");
                return Source::Url(satellite_stream(port));
            }
            let buffer = TimeshiftBuffer::new(megabytes as usize * 1024 * 1024);
            let log: alptra_engine::iptv::yt_dlp::LogFn = Arc::new(|line: &str| log::info!("{line}"));
            let mut feed = TimeshiftFeed::new(buffer.clone(), Some(log));
            feed.start(port);
            if !feed.running() {
                buffer.dispose();
                return Source::Url(satellite_stream(port));
            }
            let reader = buffer.reader();
            // A slot let go of meanwhile drops the feed with it, and the port is free again.
            *slot.lock().unwrap_or_else(|e| e.into_inner()) = Some(Held { buffer, feed });
            Source::Reader(Box::new(reader))
        }))
    }

    /// Lets the broadcast go: the reader waiting at the live edge ends at once, then the port is freed.
    pub(super) fn stop_timeshift(&mut self) {
        let old = std::mem::take(&mut self.timeshift);
        let held = old.held.lock().unwrap_or_else(|e| e.into_inner()).take();
        if let Some(held) = held {
            held.buffer.close();
            drop(held.feed);
            held.buffer.dispose();
        }
    }

    /// Whether the last few minutes are being held for the channel on screen.
    pub(super) fn timeshift_on(&self) -> bool {
        self.timeshift.buffer().is_some()
    }

    /// The broadcast held where it is; what goes out meanwhile is kept.
    pub(super) fn pause_into_timeshift(&mut self) {
        let Some(buffer) = self.timeshift.buffer() else { return };
        self.timeshift.behind = self.timeshift.playback_behind(buffer.held());
        self.timeshift.paused_at = Some(Instant::now());
        log::info!("timeshift: held; the broadcast goes on being kept");
    }

    /// Carries on from where it was held, behind the live edge by the length of the pause.
    pub(super) fn resume_from_timeshift(&mut self) -> bool {
        let Some(buffer) = self.timeshift.buffer() else { return false };
        let Some(playing) = &self.tv.player else { return false };
        self.timeshift.behind = self.timeshift.playback_behind(buffer.held());
        self.timeshift.paused_at = None;
        playing.player.resume();
        log::info!("timeshift: on again, {} behind the broadcast", timeshift_clock(self.timeshift.behind));
        true
    }

    /// Back (`seconds` > 0) or forward through what is held.
    pub(super) fn step_timeshift(&mut self, seconds: i64, cx: &mut Context<Self>) {
        let Some(buffer) = self.timeshift.buffer() else { return };
        let current = self.timeshift.playback_behind(buffer.held());
        let target = timeshift_target(current, seconds);
        self.reopen_timeshift(Some(target), cx);
    }

    /// Back to the broadcast as it is going out.
    pub(super) fn timeshift_go_live(&mut self, cx: &mut Context<Self>) {
        if self.catchup_on() {
            return self.catchup_go_live(cx);
        }
        self.reopen_timeshift(None, cx);
    }

    /// The player opened again at a distance behind the live edge (none: at it). It reads the memory from
    /// wherever it is put, and only a fresh opening starts it there.
    fn reopen_timeshift(&mut self, behind: Option<Duration>, cx: &mut Context<Self>) {
        let Some(buffer) = self.timeshift.buffer() else { return };
        if self.tv.player.is_none() {
            return;
        }
        let held = buffer.held();
        self.timeshift.behind = behind.map_or(Duration::ZERO, |b| b.min(held));
        self.timeshift.paused_at = None;
        self.timeshift.dragging = None;
        self.tv.paused = false;
        match behind {
            Some(_) => log::info!(
                "timeshift: {} behind the broadcast (of {} held)",
                timeshift_clock(self.timeshift.behind),
                timeshift_clock(held)
            ),
            None => log::info!("timeshift: back to the live broadcast"),
        }
        let options = self.player_options(None, false);
        let generation = self.tv.generation();
        let source = Source::After(Box::new(move || {
            match behind {
                Some(behind) => {
                    buffer.go_to(behind);
                }
                None => buffer.go_live(),
            }
            Source::Reader(Box::new(buffer.reader()))
        }));
        self.start_player(source, options, generation, cx);
        self.show_controls(None, cx);
    }

    /// The seek keys over live television: ten seconds back or on through what is held.
    pub(super) fn timeshift_seek_key(&mut self, direction: i32, cx: &mut Context<Self>) {
        if self.catchup_on() {
            return self.step_catchup(direction < 0, cx);
        }
        if self.timeshift_on() {
            self.step_timeshift(-(direction as i64) * STEP_SECONDS, cx);
        }
    }

    /// The distance from live and what is held, while the line is worth showing.
    pub(super) fn timeshift_span(&self) -> Option<(Duration, Duration)> {
        if self.vod_on_screen() || self.seek.owner.is_some() {
            return None;
        }
        let buffer = self.timeshift.buffer()?;
        let held = buffer.held();
        let behind = self.timeshift.playback_behind(held);
        (behind >= LIVE_MARGIN && held >= LIVE_MARGIN).then_some((behind, held))
    }

    /// Whether the held broadcast can go back and forward ten seconds; none while nothing is held.
    pub(super) fn timeshift_steps(&self) -> Option<(bool, bool)> {
        if self.seek.owner.is_none() && self.catchup_on() {
            return self.catchup_steps();
        }
        if self.vod_on_screen() || self.seek.owner.is_some() || self.tv.current_is_iptv() {
            return None;
        }
        let buffer = self.timeshift.buffer()?;
        let held = buffer.held();
        let behind = self.timeshift.playback_behind(held);
        let step = Duration::from_secs(STEP_SECONDS as u64);
        let at_live = behind < LIVE_MARGIN;
        Some((if at_live { held >= step } else { behind + step < held }, !at_live))
    }

    /// Ten seconds back and forward in the held broadcast.
    pub(super) fn step_timeshift_ten(&mut self, back: bool, cx: &mut Context<Self>) {
        if self.catchup_on() {
            return self.step_catchup(back, cx);
        }
        self.step_timeshift(if back { STEP_SECONDS } else { -STEP_SECONDS }, cx);
    }

    /// The way back to the live broadcast while behind it.
    pub(super) fn timeshift_buttons(&self, palette: &Palette, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let behind = if self.catchup_on() {
            self.catchup_behind()
        } else {
            if self.vod_on_screen() || self.seek.owner.is_some() {
                return Vec::new();
            }
            if self.tv.current_is_iptv() {
                return self.iptv_live_button(palette, cx).into_iter().collect();
            }
            let Some(buffer) = self.timeshift.buffer() else { return Vec::new() };
            self.timeshift.playback_behind(buffer.held())
        };
        let mut buttons = Vec::new();
        if behind >= LIVE_MARGIN {
            let weak = cx.entity().downgrade();
            let live = ui::live(palette);
            let chip = div()
                    .id("timeshift-live")
                    .flex_none()
                    .h(px(28.))
                    .px(px(9.))
                    .mx(px(2.))
                    .flex()
                    .items_center()
                    .gap(px(7.))
                    .rounded(px(ui::RADIUS_CHIP))
                    .bg(live.opacity(0.16))
                    .border_1()
                    .border_color(live.opacity(0.45))
                    .cursor_pointer()
                    .hover(move |s| s.bg(live.opacity(0.26)))
                    .tooltip(ui::tip(t("Back to the live broadcast"), *palette))
                    .on_click(move |_, _, cx| {
                        let _ = weak.update(cx, |app, cx| app.timeshift_go_live(cx));
                    })
                    .child(div().size(px(7.)).flex_none().rounded_full().bg(live).shadow(glass::glow(live.opacity(0.7), 6.)))
                    .child(
                        ui::tabular(div())
                            .text_size(px(12.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .whitespace_nowrap()
                            .text_color(palette.text)
                            .child(f("{0} behind", &[&timeshift_clock(behind)])),
                    );
            // Ringed after its own border, which would hide the ring.
            buttons.push(crate::app::dock_focus::walkable(&self.tv.dock_cursor, "timeshift-live", chip, palette).into_any_element());
        }
        buttons
    }

    /// The line of what is held, in place of the programme bar while the picture is behind the live edge.
    pub(super) fn timeshift_timeline(&mut self, palette: &Palette, cx: &mut Context<Self>) -> Option<AnyElement> {
        let (behind, held) = self.timeshift_span()?;
        let share = self.timeshift.dragging.unwrap_or_else(|| timeshift_share(behind, held)) as f32;
        let bounds: Rc<Cell<Option<Bounds<Pixels>>>> = Rc::new(Cell::new(None));
        let (down_bounds, move_bounds, paint_bounds) = (bounds.clone(), bounds.clone(), bounds);
        let share_at = |bounds: Option<Bounds<Pixels>>, x: Pixels| -> Option<f64> {
            let b = bounds?;
            let width = f32::from(b.size.width).max(1.);
            Some((f32::from(x - b.origin.x) / width).clamp(0., 1.) as f64)
        };
        let shown_behind = self.timeshift.dragging.map_or(behind, |s| timeshift_behind_at(s, held));
        let behind_text = |at: Duration| {
            if at < Duration::from_secs(1) {
                t("Live").to_owned()
            } else {
                f("{0} behind", &[&timeshift_clock(at)])
            }
        };
        let hover = self.timeshift.hover.map(|at| {
            div()
                .absolute()
                .bottom(px(16.))
                .left(relative(at as f32))
                .ml(px(-50.))
                .w(px(100.))
                .flex()
                .justify_center()
                .child(
                    ui::tabular(ui::floating_glass())
                        .px(px(8.))
                        .py(px(3.))
                        .rounded(px(ui::RADIUS_CHIP))
                        .text_size(px(11.))
                        .font_weight(FontWeight::MEDIUM)
                        .whitespace_nowrap()
                        .child(behind_text(timeshift_behind_at(at, held))),
                )
        });
        let track = div()
            .id("timeshift-timeline")
            .relative()
            .flex_1()
            .h(px(18.))
            .my(px(-7.))
            .flex()
            .items_center()
            .cursor_pointer()
            .child(canvas(move |b, _, _| paint_bounds.set(Some(b)), |_, _, _, _| {}).absolute().inset_0())
            .child(
                div()
                    .relative()
                    .w_full()
                    .h(px(4.))
                    .rounded_full()
                    .bg(palette.track_strong)
                    .overflow_hidden()
                    .child(
                        div()
                            .absolute()
                            .left_0()
                            .top_0()
                            .bottom_0()
                            .rounded_full()
                            .w(relative(share))
                            .bg(glass::angled(90., palette.accent, palette.sky)),
                    ),
            )
            .child(
                ui::knob(14., palette)
                    .absolute()
                    .top(px(2.))
                    .left(relative(share))
                    .ml(px(-7.))
                    .border_2()
                    .border_color(palette.sky)
                    .shadow(glass::sky_glow(palette)),
            )
            .children(hover)
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |app, event: &MouseDownEvent, _, cx| {
                    if let Some(at) = share_at(down_bounds.get(), event.position.x) {
                        app.timeshift.dragging = Some(at);
                        app.show_controls(None, cx);
                    }
                    cx.stop_propagation();
                }),
            )
            .on_mouse_move(cx.listener(move |app, event: &MouseMoveEvent, _, cx| {
                let at = share_at(move_bounds.get(), event.position.x);
                let inside = move_bounds.get().is_some_and(|b| b.contains(&event.position));
                if app.timeshift.dragging.is_some() && event.pressed_button == Some(MouseButton::Left) {
                    app.timeshift.dragging = at;
                } else if let Some(share) = app.timeshift.dragging.take() {
                    // Let go outside the window: the drag ends where it was.
                    app.seek_timeshift_line(share, cx);
                }
                app.timeshift.hover = at.filter(|_| inside);
                cx.notify();
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|app, _: &MouseUpEvent, _, cx| {
                    if let Some(share) = app.timeshift.dragging.take() {
                        app.seek_timeshift_line(share, cx);
                    }
                }),
            )
            .on_hover(cx.listener(|app, hovered: &bool, _, cx| {
                if !*hovered {
                    app.timeshift.hover = None;
                    cx.notify();
                }
            }));
        let time = if shown_behind < Duration::from_secs(1) {
            t("Live").to_owned()
        } else {
            format!("−{} · {} {} · {}", timeshift_clock(shown_behind), timeshift_clock(held), t("archive"), t("Live"))
        };
        let label = ui::tabular(div())
            .flex_none()
            .ml(px(10.))
            .my(px(-12.))
            .text_size(px(12.))
            .text_color(palette.text_secondary)
            .when(!self.tv.hold_panel, |s| s.child(time));
        Some(div().h(px(3.)).flex().items_center().child(track).child(label).into_any_element())
    }

    fn seek_timeshift_line(&mut self, share: f64, cx: &mut Context<Self>) {
        let Some(buffer) = self.timeshift.buffer() else { return };
        let target = timeshift_behind_at(share, buffer.held());
        if target < LIVE_MARGIN {
            self.timeshift_go_live(cx);
        } else {
            self.reopen_timeshift(Some(target), cx);
        }
    }
}
