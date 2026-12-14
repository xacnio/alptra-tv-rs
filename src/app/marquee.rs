//! A single non-wrapping line that, when too wide, periodically slides to its end and back.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;
use std::time::{Duration, Instant};

use gpui::{canvas, div, prelude::*, px, App, Div, SharedString};

/// At the start before a slide, so the beginning is read first.
const BEFORE: f32 = 3.0;
/// At the end, for the rest to be read.
const AT_END: f32 = 2.5;
const BACK: f32 = 0.7;
/// Still at the start between one slide and the next.
const BETWEEN: f32 = 20.0;
/// Pixels a second; a short overflow still takes a moment.
const SPEED: f32 = 35.0;
const SHORTEST_SLIDE: f32 = 1.5;
/// How often the line is drawn again while it moves.
const FRAME: Duration = Duration::from_millis(33);

struct Line {
    text: SharedString,
    since: Instant,
    room: Rc<Cell<f32>>,
    width: Rc<Cell<f32>>,
}

thread_local! {
    static LINES: RefCell<HashMap<&'static str, Line>> = RefCell::new(HashMap::new());
    /// When the windows are next drawn again for a line that moves; one wake at a time.
    static WAKE: Cell<Option<Instant>> = const { Cell::new(None) };
}

/// Eased in and out.
fn sine(t: f32) -> f32 {
    -(std::f32::consts::PI * t.clamp(0., 1.)).cos() / 2. + 0.5
}

/// How far the line is moved `elapsed` seconds into its cycle, and how long until it moves again.
fn shift(overflow: f32, elapsed: f32) -> (f32, Option<f32>) {
    if overflow < 1. {
        return (0., None);
    }
    let slide = SHORTEST_SLIDE.max(overflow / SPEED);
    let cycle = BEFORE + slide + AT_END + BACK + BETWEEN;
    let t = elapsed % cycle;
    if t < BEFORE {
        (0., Some(BEFORE - t))
    } else if t < BEFORE + slide {
        (overflow * sine((t - BEFORE) / slide), Some(0.))
    } else if t < BEFORE + slide + AT_END {
        (overflow, Some(BEFORE + slide + AT_END - t))
    } else if t < BEFORE + slide + AT_END + BACK {
        (overflow * (1. - sine((t - BEFORE - slide - AT_END) / BACK)), Some(0.))
    } else {
        (0., Some(cycle - t))
    }
}

/// Draws the windows again in `seconds`, unless an earlier wake is already asked for.
fn wake_in(seconds: f32, cx: &mut App) {
    let at = Instant::now() + Duration::from_secs_f32(seconds).max(FRAME);
    if WAKE.get().is_some_and(|planned| planned <= at && planned > Instant::now()) {
        return;
    }
    WAKE.set(Some(at));
    cx.spawn(async move |cx| {
        cx.background_executor().timer(at.saturating_duration_since(Instant::now())).await;
        if WAKE.get() == Some(at) {
            WAKE.set(None);
        }
        let _ = cx.update(|cx| cx.refresh_windows());
    })
    .detach();
}

/// The line `text` in a place named `id`, sliding when it does not fit. Style its text on the returned div.
pub fn marquee(id: &'static str, text: impl Into<SharedString>, cx: &mut App) -> Div {
    let text = text.into();
    let (room, width, elapsed) = LINES.with(|lines| {
        let mut lines = lines.borrow_mut();
        let line = lines.entry(id).or_insert_with(|| Line {
            text: text.clone(),
            since: Instant::now(),
            room: Rc::default(),
            width: Rc::default(),
        });
        if line.text != text {
            line.text = text.clone();
            line.since = Instant::now();
        }
        (line.room.clone(), line.width.clone(), line.since.elapsed().as_secs_f32())
    });
    let overflow = (width.get() - room.get()).max(0.).ceil();
    let (offset, next) = shift(overflow, elapsed);
    // While it slides, every frame the screen shows; a timer's ticks come unevenly and the line stutters.
    let sliding = next == Some(0.);
    if sliding {
        // In case the line is not drawn again, as when it is scrolled away mid-slide.
        wake_in(0.5, cx);
    } else if let Some(next) = next {
        wake_in(next, cx);
    } else if room.get() == 0. {
        // Not measured yet: look again once it is laid out.
        wake_in(0.1, cx);
    }
    let measured_room = room.clone();
    let measured_width = width.clone();
    div()
        .relative()
        .min_w_0()
        .w_full()
        .overflow_hidden()
        .whitespace_nowrap()
        .child(
            canvas(
                move |bounds, window, _| {
                    measured_room.set(f32::from(bounds.size.width));
                    if sliding {
                        window.request_animation_frame();
                    }
                },
                |_, _, _, _| {},
            )
            .absolute()
            .size_full(),
        )
        // In the flow for the line's height, unseen; the moving copy is drawn over it.
        .child(div().opacity(0.).child(text.clone()))
        .child(
            div()
                .absolute()
                .top_0()
                .left(px(-offset))
                .flex_none()
                .whitespace_nowrap()
                .child(text)
                .child(canvas(move |bounds, _, _| measured_width.set(f32::from(bounds.size.width)), |_, _, _, _| {}).absolute().size_full()),
        )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_line_that_fits_stays() {
        assert_eq!(shift(0., 5.), (0., None));
    }

    #[test]
    fn a_long_line_waits_slides_and_comes_back() {
        assert_eq!(shift(70., 1.).0, 0.);
        let slide = SHORTEST_SLIDE.max(70. / SPEED);
        assert_eq!(shift(70., BEFORE + slide + 1.).0, 70.);
        assert_eq!(shift(70., BEFORE + slide + AT_END + BACK + 1.).0, 0.);
        let (middle, _) = shift(70., BEFORE + slide / 2.);
        assert!(middle > 10. && middle < 60.);
    }
}
