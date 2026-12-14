//! Setup controls: buttons, navy glass panels, notes, an inline dropdown, a single-line text field, the step
//! list and choice cards.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use gpui::{
    div, prelude::*, px, uniform_list, AnyElement, Background, ClickEvent, Context, CursorStyle, Div, ElementId,
    FocusHandle, FontWeight, Hsla, KeyDownEvent, SharedString, Stateful, UniformListScrollHandle, Window,
};

use super::super::glass;
use super::super::ui::{self, icon, ButtonKind, IconSource};
use super::super::AlptraApp;
use crate::theme::Palette;

pub(super) type Act = Rc<dyn Fn(&mut AlptraApp, &mut Context<AlptraApp>)>;
/// A field's key handler; returns false when the key is not for the field.
pub(super) type Typed = Rc<dyn Fn(&mut AlptraApp, &KeyDownEvent, &mut Context<AlptraApp>) -> bool>;
pub(super) type Pick = Rc<dyn Fn(&mut AlptraApp, usize, &mut Context<AlptraApp>)>;

pub(super) fn act(f: impl Fn(&mut AlptraApp, &mut Context<AlptraApp>) + 'static) -> Act {
    Rc::new(f)
}

pub(super) fn pick(f: impl Fn(&mut AlptraApp, usize, &mut Context<AlptraApp>) + 'static) -> Pick {
    Rc::new(f)
}

/// Background of a panel inside a step: navy glass.
pub(super) fn card_fill(palette: &Palette) -> Background {
    glass::panel_fill(palette)
}

