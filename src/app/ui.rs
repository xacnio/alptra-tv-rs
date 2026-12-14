//! The window's building blocks: buttons, tabs, switches, fields, panels, chips, badges, rings, sliders, menus,
//! dialogs and tool tips. Each takes the palette; the caller attaches handlers unless the signature takes one.

use std::sync::Arc;

use std::f32::consts::{FRAC_PI_2, TAU};

use gpui::{
    canvas, div, img, prelude::*, px, relative, AnyElement, AnyView, App, Bounds, ClickEvent, Context, Div,
    ElementId, FontFeatures, FontWeight, Hsla, Image, IntoElement, ObjectFit, Pixels, ScrollHandle,
    SharedString, Stateful, Window,
};

pub use super::icons::{icon, IconSource};
pub use super::scrollbar::{
    horizontal_scrollbar, kept_scroll, list_scrollbar, rows_in_view, rows_with_room, scroll_column, scroll_row, scrollbar, RowPlaces,
    SCROLLBAR_W,
};
use super::glass;
use crate::theme::{a, c, Palette, AMBER_400, AMBER_700, EMERALD_400, EMERALD_700, INK_50, RED_400, RED_600, SKY_300, WHITE};

/// Corner radii. Window buttons are square; primary round buttons are full.
pub const RADIUS_PANEL: f32 = 10.;
pub const RADIUS_CARD: f32 = 10.;
pub const RADIUS_CONTROL: f32 = 8.;
pub const RADIUS_ROW: f32 = 8.;
pub const RADIUS_MENU: f32 = 8.;
pub const RADIUS_CHIP: f32 = 6.;
pub const RADIUS_BADGE: f32 = 5.;
pub const RADIUS_DIALOG: f32 = 14.;

/// How faint a control is drawn while it cannot be used.
pub const DISABLED: f32 = 0.45;

/// A page's toolbar: its height and its title's size.
pub const TOOLBAR_H: f32 = 56.;
pub const PAGE_TITLE: f32 = 18.;
/// The title at the head of a docked side panel.
pub const PANEL_TITLE: f32 = 15.;
/// A docked side panel's width: the settings' list, the setup's steps, the films' categories.
pub const SIDE_PANEL_W: f32 = 256.;

/// Status colours: the signal, the receiver's dot, notices.
pub fn success(palette: &Palette) -> Hsla {
    if palette.dark { c(EMERALD_400) } else { c(EMERALD_700) }
}

pub fn caution(palette: &Palette) -> Hsla {
    if palette.dark { c(AMBER_400) } else { c(AMBER_700) }
}

pub fn critical(palette: &Palette) -> Hsla {
    if palette.dark { c(RED_400) } else { c(RED_600) }
}

/// A level's colour: green from 60, amber from 30, red below.
pub fn level(palette: &Palette, value: Option<f32>) -> Option<Hsla> {
    value.map(|v| if v >= 60.0 { success(palette) } else if v >= 30.0 { caution(palette) } else { critical(palette) })
}

/// Live and recording.
pub fn live(palette: &Palette) -> Hsla {
    palette.live
}

/// The ground of a logo's initials.
pub fn alt_fill(palette: &Palette) -> Hsla {
    if palette.dark { a(WHITE, 0.07) } else { palette.layer }
}

/// Figures in columns that do not jump: numbers, times, the clock.
pub fn tabular<E: Styled>(mut element: E) -> E {
    let features = FontFeatures(Arc::new(vec![("tnum".into(), 1)]));
    element.text_style().get_or_insert_with(Default::default).font_features = Some(features);
    element
}

/// A subtle fill for a control under the pointer.
pub fn subtle_hover(palette: &Palette) -> Hsla {
    palette.caption_hover
}

// ---------------------------------------------------------------- surfaces

/// A navy glass panel with a hairline edge and a soft depth: the dock, page columns.
pub fn panel(palette: &Palette) -> Div {
    div()
        .rounded(px(RADIUS_PANEL))
        .bg(glass::panel_fill(palette))
        .border_1()
        .border_color(glass::edge(palette))
        .shadow(glass::panel_depth(palette))
}

/// A column docked to the window's edge: the channel panel. Darker ground, a hairline on its right.
pub fn side_panel(palette: &Palette) -> Div {
    div().bg(glass::side_ground(palette)).border_r_1().border_color(glass::hairline(palette))
}

/// The welcome's card: blue into violet with rings in its corner; what is on it is white in both themes.
pub fn hero_card(palette: &Palette) -> Div {
    let white = gpui::white();
    let ring = |size: f32, right: f32, top: f32, alpha: f32| {
        div().absolute().right(px(right)).top(px(top)).size(px(size)).rounded_full().border_1().border_color(white.opacity(alpha))
    };
    div()
        .relative()
        .w_full()
        .overflow_hidden()
        .rounded(px(18.))
        .bg(glass::hero_fill(palette))
        .border_1()
        .border_color(white.opacity(0.14))
        .shadow(glass::glow(gpui::black().opacity(0.35), 30.))
        .child(ring(460., -110., -170., 0.12))
        .child(ring(320., -40., -100., 0.08))
}

/// Glass floating over the picture: the info card, the dock, notices. Navy in both themes.
pub fn floating_glass() -> Div {
    div().bg(glass::over_picture()).border_1().border_color(glass::picture_edge()).shadow_lg().text_color(c(INK_50))
}

/// A thin rule between rows.
pub fn separator(palette: &Palette) -> Div {
    div().h(px(1.)).flex_none().bg(palette.separator)
}

/// A short upright rule between groups of buttons.
pub fn vertical_rule(height: f32, palette: &Palette) -> Div {
    div().w(px(1.)).h(px(height)).flex_none().bg(glass::hairline(palette))
}

/// A small uppercase heading over a group: "CHANNELS", "AUDIO".
pub fn section_heading(text: &str, palette: &Palette) -> Div {
    div()
        .text_size(px(11.))
        .font_weight(FontWeight::BOLD)
        .text_color(palette.text_tertiary)
        .child(crate::i18n::upper(text))
}

/// A small sky label over a group of rows on a page: the settings' groups.
pub fn group_label(text: impl Into<SharedString>, palette: &Palette) -> Div {
    div().text_size(px(12.)).font_weight(FontWeight::BOLD).text_color(palette.sky).child(text.into())
}

// ---------------------------------------------------------------- buttons

/// A pill holding a row of round buttons or segments.
pub fn pill_group(palette: &Palette) -> Div {
    div()
        .flex()
        .flex_none()
        .items_center()
        .gap(px(2.))
        .p(px(2.))
        .rounded_full()
        .bg(glass::pane(palette))
        .border_1()
        .border_color(glass::edge(palette))
}

