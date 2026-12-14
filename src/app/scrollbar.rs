//! A thin scroll bar drawn from a scroll handle. It reads the handle after the scrolled element lays out, so it
//! must come after that element in the tree. It always keeps its room, so the content beside it never moves.

use std::{cell::RefCell, ops::Range, rc::Rc};

use gpui::{
    fill, point, px, size, Along, App, Axis, Bounds, DispatchPhase, Element, ElementId, GlobalElementId, Hitbox, HitboxBehavior,
    Hsla, InspectorElementId, IntoElement, LayoutId, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent,
    Pixels, ScrollHandle, Style, StyleRefinement, Styled, UniformListScrollHandle, Window,
};
use gpui::{div, prelude::*, AnyElement, Div, Stateful};

use super::glass;
use crate::theme::Palette;

/// The bar's width, kept free beside the content.
pub const SCROLLBAR_W: f32 = 10.;
const THIN: f32 = 4.;
const WIDE: f32 = 8.;
const INSET: f32 = 2.;
const MIN_THUMB: f32 = 24.;

#[derive(Default)]
struct BarState {
    hovered: bool,
    /// While dragging: where in the thumb it was grabbed.
    grab: Option<Pixels>,
}

pub struct Scrollbar {
    id: ElementId,
    axis: Axis,
    handle: ScrollHandle,
    style: StyleRefinement,
    track: Hsla,
    thumb: Hsla,
    thumb_hot: Hsla,
}

/// A vertical bar for an element that tracks `handle`.
pub fn scrollbar(id: impl Into<ElementId>, handle: &ScrollHandle, palette: &Palette) -> Scrollbar {
    let mut style = StyleRefinement::default();
    style.size.width = Some(px(SCROLLBAR_W).into());
    style.flex_shrink = Some(0.);
    Scrollbar {
        id: id.into(),
        axis: Axis::Vertical,
        handle: handle.clone(),
        style,
        track: glass::hairline(palette).opacity(0.5),
        thumb: palette.text_tertiary,
        thumb_hot: palette.sky,
    }
}

/// A horizontal bar for a row that scrolls sideways, as tall as a vertical one is wide.
pub fn horizontal_scrollbar(id: impl Into<ElementId>, handle: &ScrollHandle, palette: &Palette) -> Scrollbar {
    let mut bar = scrollbar(id, handle, palette);
    bar.axis = Axis::Horizontal;
    bar.style.size.width = None;
    bar.style.size.height = Some(px(SCROLLBAR_W).into());
    bar
}

/// A vertical bar for a uniform list.
pub fn list_scrollbar(id: impl Into<ElementId>, handle: &UniformListScrollHandle, palette: &Palette) -> Scrollbar {
    let base = handle.0.borrow().base_handle.clone();
    scrollbar(id, &base, palette)
}

/// A scrolled element and its bar side by side. The caller sizes the row; `content` should grow to fill it
/// (`flex_1`, `min_w_0`) and scroll with the bar's handle.
pub fn scroll_row(content: impl IntoElement, bar: Scrollbar) -> Div {
    div().flex().flex_row().min_w_0().min_h_0().child(content).child(bar)
}

/// A vertically scrolling column tracked by `handle`, to go into [`scroll_row`].
pub fn scroll_column(id: impl Into<ElementId>, handle: &ScrollHandle) -> Stateful<Div> {
    div().id(id).flex().flex_col().flex_1().min_w_0().min_h_0().overflow_y_scroll().track_scroll(handle)
}

/// Rows of a run of equal rows worth building: those within a screen of the view (the first `fallback` before
/// any layout). `start` is the run's unscrolled top as last laid out; `pitch` a row plus the gap after it.
pub fn rows_in_view(handle: &ScrollHandle, start: Option<Pixels>, count: usize, pitch: f32, fallback: usize) -> Range<usize> {
    let view = handle.bounds();
    let height = f32::from(view.size.height);
    let Some(start) = start.filter(|_| height > 0. && pitch > 0.) else { return 0..count.min(fallback) };
    // The view's top in the run's own terms.
    let top = f32::from(view.top()) - f32::from(handle.offset().y) - f32::from(start);
    let first = (((top - height) / pitch).floor().max(0.) as usize).min(count);
    let last = (((top + 2. * height) / pitch).ceil().max(0.) as usize).clamp(first, count);
    first..last
}