pub(super) fn card_fill_hover(palette: &Palette) -> Background {
    glass::card_hover(palette)
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Kind {
    Plain,
    Accent,
    /// No fill until hovered.
    Ghost,
}

pub(super) fn button(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    kind: Kind,
    enabled: bool,
    palette: &Palette,
    cx: &mut Context<AlptraApp>,
    on: Act,
) -> Stateful<Div> {
    button_with(id, label, kind, None, enabled, palette, cx, on)
}

/// A button with an icon before its label.
#[allow(clippy::too_many_arguments)]
pub(super) fn button_with(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    kind: Kind,
    leading: Option<&'static str>,
    enabled: bool,
    palette: &Palette,
    cx: &mut Context<AlptraApp>,
    on: Act,
) -> Stateful<Div> {
    let kind = match kind {
        Kind::Accent => ButtonKind::Primary,
        Kind::Plain => ButtonKind::Secondary,
        Kind::Ghost => ButtonKind::Ghost,
    };
    ui::button(id, label, kind, leading, palette)
        .h(px(34.))
        .when(!enabled, |s| s.opacity(ui::DISABLED).cursor_default())
        .when(enabled, |s| s.on_click(cx.listener(move |app, _: &ClickEvent, _, cx| on(app, cx))))
}

/// A link-like button.
pub(super) fn link(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    palette: &Palette,
    cx: &mut Context<AlptraApp>,
    on: Act,
) -> Stateful<Div> {
    let hover = glass::pane_hover(palette);
    div()
        .id(id)
        .flex_none()
        .h(px(30.))
        .px(px(10.))
        .flex()
        .items_center()
        .gap(px(6.))
        .rounded_full()
        .text_size(px(13.))
        .font_weight(FontWeight::MEDIUM)
        .text_color(palette.focus)
        .cursor_pointer()
        .hover(move |s| s.bg(hover))
        .on_click(cx.listener(move |app, _: &ClickEvent, _, cx| on(app, cx)))
        .child(icon("plus", 14.))
        .child(label.into())
}

/// A navy glass panel with content on the left and an optional element on the right.
pub(super) fn card(left: impl IntoElement, right: Option<AnyElement>, palette: &Palette) -> Div {
    panel(palette)
        .w_full()
        .flex()
        .items_center()
        .gap(px(20.))
        .px(px(16.))
        .py(px(12.))
        .text_size(px(14.))
        .child(div().flex_1().min_w_0().child(left))
        .children(right)
}

/// A navy glass panel: the setup's framed groups.
pub(super) fn panel(palette: &Palette) -> Div {
    ui::panel(palette)
}

/// Secondary text, wrapped.
pub(super) fn note(text: impl Into<SharedString>, palette: &Palette) -> Div {
    div().mt(px(6.)).text_size(px(13.)).line_height(px(20.)).text_color(palette.text_secondary).child(text.into())
}

pub(super) fn small(text: impl Into<SharedString>, palette: &Palette) -> Div {
    div().text_size(px(12.)).line_height(px(17.)).text_color(palette.text_secondary).child(text.into())
}

pub(super) fn strong(text: impl Into<SharedString>) -> Div {
    div().text_size(px(14.)).font_weight(FontWeight::SEMIBOLD).child(text.into())
}

pub(super) fn heading(text: impl Into<SharedString>, palette: &Palette) -> Div {
    let text: SharedString = text.into();
    ui::section_heading(&text, palette).mt(px(16.)).mb(px(4.))
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Severity {
    Info,
    Warning,
}

/// A message bar tinted by severity.
pub(super) fn info_bar(text: impl Into<SharedString>, severity: Severity, palette: &Palette) -> Div {
    let (name, colour) = match severity {
        Severity::Info => ("info-circle", palette.focus),
        Severity::Warning => ("warning", ui::caution(palette)),
    };
    ui::notice(name, colour, text.into(), palette).w_full()
}

/// A switch with its title and description; the whole card toggles it.
pub(super) fn toggle_row(
    id: impl Into<ElementId>,
    title: &str,
    text: &str,
    on: bool,
    palette: &Palette,
    cx: &mut Context<AlptraApp>,
    flip: Act,
) -> Stateful<Div> {
    let id = id.into();
    let knob = ui::switch(SharedString::from(format!("{id:?}-switch")), on, palette);
    let fill_hover = card_fill_hover(palette);
    card(
        div().flex().flex_col().gap(px(3.)).child(div().font_weight(FontWeight::MEDIUM).child(title.to_owned())).child(small(text.to_owned(), palette)),
        Some(knob.into_any_element()),
        palette,
    )
    .id(id)
    .cursor_pointer()
    .hover(move |s| s.bg(fill_hover))
    .on_click(cx.listener(move |app, _: &ClickEvent, _, cx| flip(app, cx)))
}

/// A dropdown that shows the chosen value and opens its choices below it, inline.
#[allow(clippy::too_many_arguments)]
pub(super) fn dropdown(
    id: &'static str,
    header: Option<&str>,
    value: String,
    choices: Vec<String>,
    open: bool,
    width: f32,
    palette: &Palette,
    cx: &mut Context<AlptraApp>,
    toggle: Act,
    chosen: Pick,
) -> Div {
    let hover = glass::control_hover(palette);
    let field = ui::field_frame(open, palette)
        .id(id)
        .w(px(width))
        .h(px(36.))
        .cursor_pointer()
        .hover(move |s| s.bg(hover))
        .on_click(cx.listener(move |app, _: &ClickEvent, _, cx| toggle(app, cx)))
        .child(div().flex_1().min_w_0().truncate().child(value.clone()))
        .child(icon(if open { "chevron-up" } else { "chevron-down" }, 14.).text_color(palette.text_secondary));
    let scroll = choices_scroll(id, open);
    let list = open.then(|| {
        let weak = cx.entity().downgrade();
        let count = choices.len();
        let palette = *palette;
        let choices = Rc::new(choices);
        let height = (count.min(10) as f32) * 32. + 12.;
        let item_hover = glass::sheet_hover(&palette);
        let bar = ui::list_scrollbar(SharedString::from(format!("{id}-choices-bar")), &scroll, &palette);
        let list = uniform_list(SharedString::from(format!("{id}-choices")), count, move |range, _, _| {
            range
                .map(|index| {
                    let weak = weak.clone();
                    let chosen = chosen.clone();
                    let current = choices[index] == value;
                    div()
                        .id(index)
                        .h(px(32.))
                        .px(px(10.))
                        .flex()
                        .items_center()
                        .gap(px(8.))
                        .rounded(px(ui::RADIUS_CONTROL))
                        .text_size(px(13.))
                        .cursor_pointer()
                        .relative()
                        .when(current, |s| s.bg(glass::lit(&palette)).text_color(palette.text))
                        .hover(move |s| s.bg(item_hover))
                        .on_click(move |_, _, cx| {
                            let _ = weak.update(cx, |app, cx| chosen(app, index, cx));
                        })
                        .child(div().flex_1().min_w_0().truncate().child(choices[index].clone()))
                        .when(current, |s| s.child(icon("check", 14.).text_color(palette.sky)))
                })
                .collect()
        })
        .track_scroll(scroll.clone())
        .size_full()
        .p(px(6.));
        // The scrollbar sits over the sheet's right padding.
        div()
            .relative()
            .w(px(width))
            .h(px(height))
            .rounded(px(ui::RADIUS_MENU))
            .bg(glass::sheet(&palette))
            .border_1()
            .border_color(glass::edge_strong(&palette))
            .shadow_lg()
            .text_color(palette.text)
            .child(list)
            .child(bar.absolute().top(px(6.)).bottom(px(6.)).right(px(0.)))
    });
    div()
        .flex_none()
        .flex()
        .flex_col()
        .gap(px(6.))
        .when_some(header, |s, h| s.child(field_label(h, palette)))
        .child(field)
        .children(list)
}

thread_local! {
    static CHOICES_SCROLL: RefCell<HashMap<&'static str, UniformListScrollHandle>> = RefCell::new(HashMap::new());
}

/// Scroll state of a dropdown's open list; reset when closed so it reopens at the top.
fn choices_scroll(id: &'static str, open: bool) -> UniformListScrollHandle {
    CHOICES_SCROLL.with(|all| {
        let mut all = all.borrow_mut();
        if open {
            all.entry(id).or_insert_with(UniformListScrollHandle::new).clone()
        } else {
            all.remove(id);
            UniformListScrollHandle::new()
        }
    })
}

/// The label over a field.
fn field_label(text: &str, palette: &Palette) -> Div {
    div().text_size(px(12.)).font_weight(FontWeight::MEDIUM).text_color(palette.text_secondary).child(text.to_owned())
}

/// A single-line text field that takes input while focused.
#[allow(clippy::too_many_arguments)]
pub(super) fn text_field(
    id: &'static str,
    header: &str,
    text: &str,
    placeholder: &str,
    focus: &FocusHandle,
    width: f32,
    palette: &Palette,
    window: &Window,
    cx: &mut Context<AlptraApp>,
    typed: Typed,
) -> Div {
    let focused = focus.is_focused(window);
    let empty = text.is_empty();
    let handle = focus.clone();
    let field = ui::field_frame(focused, palette)
        .id(id)
        .track_focus(focus)
        .w(px(width))
        .h(px(36.))
        .cursor(CursorStyle::IBeam)
        .on_click(move |_, window, _| window.focus(&handle))
        .on_key_down(cx.listener(move |app, event: &KeyDownEvent, _, cx| {
            if typed(app, event, cx) {
                cx.stop_propagation();
                cx.notify();
            }
        }))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .items_center()
                .when(empty, |s| s.text_color(palette.text_tertiary).child(placeholder.to_owned()))
                .when(!empty, |s| s.child(div().truncate().child(text.to_owned())))
                .when(focused, |s| s.child(div().w(px(1.)).h(px(16.)).flex_none().bg(palette.focus))),
        );
    div().flex_none().flex().flex_col().gap(px(6.)).child(field_label(header, palette)).child(field)
}

/// Applies a key to a field's text; returns false when the key is not for the field.
pub(super) fn edit_text(text: &mut String, event: &KeyDownEvent, accept: impl Fn(char) -> bool) -> bool {
    let keystroke = &event.keystroke;
    let m = &keystroke.modifiers;
    match keystroke.key.as_str() {
        "backspace" => {
            if m.control {
                text.clear();
            } else {
                text.pop();
            }
            true
        }
        "escape" | "enter" | "tab" => false,
        _ => {
            let Some(typed) = keystroke.key_char.as_ref().filter(|_| !m.control && !m.alt) else { return false };
            if typed.chars().all(|ch| !ch.is_control() && accept(ch)) {
                text.push_str(typed);
            }
            true
        }
    }
}

/// The steps as rows down the side panel: done ones with a sky check, the current one with the gradient,
/// upcoming ones with a faint number.
pub(super) fn step_list(names: &[(&str, &str)], at: usize, palette: &Palette) -> Div {
    let last = names.len().saturating_sub(1);
    div().flex().flex_col().gap(px(STEP_GAP)).children(names.iter().enumerate().map(|(i, (name, hint))| {
        let current = i == at;
        let mark = div().size(px(24.)).flex_none().flex().items_center().justify_center().rounded_full();
        let mark = if current {
            ui::tabular(mark)
                .bg(glass::accent_fill(palette))
                .shadow(glass::accent_glow(palette))
                .text_size(px(11.))
                .font_weight(FontWeight::EXTRA_BOLD)
                .text_color(palette.on_accent)
                .child((i + 1).to_string())
        } else if i < at {
            mark.border_1().border_color(glass::lit_edge(palette)).text_color(palette.sky).child(icon("check", 13.))
        } else {
            ui::tabular(mark)
                .border_1()
                .border_color(glass::hairline(palette))
                .text_size(px(11.))
                .font_weight(FontWeight::BOLD)
                .text_color(palette.text_tertiary)
                .child((i + 1).to_string())
        };
        // The connector line to the next step's marker.
        let joint = (i < last).then(|| {
            div()
                .absolute()
                .left(px(12. + 11.))
                .top(px((STEP_H + 24.) / 2. + 3.))
                .w(px(2.))
                .h(px(STEP_H - 24. + STEP_GAP - 6.))
                .rounded_full()
                .bg(if i < at { palette.sky.opacity(0.45) } else { glass::hairline(palette) })
        });
        div()
            .relative()
            .h(px(STEP_H))
            .px(px(12.))
            .flex()
            .items_center()
            .gap(px(12.))
            .rounded(px(ui::RADIUS_ROW))
            .border_1()
            .border_color(gpui::transparent_black())
            .when(current, |s| s.bg(glass::lit(palette)).border_color(glass::lit_edge(palette)))
            .child(mark)
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap(px(1.))
                    .child(
                        div()
                            .truncate()
                            .text_size(px(13.))
                            .when(current, |s| s.font_weight(FontWeight::SEMIBOLD).text_color(palette.text))
                            .when(i < at, |s| s.font_weight(FontWeight::MEDIUM).text_color(palette.text_secondary))
                            .when(i > at, |s| s.text_color(palette.text_secondary))
                            .child((*name).to_owned()),
                    )
                    .child(
                        div()
                            .truncate()
                            .text_size(px(11.))
                            .text_color(if current { palette.text_secondary } else { palette.text_tertiary })
                            .child((*hint).to_owned()),
                    ),
            )
            .children(joint)
    }))
}