/// A round icon button: quiet at rest, a pane under the pointer, lit with an accent edge when active.
pub fn round_button(
    id: impl Into<ElementId>,
    name: impl IconSource,
    active: bool,
    box_size: f32,
    icon_size: f32,
    palette: &Palette,
) -> Stateful<Div> {
    let id = id.into();
    let group = SharedString::from(format!("{id:?}"));
    let hover_fill = glass::pane_hover(palette);
    let (rest, over) = (palette.text_secondary, palette.text);
    let mark = icon(name, icon_size);
    div()
        .id(id)
        .group(group.clone())
        .size(px(box_size))
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .rounded_full()
        .cursor_pointer()
        .when(active, |s| s.bg(glass::tint(palette)).border_1().border_color(glass::lit_edge(palette)))
        .when(!active, |s| s.hover(move |s| s.bg(hover_fill)))
        .child(if active {
            mark.text_color(palette.focus)
        } else {
            mark.text_color(rest).group_hover(group, move |s| s.text_color(over))
        })
}

/// A transparent icon button sized for bars and toolbars, corners of a control; a tool tip when given.
#[allow(clippy::too_many_arguments)]
pub fn icon_button(
    id: impl Into<ElementId>,
    name: impl IconSource,
    size: f32,
    width: f32,
    height: f32,
    tooltip: Option<String>,
    palette: &Palette,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Stateful<Div> {
    let hover = glass::pane_hover(palette);
    let pressed = palette.caption_pressed;
    let palette = *palette;
    div()
        .id(id)
        .flex_none()
        .when(width > 0., |s| s.w(px(width)))
        .h(px(height))
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(RADIUS_CONTROL.min(height / 2.)))
        .cursor_pointer()
        .hover(move |s| s.bg(hover))
        .active(move |s| s.bg(pressed))
        .on_click(on_click)
        .when_some(tooltip, |s, text| s.tooltip(tip(text, palette)))
        .child(icon(name, size))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ButtonKind {
    /// The accent gradient with a glow, white text: the one thing to do.
    Primary,
    /// A light fill with an edge.
    Secondary,
    /// No fill until hovered.
    Ghost,
    /// Red filled, for removing.
    Danger,
}

/// A text button, optionally with an icon before the label.
pub fn button(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    kind: ButtonKind,
    leading: Option<&'static str>,
    palette: &Palette,
) -> Stateful<Div> {
    let hover_fill = glass::pane_hover(palette);
    let accent_hover = glass::accent_fill_hover(palette);
    let danger_hover = c(RED_400);
    div()
        .id(id)
        .flex_none()
        .h(px(32.))
        .px(px(14.))
        .flex()
        .items_center()
        .justify_center()
        .gap(px(8.))
        .rounded(px(RADIUS_CONTROL))
        .text_size(px(13.))
        .font_weight(FontWeight::MEDIUM)
        .cursor_pointer()
        .map(|s| match kind {
            ButtonKind::Primary => s
                .bg(glass::accent_fill(palette))
                .shadow(glass::glow(palette.accent.opacity(0.35), 12.))
                .text_color(palette.on_accent)
                .font_weight(FontWeight::SEMIBOLD)
                .hover(move |s| s.bg(accent_hover)),
            ButtonKind::Secondary => s
                .bg(palette.layer)
                .border_1()
                .border_color(glass::edge(palette))
                .text_color(palette.text)
                .hover(move |s| s.bg(hover_fill)),
            ButtonKind::Ghost => s.text_color(palette.text_secondary).hover(move |s| s.bg(hover_fill)),
            ButtonKind::Danger => s.bg(palette.live).text_color(c(WHITE)).hover(move |s| s.bg(danger_hover)),
        })
        .when_some(leading, |s, name| s.child(icon(name, 14.)))
        .child(label.into())
}

pub fn primary_button(id: impl Into<ElementId>, label: impl Into<SharedString>, palette: &Palette) -> Stateful<Div> {
    button(id, label, ButtonKind::Primary, None, palette)
}

pub fn secondary_button(id: impl Into<ElementId>, label: impl Into<SharedString>, palette: &Palette) -> Stateful<Div> {
    button(id, label, ButtonKind::Secondary, None, palette)
}

/// A round button in the accent gradient with its glow: play and pause.
pub fn accent_round_button(id: impl Into<ElementId>, name: impl IconSource, size: f32, icon_size: f32, palette: &Palette) -> Stateful<Div> {
    let hover = glass::accent_fill_hover(palette);
    div()
        .id(id)
        .size(px(size))
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .rounded_full()
        .cursor_pointer()
        .bg(glass::accent_fill(palette))
        .shadow(glass::accent_glow(palette))
        .text_color(c(WHITE))
        .hover(move |s| s.bg(hover))
        .child(icon(name, icon_size))
}

/// A square button for a bar: the dock's controls. Dim at rest; a quiet fill and bright under the pointer,
/// a tint with a sky edge when on.
pub fn bar_button(id: impl Into<ElementId>, name: impl IconSource, icon_size: f32, on: bool, palette: &Palette) -> Stateful<Div> {
    let (hover, pressed, over) = (glass::pane_hover(palette), palette.caption_pressed, palette.text);
    div()
        .id(id)
        .size(px(34.))
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(RADIUS_CONTROL))
        .cursor_pointer()
        .text_color(if on { palette.focus } else { palette.text_secondary })
        .when(on, |s| s.bg(glass::tint(palette)))
        .hover(move |s| s.bg(hover).text_color(over))
        .active(move |s| s.bg(pressed))
        .child(icon(name, icon_size))
}

/// Where an element was last laid out, so a menu it opens hangs from it rather than from the pointer.
pub type Spot = std::rc::Rc<std::cell::Cell<Option<Bounds<Pixels>>>>;

/// Records the bounds of the element it is put in (which must be `relative`) into `spot`.
pub fn spot_probe(spot: &Spot) -> impl IntoElement {
    let spot = spot.clone();
    canvas(move |bounds, _, _| spot.set(Some(bounds)), |_, _, _, _| {}).absolute().top_0().left_0().size_full()
}

/// A tab of the title bar: an icon and a word; the active one bright with a glowing gradient line under it.
pub fn nav_tab(id: impl Into<ElementId>, name: impl IconSource, label: impl Into<SharedString>, active: bool, palette: &Palette) -> Stateful<Div> {
    let over = palette.text;
    div()
        .id(id)
        .relative()
        .h_full()
        .px(px(12.))
        .flex()
        .flex_none()
        .items_center()
        .gap(px(7.))
        .cursor_pointer()
        .text_size(px(13.))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(if active { palette.text } else { palette.text_secondary })
        .when(!active, |s| s.hover(move |s| s.text_color(over)))
        .child(icon(name, 15.))
        .child(div().whitespace_nowrap().child(label.into()))
        .when(active, |s| {
            s.child(
                div()
                    .absolute()
                    .bottom_0()
                    .left(relative(0.16))
                    .right(relative(0.16))
                    .h(px(3.))
                    .rounded_t(px(3.))
                    .bg(glass::angled(90., palette.accent, palette.violet))
                    .shadow(glass::glow(palette.accent.opacity(0.8), 10.)),
            )
        })
}