/// A run of equal rows with only `shown` built; empty blocks of the same height stand in before and after, so
/// the column lays out and scrolls as with every row. The column puts `gap` between its children.
pub fn rows_with_room(
    shown: Range<usize>,
    count: usize,
    row: f32,
    gap: f32,
    mut build: impl FnMut(usize) -> AnyElement,
) -> Vec<AnyElement> {
    let room = |rows: usize| div().flex_none().h(px(rows as f32 * (row + gap) - gap)).into_any_element();
    let mut children = Vec::with_capacity(shown.len() + 2);
    if shown.start > 0 {
        children.push(room(shown.start));
    }
    let end = shown.end;
    children.extend(shown.map(&mut build));
    if end < count {
        children.push(room(count - end));
    }
    children
}

/// Where the rows of a long list somewhere inside a scrolled page were last laid out (unscrolled top and
/// height), so rows well out of view can stand as empty blocks of their height.
#[derive(Clone, Default)]
pub struct RowPlaces(Rc<RefCell<Vec<(f32, f32)>>>);

impl RowPlaces {
    /// Row `index`'s last height when it lies more than a screen out of `page`'s view; None when near or not
    /// laid out yet.
    pub fn far(&self, page: &ScrollHandle, index: usize) -> Option<Pixels> {
        let &(top, height) = self.0.borrow().get(index)?;
        let view = page.bounds();
        let screen = f32::from(view.size.height);
        if screen <= 0. {
            return None;
        }
        let top = top + f32::from(page.offset().y);
        (top > f32::from(view.bottom()) + screen || top + height < f32::from(view.top()) - screen).then_some(px(height))
    }

    /// Takes down where the rows lie, for `on_children_prepainted` on the element whose children they are.
    pub fn recorder(&self, page: &ScrollHandle) -> impl Fn(Vec<Bounds<Pixels>>, &mut Window, &mut App) + 'static {
        let (places, page) = (self.0.clone(), page.clone());
        move |rows, _, _| {
            let shift = f32::from(page.offset().y);
            *places.borrow_mut() = rows.iter().map(|row| (f32::from(row.top()) - shift, f32::from(row.size.height))).collect();
        }
    }
}

/// A scroll handle kept for as long as `key` is drawn, for places with no state of their own to keep it in.
pub fn kept_scroll(key: impl Into<ElementId>, window: &mut Window, cx: &mut App) -> ScrollHandle {
    window.use_keyed_state(key, cx, |_, _| ScrollHandle::new()).read(cx).clone()
}

/// The thumb's start and length inside `track` along `axis`, and the handle's furthest offset; none when
/// nothing overflows.
fn thumb(axis: Axis, track: Bounds<Pixels>, handle: &ScrollHandle) -> Option<(Pixels, Pixels, Pixels)> {
    let max = handle.max_offset().along(axis);
    let length = track.size.along(axis);
    if max <= px(0.5) || length <= px(MIN_THUMB) {
        return None;
    }
    let viewport = handle.bounds().size.along(axis).max(px(1.));
    let thumb = (length * (viewport / (viewport + max))).max(px(MIN_THUMB)).min(length);
    let share = (-handle.offset().along(axis) / max).clamp(0., 1.);
    Some((track.origin.along(axis) + (length - thumb) * share, thumb, max))
}

fn scroll_to_thumb_start(axis: Axis, handle: &ScrollHandle, track: Bounds<Pixels>, thumb_len: Pixels, max: Pixels, start: Pixels) {
    let room = (track.size.along(axis) - thumb_len).max(px(1.));
    let share = ((start - track.origin.along(axis)) / room).clamp(0., 1.);
    handle.set_offset(handle.offset().apply_along(axis, |_| -(max * share)));
}

pub struct Prepainted {
    hitbox: Hitbox,
    state: Rc<RefCell<BarState>>,
    track: Bounds<Pixels>,
}

impl IntoElement for Scrollbar {
    type Element = Self;

    fn into_element(self) -> Self {
        self
    }
}

impl Styled for Scrollbar {
    fn style(&mut self) -> &mut StyleRefinement {
        &mut self.style
    }
}

impl Element for Scrollbar {
    type RequestLayoutState = ();
    type PrepaintState = Option<Prepainted>;

    fn id(&self) -> Option<ElementId> {
        Some(self.id.clone())
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, ()) {
        let mut style = Style::default();
        style.refine(&self.style);
        (window.request_layout(style, [], cx), ())
    }