const STEP_H: f32 = 50.;
const STEP_GAP: f32 = 4.;

/// Setup progress as dots, the current step drawn wider.
pub(super) fn step_dots(count: usize, at: usize, palette: &Palette) -> Div {
    div().flex().items_center().gap(px(6.)).children((0..count).map(|i| {
        let dot = div().h(px(6.)).rounded_full();
        if i == at {
            dot.w(px(20.)).bg(glass::accent_fill(palette))
        } else if i < at {
            dot.w(px(6.)).bg(palette.sky.opacity(0.6))
        } else {
            dot.w(px(6.)).bg(palette.track)
        }
    }))
}

/// A choice card: an icon on a plate, a title and description; the chosen one gets a sky edge, glow and a check.
#[allow(clippy::too_many_arguments)]
pub(super) fn choice_card(
    id: impl Into<ElementId>,
    name: impl IconSource,
    glyph_size: f32,
    title: &str,
    text: &str,
    chosen: bool,
    enabled: bool,
    palette: &Palette,
    cx: &mut Context<AlptraApp>,
    on: Act,
) -> Stateful<Div> {
    let hover = glass::card_hover(palette);
    let plate = glyph_size + 22.;
    div()
        .id(id)
        .relative()
        .flex_1()
        .min_w_0()
        .flex()
        .flex_col()
        .gap(px(8.))
        .p(px(20.))
        .rounded(px(ui::RADIUS_PANEL))
        .border_1()
        .when(chosen, |s| {
            s.bg(glass::lit(palette)).border_color(glass::focus_edge(palette)).shadow(glass::glow(palette.sky.opacity(0.28), 16.))
        })
        .when(!chosen, |s| s.bg(card_fill(palette)).border_color(glass::edge(palette)).shadow(glass::panel_depth(palette)))
        .when(!enabled, |s| s.opacity(ui::DISABLED))
        .when(enabled, |s| {
            s.cursor_pointer()
                .when(!chosen, |s| s.hover(move |s| s.bg(hover)))
                .on_click(cx.listener(move |app, _: &ClickEvent, _, cx| on(app, cx)))
        })
        .child(
            div()
                .size(px(plate))
                .mb(px(6.))
                .flex()
                .items_center()
                .justify_center()
                .rounded_full()
                .when(chosen, |s| s.bg(glass::accent_fill(palette)).shadow(glass::accent_glow(palette)).text_color(palette.on_accent))
                .when(!chosen, |s| s.bg(palette.layer).border_1().border_color(glass::hairline(palette)).text_color(palette.sky))
                .child(icon(name, glyph_size)),
        )
        .child(div().text_size(px(16.)).font_weight(FontWeight::BOLD).child(title.to_owned()))
        .child(div().text_size(px(13.)).line_height(px(20.)).text_color(palette.text_secondary).child(text.to_owned()))
        .child(
            div()
                .absolute()
                .top(px(14.))
                .right(px(14.))
                .size(px(20.))
                .flex()
                .items_center()
                .justify_center()
                .rounded_full()
                .when(chosen, |s| s.bg(palette.sky).text_color(glass::on_sky(palette)).child(icon("check", 12.)))
                .when(!chosen, |s| s.border_1().border_color(glass::edge_strong(palette))),
        )
}

/// A round plate tinted with a state's colour and soft glow, holding its icon.
pub(super) fn status_plate(name: impl IconSource, colour: Hsla, size: f32) -> Div {
    div()
        .size(px(size))
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .rounded_full()
        .bg(colour.opacity(0.15))
        .border_1()
        .border_color(colour.opacity(0.35))
        .shadow(glass::glow(colour.opacity(0.22), size * 0.3))
        .text_color(colour)
        .child(icon(name, size * 0.5))
}

/// A counter: a large figure in the channel number style over its label in spaced capitals.
pub(super) fn stat(value: String, label: &str, palette: &Palette) -> Div {
    div()
        .flex_1()
        .min_w(px(96.))
        .px(px(16.))
        .py(px(12.))
        .rounded(px(ui::RADIUS_CARD))
        .bg(palette.well)
        .border_1()
        .border_color(glass::hairline(palette))
        .flex()
        .flex_col()
        .gap(px(4.))
        .child(ui::big_number(value, 30., palette))
        .child(ui::section_heading(label, palette))
}