// ---------------------------------------------------------------- choices

/// The track of a pill segmented control; fill it with `segment`s.
pub fn segmented(palette: &Palette) -> Div {
    div()
        .flex()
        .items_center()
        .gap(px(2.))
        .p(px(3.))
        .rounded(px(RADIUS_CONTROL + 1.))
        .bg(palette.well)
        .border_1()
        .border_color(glass::hairline(palette))
}

/// One choice of a segmented control: a label, an icon, or both.
pub fn segment(
    id: impl Into<ElementId>,
    leading: Option<&'static str>,
    label: Option<SharedString>,
    active: bool,
    palette: &Palette,
) -> Stateful<Div> {
    let (rest, over) = (palette.text_secondary, palette.text);
    div()
        .id(id)
        .h(px(28.))
        .px(px(if label.is_some() { 12. } else { 8. }))
        .flex()
        .items_center()
        .justify_center()
        .gap(px(6.))
        .rounded(px(RADIUS_CHIP))
        .border_1()
        .text_size(px(12.))
        .font_weight(FontWeight::SEMIBOLD)
        .cursor_pointer()
        .when(active, |s| s.bg(glass::tint(palette)).border_color(glass::lit_edge(palette)).text_color(over))
        .when(!active, |s| s.border_color(gpui::transparent_black()).text_color(rest).hover(move |s| s.text_color(over)))
        .when_some(leading, |s, name| s.child(icon(name, 14.)))
        .when_some(label, |s, label| s.child(div().truncate().child(label)))
}

/// A pill switch, the accent gradient when on.
pub fn switch(id: impl Into<ElementId>, on: bool, palette: &Palette) -> Stateful<Div> {
    switch_mark(on, palette).id(id).cursor_pointer()
}

/// The look of a switch, for a caller that handles the click on a larger element.
pub fn switch_mark(on: bool, palette: &Palette) -> Div {
    div()
        .relative()
        .w(px(44.))
        .h(px(24.))
        .flex_none()
        .rounded_full()
        .map(|s| if on { s.bg(glass::accent_fill(palette)) } else { s.bg(palette.track_strong) })
        .child(
            div()
                .absolute()
                .top(px(2.))
                .left(px(if on { 22. } else { 2. }))
                .size(px(20.))
                .rounded_full()
                .bg(c(WHITE))
                .shadow_sm(),
        )
}

/// A small chip to pick a group or category; a blue tint with a sky edge when chosen.
pub fn filter_chip(id: impl Into<ElementId>, label: impl Into<SharedString>, active: bool, palette: &Palette) -> Stateful<Div> {
    let hover = glass::pane_hover(palette);
    div()
        .id(id)
        .flex_none()
        .h(px(24.))
        .px(px(9.))
        .flex()
        .items_center()
        .rounded(px(RADIUS_CHIP))
        .text_size(px(11.5))
        .font_weight(FontWeight::MEDIUM)
        .cursor_pointer()
        .border_1()
        .when(active, |s| s.bg(glass::tint(palette)).border_color(glass::lit_edge(palette)).text_color(palette.text))
        .when(!active, |s| {
            s.bg(palette.layer).border_color(glass::hairline(palette)).text_color(palette.text_secondary).hover(move |s| s.bg(hover))
        })
        .child(div().whitespace_nowrap().child(label.into()))
}

/// A tab as a chip: the channel panel's All, Satellite, Internet, Favourites. The chosen one tinted blue with
/// a sky edge.
pub fn tab_chip(id: impl Into<ElementId>, leading: Option<&'static str>, label: impl Into<SharedString>, active: bool, palette: &Palette) -> Stateful<Div> {
    let over = palette.text;
    div()
        .id(id)
        .flex_none()
        .h(px(26.))
        .px(px(10.))
        .flex()
        .items_center()
        .gap(px(5.))
        .rounded(px(RADIUS_CHIP))
        .border_1()
        .text_size(px(12.))
        .font_weight(FontWeight::SEMIBOLD)
        .cursor_pointer()
        .when(active, |s| s.bg(glass::tint(palette)).border_color(glass::lit_edge(palette)).text_color(over))
        .when(!active, |s| s.border_color(gpui::transparent_black()).text_color(palette.text_secondary).hover(move |s| s.text_color(over)))
        .when_some(leading, |s, name| s.child(icon(name, 12.)))
        .child(div().whitespace_nowrap().child(label.into()))
}

/// A small framed value: the status line's facts.
pub fn chip(text: impl Into<SharedString>, palette: &Palette) -> Div {
    div()
        .flex_none()
        .px(px(8.))
        .py(px(2.))
        .rounded(px(RADIUS_BADGE))
        .bg(palette.layer)
        .border_1()
        .border_color(glass::edge(palette))
        .text_size(px(11.))
        .text_color(palette.text_secondary)
        .child(text.into())
}

/// A badge in the info card, with a fixed place; empty when it does not apply.
pub fn badge(text: Option<&str>, width: f32, palette: &Palette) -> Div {
    let shown = text.is_some();
    div()
        .flex_none()
        .w(px(width))
        .h(px(18.))
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(RADIUS_BADGE))
        .when(shown, |s| s.bg(palette.raised).border_1().border_color(glass::edge(palette)))
        .text_size(px(10.))
        .font_weight(FontWeight::BOLD)
        .text_color(palette.text_secondary)
        .children(text.map(str::to_owned))
}

/// A badge in a colour: REC in red, planned in the accent.
pub fn tinted_badge(text: impl Into<SharedString>, colour: Hsla) -> Div {
    div()
        .flex_none()
        .h(px(18.))
        .px(px(6.))
        .flex()
        .items_center()
        .gap(px(4.))
        .rounded(px(RADIUS_BADGE))
        .bg(colour.opacity(0.18))
        .border_1()
        .border_color(colour.opacity(0.4))
        .text_size(px(10.))
        .font_weight(FontWeight::BOLD)
        .text_color(colour)
        .child(text.into())
}

// ---------------------------------------------------------------- fields and gauges