    fn prepaint(
        &mut self,
        id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _request_layout: &mut (),
        window: &mut Window,
        _cx: &mut App,
    ) -> Option<Prepainted> {
        let state = window.with_element_state(id?, |state: Option<Rc<RefCell<BarState>>>, _| {
            let state = state.unwrap_or_default();
            (state.clone(), state)
        });
        let track = match self.axis {
            Axis::Vertical => Bounds::new(
                point(bounds.left(), bounds.top() + px(INSET)),
                size(bounds.size.width, (bounds.size.height - px(INSET * 2.)).max(px(0.))),
            ),
            Axis::Horizontal => Bounds::new(
                point(bounds.left() + px(INSET), bounds.top()),
                size((bounds.size.width - px(INSET * 2.)).max(px(0.)), bounds.size.height),
            ),
        };
        if thumb(self.axis, track, &self.handle).is_none() {
            *state.borrow_mut() = BarState::default();
            return None;
        }
        let hitbox = window.insert_hitbox(bounds, HitboxBehavior::BlockMouseExceptScroll);
        Some(Prepainted { hitbox, state, track })
    }

    fn paint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        _bounds: Bounds<Pixels>,
        _request_layout: &mut (),
        prepaint: &mut Option<Prepainted>,
        window: &mut Window,
        _cx: &mut App,
    ) {
        let Some(Prepainted { hitbox, state, track }) = prepaint.take() else { return };
        let axis = self.axis;
        let Some((start, length, max)) = thumb(axis, track, &self.handle) else { return };
        let hot = {
            let mut s = state.borrow_mut();
            s.hovered = hitbox.is_hovered(window);
            s.hovered || s.grab.is_some()
        };
        // Across the bar: thin at rest, wider under the pointer, kept to the far edge.
        let across = px(if hot { WIDE } else { THIN });
        let (column, thumb_bounds) = match axis {
            Axis::Vertical => {
                let left = track.right() - px(INSET) - across + (px(WIDE) - across) / 2.;
                (
                    Bounds::new(point(left, track.top()), size(across, track.size.height)),
                    Bounds::new(point(left, start), size(across, length)),
                )
            }
            Axis::Horizontal => {
                let top = track.bottom() - px(INSET) - across + (px(WIDE) - across) / 2.;
                (
                    Bounds::new(point(track.left(), top), size(track.size.width, across)),
                    Bounds::new(point(start, top), size(length, across)),
                )
            }
        };
        window.paint_quad(fill(column, self.track).corner_radii(across / 2.));
        window.paint_quad(fill(thumb_bounds, if hot { self.thumb_hot } else { self.thumb }).corner_radii(across / 2.));

        let handle = self.handle.clone();
        window.on_mouse_event({
            let state = state.clone();
            let hitbox = hitbox.clone();
            move |event: &MouseDownEvent, phase, window, cx| {
                if phase != DispatchPhase::Bubble || event.button != MouseButton::Left || !hitbox.is_hovered(window) {
                    return;
                }
                let at = event.position.along(axis);
                let grab = if at >= start && at <= start + length {
                    at - start
                } else {
                    // A click on the track brings the thumb's middle there, and holds it for a drag.
                    scroll_to_thumb_start(axis, &handle, track, length, max, at - length / 2.);
                    length / 2.
                };
                state.borrow_mut().grab = Some(grab);
                cx.stop_propagation();
                window.refresh();
            }
        });
        let handle = self.handle.clone();
        window.on_mouse_event({
            let state = state.clone();
            move |event: &MouseMoveEvent, phase, window, _cx| {
                if phase != DispatchPhase::Bubble {
                    return;
                }
                let mut s = state.borrow_mut();
                if let Some(grab) = s.grab {
                    if event.pressed_button == Some(MouseButton::Left) {
                        scroll_to_thumb_start(axis, &handle, track, length, max, event.position.along(axis) - grab);
                    } else {
                        s.grab = None;
                    }
                    window.refresh();
                } else if hitbox.is_hovered(window) != s.hovered {
                    window.refresh();
                }
            }
        });
        window.on_mouse_event(move |_: &MouseUpEvent, phase, window, _cx| {
            if phase == DispatchPhase::Bubble && state.borrow_mut().grab.take().is_some() {
                window.refresh();
            }
        });
    }
}