/// The look of a search field: icon, text or placeholder, caret when focused. The caller tracks the focus
/// and the keys.
pub fn search_field(
    id: impl Into<ElementId>,
    text: &str,
    placeholder: &str,
    focused: bool,
    palette: &Palette,
) -> Stateful<Div> {
    let empty = text.is_empty();
    search_frame(focused, palette)
        .id(id)
        .child(icon("search", 14.).text_color(palette.text_tertiary))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .items_center()
                .text_size(px(13.))
                .when(empty && !focused, |s| s.text_color(palette.text_tertiary).child(placeholder.to_owned()))
                .when(!empty, |s| s.child(div().truncate().text_color(palette.text).child(text.to_owned())))
                .when(focused, |s| s.child(div().w(px(1.)).h(px(15.)).flex_none().bg(palette.text))),
        )
}

/// The frame of a text field or a drop-down's box: the control fill and edge, brighter with an accent edge
/// while it has the keyboard or is open.
pub fn field_frame(active: bool, palette: &Palette) -> Div {
    div()
        .min_h(px(34.))
        .px(px(12.))
        .flex()
        .items_center()
        .gap(px(8.))
        .rounded(px(RADIUS_CONTROL))
        .bg(if active { glass::control_hover(palette) } else { glass::control(palette) })
        .border_1()
        .border_color(if active { glass::focus_edge(palette) } else { glass::control_edge(palette) })
        .text_size(px(13.5))
        .text_color(palette.text)
}

/// A notice: a band tinted with its colour, its icon, then the body.
pub fn notice(name: &'static str, colour: Hsla, body: impl IntoElement, palette: &Palette) -> Div {
    div()
        .px(px(16.))
        .py(px(12.))
        .rounded(px(RADIUS_MENU))
        .bg(colour.opacity(if palette.dark { 0.1 } else { 0.08 }))
        .border_1()
        .border_color(colour.opacity(0.28))
        .flex()
        .items_start()
        .gap(px(12.))
        .child(icon(name, 16.).text_color(colour).mt(px(2.)))
        .child(div().flex_1().min_w_0().text_size(px(13.)).line_height(px(20.)).child(body))
}

/// The frame of a search box: a quiet fill with a hairline, a sky edge while it has the keyboard.
pub fn search_frame(focused: bool, palette: &Palette) -> Div {
    div()
        .h(px(32.))
        .pl(px(11.))
        .pr(px(8.))
        .flex()
        .items_center()
        .gap(px(8.))
        .rounded(px(RADIUS_CONTROL))
        .bg(if focused { glass::control_hover(palette) } else { glass::control(palette) })
        .border_1()
        .border_color(if focused { glass::focus_edge(palette) } else { glass::hairline(palette) })
        .cursor(gpui::CursorStyle::IBeam)
        .text_size(px(13.))
}

/// A thin progress bar filled blue into sky; empty track when the share is not known.
pub fn progress_bar(share: Option<f32>, height: f32, palette: &Palette) -> Div {
    let fill = glass::angled(90., palette.accent, palette.sky);
    div()
        .relative()
        .h(px(height))
        .rounded_full()
        .overflow_hidden()
        .bg(palette.track)
        .children(share.map(|share| {
            div().absolute().left_0().top_0().bottom_0().rounded_full().w(relative(share.clamp(0., 1.))).bg(fill)
        }))
}

/// A hairline of progress in sky: how far a channel's programme has run in its row.
pub fn row_progress(share: Option<f32>, palette: &Palette) -> Div {
    div()
        .relative()
        .h(px(2.))
        .rounded_full()
        .overflow_hidden()
        .bg(palette.track)
        .children(share.map(|share| {
            div().absolute().left_0().top_0().bottom_0().rounded_full().w(relative(share.clamp(0., 1.))).bg(palette.sky)
        }))
}

/// A ring's picture, keyed by its size in device pixels, stroke, arc and colours.
type RingKey = (u32, u32, i32, i32, [u8; 4], [u8; 4]);

thread_local! {
    static RINGS: std::cell::RefCell<std::collections::HashMap<RingKey, Arc<gpui::RenderImage>>> = Default::default();
}

fn rgba8(colour: Hsla) -> [u8; 4] {
    let c = colour.to_rgb();
    let byte = |v: f32| (v.clamp(0., 1.) * 255.).round() as u8;
    [byte(c.r), byte(c.g), byte(c.b), byte(c.a)]
}

/// A ring `side` device pixels across with a `stroke` wide track and, over it, an arc with round ends from `from`
/// for `sweep` radians (clockwise from three o'clock). Coverage comes from distance, so edges stay smooth.
fn ring_pixels(side: u32, stroke: f32, from: f32, sweep: f32, fill: [u8; 4], track: [u8; 4]) -> Vec<u8> {
    let n = side as f32;
    let (cx, cy) = (n / 2., n / 2.);
    let radius = n / 2. - stroke / 2.;
    let half = stroke / 2.;
    let whole = sweep >= TAU - 1e-3;
    let ends = [(cx + radius * from.cos(), cy + radius * from.sin()), (cx + radius * (from + sweep).cos(), cy + radius * (from + sweep).sin())];
    let cover = |distance: f32| (half - distance + 0.5).clamp(0., 1.);
    let (fill_a, track_a) = (fill[3] as f32 / 255., track[3] as f32 / 255.);
    let mut out = vec![0u8; (side * side * 4) as usize];
    for y in 0..side {
        for x in 0..side {
            let (dx, dy) = (x as f32 + 0.5 - cx, y as f32 + 0.5 - cy);
            let radial = ((dx * dx + dy * dy).sqrt() - radius).abs();
            let on_track = cover(radial);
            let on_arc = if sweep <= 0. {
                0.
            } else if whole {
                on_track
            } else {
                let along = (dy.atan2(dx) - from).rem_euclid(TAU);
                let distance = if along <= sweep {
                    radial
                } else {
                    ends.iter().map(|(ex, ey)| ((x as f32 + 0.5 - ex).powi(2) + (y as f32 + 0.5 - ey).powi(2)).sqrt()).fold(f32::MAX, f32::min)
                };
                cover(distance)
            };
            let a_fill = fill_a * on_arc;
            let a_track = track_a * (on_track - on_arc).max(0.);
            let alpha = (a_fill + a_track).min(1.);
            if alpha <= 0. {
                continue;
            }
            let mix = |k: usize| ((fill[k] as f32 * a_fill + track[k] as f32 * a_track) / (a_fill + a_track)).round() as u8;
            let at = ((y * side + x) * 4) as usize;
            // Straight BGRA.
            out[at] = mix(2);
            out[at + 1] = mix(1);
            out[at + 2] = mix(0);
            out[at + 3] = (alpha * 255.).round() as u8;
        }
    }
    out
}

/// Paints a ring into `bounds`: its picture made once at the window's scale and kept. `from` and `sweep` are
/// in whole steps of a turn split `steps` ways.
#[allow(clippy::too_many_arguments)]
fn paint_ring(bounds: Bounds<Pixels>, stroke: f32, from: i32, sweep: i32, steps: i32, fill: Hsla, track: Hsla, window: &mut Window) {
    let scale = window.scale_factor();
    let side = (f32::from(bounds.size.width.min(bounds.size.height)) * scale).round().max(2.) as u32;
    let stroke_px = stroke * scale;
    let (fill, track) = (rgba8(fill), rgba8(track));
    let key = (side, (stroke_px * 100.).round() as u32, from * 1000 / steps.max(1), sweep * 1000 / steps.max(1), fill, track);
    let image = RINGS.with(|rings| {
        rings
            .borrow_mut()
            .entry(key)
            .or_insert_with(|| {
                let turn = |k: i32| k as f32 / steps.max(1) as f32 * TAU;
                let bgra = ring_pixels(side, stroke_px, turn(from) - FRAC_PI_2, turn(sweep), fill, track);
                let buffer = image::RgbaImage::from_raw(side, side, bgra).expect("ring buffer");
                Arc::new(gpui::RenderImage::new(vec![image::Frame::new(buffer)]))
            })
            .clone()
    });
    let place = Bounds::new(bounds.origin, gpui::size(px(side as f32 / scale), px(side as f32 / scale)));
    let _ = window.paint_image(place, gpui::Corners::default(), image, 0, false);
}

/// A ring filled clockwise from the top by `share`, the rest a faint track: the signal.
pub fn signal_ring(share: Option<f32>, size: f32, stroke: f32, fill: Hsla, track: Hsla) -> impl IntoElement {
    const STEPS: i32 = 200;
    let sweep = (share.unwrap_or(0.).clamp(0., 1.) * STEPS as f32).round() as i32;
    canvas(
        |_, _, _| {},
        move |bounds: Bounds<Pixels>, _, window, _| paint_ring(bounds, stroke, 0, sweep, STEPS, fill, track, window),
    )
    .size(px(size))
    .flex_none()
}

/// Something under way: an arc going round a faint track.
pub fn spinner(id: impl Into<ElementId>, size: f32, stroke: f32, fill: Hsla, track: Hsla) -> impl IntoElement {
    const STEPS: i32 = 120;
    gpui::AnimationExt::with_animation(
        div().size(px(size)).flex_none(),
        id,
        gpui::Animation::new(std::time::Duration::from_millis(1000)).repeat(),
        move |s, delta| {
            let from = ((delta * STEPS as f32) as i32).min(STEPS - 1);
            s.child(
                canvas(
                    |_, _, _| {},
                    move |bounds: Bounds<Pixels>, _, window, _| paint_ring(bounds, stroke, from, STEPS * 3 / 10, STEPS, fill, track, window),
                )
                .size_full(),
            )
        },
    )
}

/// Three small bars in sky: the row that is playing.
pub fn equaliser(palette: &Palette) -> Div {
    let bar = |share: f32| div().w(px(2.)).h(relative(share)).rounded(px(1.)).bg(palette.sky);
    div().flex_none().h(px(12.)).flex().items_end().gap(px(2.)).child(bar(0.5)).child(bar(1.)).child(bar(0.7))
}

/// A row of a list in the Orbit look: radius 8, a quiet fill under the pointer; selected, the blue-to-violet
/// gradient. The caller adds the content and the handlers.
pub fn list_row(id: impl Into<ElementId>, selected: bool, palette: &Palette) -> Stateful<Div> {
    let hover = palette.caption_hover;
    div()
        .id(id)
        .relative()
        .flex()
        .items_center()
        .rounded(px(RADIUS_ROW))
        .cursor_pointer()
        .when(selected, |s| s.bg(glass::lit(palette)))
        .when(!selected, |s| s.hover(move |s| s.bg(hover)))
}

/// A page's empty state: a large faint icon and a line under it.
pub fn empty_state(name: impl IconSource, text: impl Into<SharedString>, palette: &Palette) -> Div {
    div()
        .flex()
        .flex_col()
        .items_center()
        .justify_center()
        .gap(px(12.))
        .p(px(24.))
        .text_color(palette.text_tertiary)
        .child(icon(name, 32.))
        .child(div().text_size(px(13.)).text_center().text_color(palette.text_secondary).child(text.into()))
}

/// Text shaded from `top` to `bottom` in bands, as near a gradient fill as text can take here.
pub fn gradient_text(text: impl Into<SharedString>, size: f32, top: Hsla, bottom: Hsla) -> Div {
    const BANDS: usize = 4;
    let text: SharedString = text.into();
    let line = size * 1.1;
    let layer = |colour: Hsla| tabular(div().text_size(px(size)).line_height(px(line)).font_weight(FontWeight::EXTRA_BOLD).text_color(colour).whitespace_nowrap().child(text.clone()));
    let mix = |t: f32| {
        let (from, to) = (top.to_rgb(), bottom.to_rgb());
        let channel = |x: f32, y: f32| x + (y - x) * t;
        Hsla::from(gpui::Rgba { r: channel(from.r, to.r), g: channel(from.g, to.g), b: channel(from.b, to.b), a: channel(from.a, to.a) })
    };
    // The bottom colour underneath, then each higher band laid over it, cut off lower down.
    let mut stack = div().relative().flex_none().child(layer(bottom));
    for band in (0..BANDS - 1).rev() {
        let reach = (band + 1) as f32 / BANDS as f32;
        stack = stack.child(div().absolute().top_0().left_0().right_0().h(px(line * reach)).overflow_hidden().child(layer(mix(band as f32 / (BANDS - 1) as f32))));
    }
    stack
}

/// The look of the big channel number: white into light blue on navy, ink into the accent on the light
/// ground.
pub fn big_number(text: impl Into<SharedString>, size: f32, palette: &Palette) -> Div {
    if palette.dark {
        gradient_text(text, size, c(WHITE), c(SKY_300))
    } else {
        gradient_text(text, size, palette.text, palette.accent)
    }
}

/// Capitals spread apart, as letter spacing: the brand.
pub fn spaced_caps(text: &str, gap: f32) -> Div {
    div().flex().flex_none().items_center().children(text.chars().map(move |ch| {
        if ch == ' ' { div().w(px(gap * 3.)) } else { div().mr(px(gap)).child(ch.to_string()) }
    }))
}

/// The look of a horizontal slider at `share`; the caller sizes it and handles the pointer.
pub fn slider(share: f32, palette: &Palette) -> Div {
    let share = share.clamp(0., 1.);
    let track = palette.track_strong;
    div()
        .relative()
        .w_full()
        .h(px(4.))
        .rounded_full()
        .bg(track)
        .child(div().absolute().left_0().top_0().bottom_0().rounded_full().w(relative(share)).bg(palette.sky))
        .child(
            knob(12., palette).absolute().top(px(-4.)).left(relative(share)).ml(px(-6.)).shadow(glass::glow(palette.sky.opacity(0.6), 6.)),
        )
}

/// A round white knob for a slider or a timeline, with a sky edge on the light ground so it reads there.
pub fn knob(size: f32, palette: &Palette) -> Div {
    div()
        .size(px(size))
        .flex_none()
        .rounded_full()
        .bg(glass::knob())
        .when(!palette.dark, |s| s.border_2().border_color(palette.sky))
}

/// A raster picture's size, read from its header; None for a vector one.
fn picture_size(image: &Image) -> Option<(f32, f32)> {
    let reader = image::ImageReader::new(std::io::Cursor::new(image.bytes())).with_guessed_format().ok()?;
    let (w, h) = reader.into_dimensions().ok()?;
    (w > 0 && h > 0).then_some((w as f32, h as f32))
}

/// A channel's logo on its rounded plate, or its initials.
pub fn logo_plate(logo: Option<Arc<Image>>, initials: String, width: f32, height: f32, palette: &Palette) -> Div {
    let plate = div().w(px(width)).h(px(height)).flex_none().rounded(px((height.min(width) * 0.22).clamp(5., 10.))).overflow_hidden();
    match logo {
        Some(image) => {
            let pad = (height * 0.08).max(1.);
            let (room_w, room_h) = (width - 2. * pad, height - 2. * pad);
            // Fitted from the picture's own size: left to the layout, a tall logo overflows the plate and is cut.
            let (w, h) = match picture_size(&image) {
                Some((pw, ph)) => {
                    let scale = (room_w / pw).min(room_h / ph);
                    (pw * scale, ph * scale)
                }
                None => (room_w, room_h),
            };
            plate
                .bg(c(crate::theme::LOGO_PLATE))
                .flex()
                .items_center()
                .justify_center()
                .child(img(image).flex_none().w(px(w)).h(px(h)).object_fit(ObjectFit::Contain))
        }
        None => plate
            .bg(alt_fill(palette))
            .border_1()
            .border_color(if palette.dark { a(WHITE, 0.08) } else { glass::edge(palette) })
            .flex()
            .items_center()
            .justify_center()
            .text_size(px((height * 0.3).max(9.)))
            .font_weight(FontWeight::EXTRA_BOLD)
            .text_color(palette.text)
            .child(initials),
    }
}

// ---------------------------------------------------------------- cards

// ---------------------------------------------------------------- menus, dialogs, tips

/// A menu's sheet: a navy sheet with a hairline edge, radius 8.
pub fn menu_sheet(palette: &Palette) -> Div {
    div()
        .min_w(px(200.))
        .max_w(px(360.))
        .p(px(5.))
        .rounded(px(RADIUS_MENU))
        .bg(glass::sheet(palette))
        .border_1()
        .border_color(glass::edge_strong(palette))
        .shadow_xl()
        .text_size(px(13.))
        .text_color(palette.text)
        .flex()
        .flex_col()
}

/// A menu's row height; a heading is as tall.
pub const MENU_ROW_H: f32 = 30.;
/// A separator between a menu's rows, with its margins.
const MENU_SEPARATOR_H: f32 = 9.;
/// The sheet's padding and border, top and bottom together.
const MENU_SHEET_FRAME: f32 = 12.;
/// Past this many entries, a menu of choices builds only the rows near the view.
const LONG_MENU: usize = 40;

/// One row of a menu: a leading icon or check, its label, a hint at its end.
pub fn menu_item(
    id: impl Into<ElementId>,
    leading: Option<&'static str>,
    label: impl Into<SharedString>,
    selected: bool,
    enabled: bool,
    hint: Option<SharedString>,
    palette: &Palette,
) -> Stateful<Div> {
    let hover = glass::sheet_hover(palette);
    div()
        .id(id)
        .flex_none()
        .h(px(MENU_ROW_H))
        .px(px(10.))
        .flex()
        .items_center()
        .gap(px(10.))
        .rounded(px(RADIUS_CHIP))
        .when(selected && enabled, |s| s.text_color(palette.focus))
        .when(!enabled, |s| s.text_color(palette.text_tertiary))
        .when(enabled, |s| s.cursor_pointer().hover(move |s| s.bg(hover)))
        .child(div().w(px(16.)).flex_none().flex().justify_center().children(leading.map(|name| icon(name, 14.))))
        .child(div().flex_1().min_w_0().truncate().child(label.into()))
        .when_some(hint, |s, hint| s.child(div().flex_none().text_size(px(11.)).text_color(palette.text_tertiary).child(hint)))
}

/// The dimmed layer behind a dialog: covers the window, stops the pointer, centres its child.
pub fn scrim(id: impl Into<ElementId>, palette: &Palette) -> Stateful<Div> {
    div()
        .id(id)
        .absolute()
        .inset_0()
        .occlude()
        .flex()
        .items_center()
        .justify_center()
        .p(px(24.))
        .bg(glass::scrim(palette))
}

/// A dialog's frame: a navy sheet, a title and the body under it.
pub fn modal_frame(id: impl Into<ElementId>, width: f32, title: Option<SharedString>, palette: &Palette) -> Stateful<Div> {
    div()
        .id(id)
        .w(px(width))
        .max_w_full()
        .rounded(px(RADIUS_DIALOG))
        .bg(glass::modal(palette))
        .border_1()
        .border_color(glass::edge_strong(palette))
        .shadow_2xl()
        .p(px(20.))
        .flex()
        .flex_col()
        .gap(px(12.))
        .text_color(palette.text)
        .on_click(|_, _, cx| cx.stop_propagation())
        .when_some(title, |s, title| {
            s.child(div().text_size(px(15.)).font_weight(FontWeight::SEMIBOLD).child(title))
        })
}

/// One entry of a pop-up menu.
pub struct MenuEntry<A> {
    pub label: String,
    /// The icon's name.
    pub icon: Option<&'static str>,
    pub checked: bool,
    pub enabled: bool,
    pub action: Option<A>,
    pub hint: String,
    /// Opens a submenu: its action runs on hover as well as on a click.
    pub opens: bool,
    /// Highlighted by the keys.
    pub focused: bool,
}

impl<A> MenuEntry<A> {
    fn new(label: String, icon: Option<&'static str>, checked: bool, action: Option<A>) -> Self {
        let enabled = action.is_some();
        Self { label, icon, checked, enabled, action, hint: String::new(), opens: false, focused: false }
    }

    /// The same row with its action turned into another kind.
    pub fn map<B>(self, f: impl FnOnce(A) -> B) -> MenuEntry<B> {
        let Self { label, icon, checked, enabled, action, hint, opens, focused } = self;
        MenuEntry { label, icon, checked, enabled, action: action.map(f), hint, opens, focused }
    }

    /// A row the keys can land on.
    pub fn walkable(&self) -> bool {
        self.enabled && self.action.is_some()
    }

    pub fn with_icon(label: impl Into<String>, icon: Option<&'static str>, action: A) -> Self {
        Self::new(label.into(), icon, false, Some(action))
    }

    pub fn choice(label: impl Into<String>, checked: bool, action: A) -> Self {
        Self::new(label.into(), None, checked, Some(action))
    }

    /// A row whose submenu opens beside the menu, on hover or a click.
    pub fn opener(label: impl Into<String>, checked: bool, action: A) -> Self {
        Self { hint: "›".into(), opens: true, ..Self::new(label.into(), None, checked, Some(action)) }
    }

    pub fn heading(label: impl Into<String>) -> Self {
        Self::new(label.into(), None, false, None)
    }

    pub fn separator() -> Self {
        Self::new(String::new(), None, false, None)
    }

    pub fn hint(mut self, hint: impl Into<String>) -> Self {
        self.hint = hint.into();
        self
    }
}

/// A menu's own field over its rows, such as a search.
const MENU_HEADER_H: f32 = 40.;

/// Scrolls a menu's rows so the row at `index` is in view.
pub fn follow_menu_row<A>(scroll: &ScrollHandle, entries: &[MenuEntry<A>], index: usize) {
    let view = scroll.bounds().size.height;
    if view <= px(0.) || index >= entries.len() {
        return;
    }
    let top = menu_row_top(entries, index) - px(MENU_SHEET_FRAME / 2.);
    let bottom = top + px(MENU_ROW_H);
    let offset = scroll.offset();
    let shown = -offset.y;
    if top < shown {
        scroll.set_offset(gpui::point(offset.x, -top));
    } else if bottom > shown + view {
        scroll.set_offset(gpui::point(offset.x, view - bottom));
    }
}

/// Where the row at `index` starts inside its menu sheet, for a sheet that has not scrolled.
pub fn menu_row_top<A>(entries: &[MenuEntry<A>], index: usize) -> Pixels {
    let above: f32 = entries[..index.min(entries.len())]
        .iter()
        .map(|e| if e.label.is_empty() && e.action.is_none() { MENU_SEPARATOR_H } else { MENU_ROW_H })
        .sum();
    px(MENU_SHEET_FRAME / 2. + above)
}

/// The menu's sheet filled with its entries; the caller places it and handles a chosen entry.
pub fn menu_card<A: Clone + 'static>(
    header: Option<AnyElement>,
    entries: Vec<MenuEntry<A>>,
    scroll: &ScrollHandle,
    max_height: Pixels,
    palette: &Palette,
    choose: impl Fn(A, &mut Window, &mut App) + Clone + 'static,
) -> Div {
    let count = entries.len();
    // Row heights summed so the sheet fits them; a measured scrolled column would take all the room offered.
    let content: f32 = entries
        .iter()
        .map(|e| if e.label.is_empty() && e.action.is_none() { MENU_SEPARATOR_H } else { MENU_ROW_H })
        .sum();
    let header_height = if header.is_some() { MENU_HEADER_H } else { 0. };
    let rows_height = px(content).min(max_height - px(MENU_SHEET_FRAME + header_height)).max(px(0.));
    // A long menu of nothing but choices (a catalogue's categories) builds only the rows near the view.
    let long = count > LONG_MENU && entries.iter().all(|e| e.action.is_some());
    let shown = if long {
        let start = (scroll.bounds().size.height > px(0.)).then(|| scroll.bounds().top());
        rows_in_view(scroll, start, count, MENU_ROW_H, LONG_MENU)
    } else {
        0..count
    };
    let mut entries: Vec<Option<MenuEntry<A>>> = entries.into_iter().map(Some).collect();
    let mut row = |index: usize| -> AnyElement {
        let Some(entry) = entries[index].take() else { return div().into_any_element() };
        if entry.label.is_empty() && entry.action.is_none() {
            return separator(palette).mx(px(6.)).my(px(4.)).into_any_element();
        }
        if entry.action.is_none() {
            return section_heading(&entry.label, palette)
                .flex_none()
                .h(px(MENU_ROW_H))
                .px(px(10.))
                .pt(px(10.))
                .line_height(px(16.))
                .whitespace_nowrap()
                .into_any_element();
        }
        let enabled = entry.enabled;
        let opens = entry.opens;
        let choose = choose.clone();
        let hovered = choose.clone();
        let opening = entry.action.clone();
        let action = entry.action.clone();
        let leading = if entry.checked { Some("check") } else { entry.icon };
        let hint = (!entry.hint.is_empty()).then(|| SharedString::from(entry.hint));
        let (focused, lit, ring) = (entry.focused, glass::sheet_hover(palette), palette.focus);
        menu_item(("menu-entry", index), leading, entry.label, entry.checked, enabled, hint, palette)
            .when(focused, |s| s.bg(lit).border_1().border_color(ring))
            .when(enabled, |s| {
                s.on_click(move |_, window, cx| {
                    if let Some(action) = action.clone() {
                        choose(action, window, cx);
                    }
                })
            })
            .when(enabled && opens, |s| {
                s.on_hover(move |inside, window, cx| {
                    if let (true, Some(action)) = (*inside, opening.clone()) {
                        hovered(action, window, cx);
                    }
                })
            })
            .into_any_element()
    };
    let rows = if long { rows_with_room(shown, count, MENU_ROW_H, 0., row) } else { (0..count).map(&mut row).collect() };
    // The bar lies over the sheet's right padding, so a short menu keeps its width.
    menu_sheet(palette)
        .relative()
        .max_h(max_height)
        .when_some(header, |s, header| s.child(div().flex_none().h(px(MENU_HEADER_H)).pb(px(6.)).child(header)))
        .child(scroll_column("menu-rows", scroll).flex_none().h(rows_height).children(rows))
        .child(scrollbar("menu-rows-bar", scroll, palette).absolute().top(px(5.)).bottom(px(5.)).right(px(0.)))
}

/// The height a menu opened at `at` may take: the room on the side it opens to, inside the window.
pub fn menu_room(at: gpui::Point<Pixels>, upward: bool, window: &Window) -> Pixels {
    let height = window.viewport_size().height;
    let margin = px(8.);
    let room = if upward { at.y - margin } else { height - at.y - margin };
    // Too little room on that side: the window keeps the menu inside it, so it may use the whole height.
    if room < px(240.) { height - margin * 2. } else { room }.max(px(120.))
}

/// A tool tip's own little view.
pub struct Tip {
    text: SharedString,
    palette: Palette,
}

impl Render for Tip {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .font_family(super::FONT)
            .text_size(px(12.))
            .px(px(10.))
            .py(px(6.))
            .rounded(px(RADIUS_CHIP))
            .bg(glass::sheet(&self.palette))
            .border_1()
            .border_color(glass::edge_strong(&self.palette))
            .shadow_lg()
            .text_color(self.palette.text)
            .max_w(px(320.))
            .child(self.text.clone())
    }
}

/// A tool tip with `text`, for `.tooltip(tip(...))`.
pub fn tip(text: impl Into<SharedString>, palette: Palette) -> impl Fn(&mut Window, &mut App) -> AnyView + 'static {
    let text = text.into();
    move |_, cx| cx.new(|_| Tip { text: text.clone(), palette }).into()
}

/// A section's heading as a rule: the uppercase title, a line across, and a count at its end.
pub fn section_rule(text: &str, count: Option<String>, palette: &Palette) -> Div {
    div()
        .flex()
        .items_center()
        .gap(px(10.))
        .child(section_heading(text, palette).flex_none())
        .child(div().flex_1().h(px(1.)).bg(palette.separator))
        .when_some(count, |s, count| {
            s.child(div().flex_none().text_size(px(11.)).text_color(palette.text_tertiary).child(count))
        })
}

/// A page's toolbar title: a large name with an optional line under it.
pub fn page_title(title: impl Into<SharedString>, subtitle: Option<SharedString>, palette: &Palette) -> Div {
    div()
        .flex_none()
        .min_w_0()
        .flex()
        .flex_col()
        .child(div().truncate().text_size(px(PAGE_TITLE)).font_weight(FontWeight::EXTRA_BOLD).child(title.into()))
        .when_some(subtitle.filter(|s| !s.is_empty()), |s, subtitle| {
            s.child(tabular(div()).truncate().text_size(px(12.)).text_color(palette.text_secondary).child(subtitle))
        })
}

/// The title at the head of a docked side panel.
pub fn panel_title(text: impl Into<SharedString>) -> Div {
    div().min_w_0().truncate().text_size(px(PANEL_TITLE)).font_weight(FontWeight::EXTRA_BOLD).child(text.into())
}

/// The round back button at the start of a page's toolbar.
pub fn back_button(id: impl Into<ElementId>, palette: &Palette) -> Stateful<Div> {
    round_button(id, "arrow-left", false, 34., 16., palette).tooltip(tip(crate::i18n::t("Back (Esc)"), *palette))
}

/// The red chip that says the picture is live: a dot and the word. Also REC.
pub fn live_chip(text: impl Into<SharedString>, palette: &Palette) -> Div {
    div()
        .flex_none()
        .h(px(20.))
        .px(px(7.))
        .flex()
        .items_center()
        .gap(px(5.))
        .rounded(px(RADIUS_BADGE))
        .bg(palette.live)
        .text_size(px(10.5))
        .font_weight(FontWeight::EXTRA_BOLD)
        .text_color(c(WHITE))
        .child(div().size(px(5.)).rounded_full().bg(c(WHITE)))
        .child(text.into())
}

/// A key to press, framed: "Ctrl K".
pub fn kbd(text: impl Into<SharedString>, palette: &Palette) -> Div {
    div()
        .flex_none()
        .px(px(5.))
        .h(px(17.))
        .flex()
        .items_center()
        .rounded(px(4.))
        .border_1()
        .border_color(glass::hairline(palette))
        .text_size(px(10.))
        .text_color(palette.text_tertiary)
        .child(text.into())
}

/// A small mark with an icon and a word, in a colour: planned, recording, on air.
pub fn icon_badge(name: &'static str, text: impl Into<SharedString>, colour: Hsla) -> Div {
    tinted_badge(text, colour).child(icon(name, 10.)).flex_row_reverse()
}

/// A square tick box: ticked, partly ticked (a dash), or empty.
pub fn tick_box(all: bool, some: bool, palette: &Palette) -> Div {
    let on = all || some;
    div()
        .flex_none()
        .size(px(18.))
        .rounded(px(5.))
        .flex()
        .items_center()
        .justify_center()
        .when(on, |s| s.bg(glass::accent_fill(palette)).text_color(palette.on_accent))
        .when(!on, |s| s.bg(palette.layer).border_1().border_color(glass::edge_strong(palette)))
        .when(all, |s| s.child(icon("check", 12.)))
        .when(some && !all, |s| s.child(div().w(px(8.)).h(px(2.)).rounded_full().bg(palette.on_accent)))
}

/// The logo inside its orbit: a faint sky ring with a soft blue glow, an inner hairline ring, and a small
/// satellite on the outer ring.
pub fn orbit_mark(logo: Arc<Image>, size: f32, palette: &Palette) -> Div {
    let half = size / 2.;
    let dot = (size * 0.06).clamp(5., 9.);
    let along = half * std::f32::consts::FRAC_1_SQRT_2;
    let inner = size * 0.13;
    div()
        .relative()
        .size(px(size))
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .child(
            div()
                .absolute()
                .inset_0()
                .rounded_full()
                .border_1()
                .border_color(palette.sky.opacity(0.34))
                .shadow(glass::glow(palette.accent.opacity(if palette.dark { 0.32 } else { 0.18 }), size * 0.28)),
        )
        .child(div().absolute().top(px(inner)).left(px(inner)).right(px(inner)).bottom(px(inner)).rounded_full().border_1().border_color(glass::hairline(palette)))
        .child(
            div()
                .absolute()
                .left(px(half + along - dot / 2.))
                .top(px(half - along - dot / 2.))
                .size(px(dot))
                .rounded_full()
                .bg(palette.sky)
                .shadow(glass::sky_glow(palette)),
        )
        .child(img(logo).size(px(size * 0.56)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ring_covers_its_band_and_leaves_the_middle() {
        let side = 32;
        let fill = [0, 128, 255, 255];
        let track = [80, 80, 80, 255];
        let pixels = ring_pixels(side, 4., -FRAC_PI_2, TAU * 0.25, fill, track);
        let at = |x: u32, y: u32| &pixels[((y * side + x) * 4) as usize..((y * side + x) * 4 + 4) as usize];
        // Top of the band, where the arc starts: the fill, as BGRA.
        assert_eq!(at(17, 1), &[255, 128, 0, 255]);
        // Left of the band: the track.
        assert_eq!(at(1, 16), &[80, 80, 80, 255]);
        // The middle is empty.
        assert_eq!(at(16, 16)[3], 0);
    }
}
