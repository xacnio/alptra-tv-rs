//! Films page rendering: the splash screen, side panel with tabs and categories, toolbar, home screen featured
//! slider, shelves and category tiles, the flat grid, and the shared poster cards.

use std::rc::Rc;

use gpui::{
    div, img, linear_color_stop, linear_gradient, prelude::*, px, relative, uniform_list, AnyElement, Animation,
    AnimationExt, ClickEvent, Context, CursorStyle, Div, ElementId, FontWeight, Hsla, KeyDownEvent, MouseButton,
    MouseDownEvent, ObjectFit, ScrollHandle, SharedString, Stateful, UniformListScrollHandle, Window,
};

use super::catalogue::{self, Card, Tab};
use super::page::{Mode, Popup, Status};
use super::posters::{self, DETAIL_WIDTH, LATER, NOW, SOON};
use super::text_field::Typed;
use crate::app::glass;
use crate::app::ui::{self, icon};
use crate::app::AlptraApp;
use crate::i18n::{t, upper};
use crate::theme::Palette;

pub const CARD_W: f32 = 140.;
pub const CARD_GAP: f32 = 14.;
/// Posters are 2:3.
pub const POSTER_H: f32 = 210.;
/// Space above a card for its hover lift.
const LIFT: f32 = 6.;
/// A card row's height including the lift space and the gap below.
const CARD_ROW_H: f32 = LIFT + POSTER_H + CARD_GAP;
const CARD_R: f32 = ui::RADIUS_CONTROL;
const PAGE_PAD: f32 = 20.;
/// Poster fade-in duration once loaded.
const POSTER_FADE: std::time::Duration = std::time::Duration::from_millis(160);
/// The side panel width, also the narrowest window with room for it.
const SIDE_W: f32 = ui::SIDE_PANEL_W;
const SIDE_FROM: f32 = 880.;
/// A side panel row height, and the gap between rows.
const SIDE_ROW_H: f32 = 32.;
const SIDE_GAP: f32 = 2.;

/// Page button style.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Look {
    Standard,
    Accent,
    Ghost,
}

/// A button with an icon and a label, the style of the page's commands.
pub fn pill_button(
    id: impl Into<ElementId>,
    leading: Option<&'static str>,
    label: impl Into<SharedString>,
    look: Look,
    enabled: bool,
    palette: &Palette,
) -> Stateful<Div> {
    let kind = match look {
        Look::Accent => ui::ButtonKind::Primary,
        Look::Standard => ui::ButtonKind::Secondary,
        Look::Ghost => ui::ButtonKind::Ghost,
    };
    let label: SharedString = label.into();
    let bare = label.is_empty();
    ui::button(id, label, kind, leading, palette)
        .when(look == Look::Accent && enabled, |s| s.shadow(glass::accent_glow(palette)))
        .when(bare, |s| s.px(px(9.)))
        .when(!enabled, |s| s.opacity(ui::DISABLED).cursor_default())
}

/// The page background: opaque, since it covers the window.
pub fn page_ground(palette: &Palette) -> Hsla {
    glass::page_ground(palette).alpha(1.)
}

/// A round navy glass button over an image, for the slider and shelves.
fn stepper(id: impl Into<ElementId>, name: &'static str, size: f32) -> Stateful<Div> {
    let sky = Palette::picture().sky;
    div()
        .id(id)
        .size(px(size))
        .rounded_full()
        .bg(glass::over_picture())
        .border_1()
        .border_color(glass::picture_edge())
        .shadow(glass::panel_depth(&Palette::picture()))
        .flex()
        .items_center()
        .justify_center()
        .text_color(glass::ink(0.9))
        .cursor_pointer()
        .hover(move |s| s.border_color(sky.opacity(0.6)).text_color(sky))
        .child(icon(name, 16.))
}

/// A section label: small sky capitals, an optional count, and a hairline to the end.
pub(super) fn section_label(name: Option<&'static str>, title: &str, count: Option<String>, palette: &Palette) -> Div {
    div()
        .flex()
        .items_center()
        .gap(px(10.))
        .min_w_0()
        .child(
            div()
                .flex_none()
                .max_w(relative(0.7))
                .flex()
                .items_center()
                .gap(px(7.))
                .text_color(palette.sky)
                .when_some(name, |s, name| s.child(icon(name, 12.)))
                .child(div().min_w_0().truncate().text_size(px(11.5)).font_weight(FontWeight::EXTRA_BOLD).child(upper(title))),
        )
        .when_some(count.filter(|c| !c.is_empty()), |s, count| {
            s.child(
                ui::tabular(div())
                    .flex_none()
                    .text_size(px(11.5))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(palette.text_tertiary)
                    .child(count),
            )
        })
        .child(div().flex_1().min_w(px(12.)).h(px(1.)).bg(glass::hairline(palette)))
}

/// A side panel row: an icon, the name, and a faint count at the end.
fn side_row(
    id: impl Into<ElementId>,
    leading: Option<&'static str>,
    label: impl Into<SharedString>,
    count: Option<usize>,
    selected: bool,
    palette: &Palette,
) -> Stateful<Div> {
    ui::list_row(id, selected, palette)
        .flex_none()
        .h(px(SIDE_ROW_H))
        .pl(px(12.))
        .pr(px(10.))
        .gap(px(10.))
        .text_size(px(13.))
        .when_some(leading, |s, name| {
            s.child(icon(name, 14.).text_color(if selected { palette.sky } else { palette.text_tertiary }))
        })
        .child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .font_weight(if selected { FontWeight::BOLD } else { FontWeight::MEDIUM })
                .text_color(if selected { palette.text } else { palette.text_secondary })
                .child(label.into()),
        )
        .when_some(count, |s, count| {
            s.child(
                ui::tabular(div())
                    .flex_none()
                    .text_size(px(11.5))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(if selected { palette.text_secondary } else { palette.text_tertiary })
                    .child(count.to_string()),
            )
        })
}

/// Which page text box.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Field {
    Search,
    FromYear,
    ToYear,
    DialogName,
}

/// How close a scrolled section is to the screen, from its position in the last frame.
fn nearness(scroll: &ScrollHandle, index: usize) -> u8 {
    let Some(item) = scroll.bounds_for_item(index) else { return SOON };
    let view = scroll.bounds();
    let shift = f32::from(scroll.offset().y);
    posters::nearness(
        f32::from(item.top()) + shift,
        f32::from(item.bottom()) + shift,
        f32::from(view.top()),
        f32::from(view.bottom()),
    )
}

/// Whether the window has room for the side panel.
fn docked(window: &Window) -> bool {
    f32::from(window.viewport_size().width) >= SIDE_FROM
}

/// Width available to the shelves and the grid.
fn content_width(window: &Window) -> f32 {
    let side = if docked(window) { SIDE_W } else { 0. };
    f32::from(window.viewport_size().width) - side - 2. * PAGE_PAD - 12.
}

/// Width of a home section: the main column inside the page padding.
fn home_width(window: &Window) -> f32 {
    let side = if docked(window) { SIDE_W } else { 0. };
    f32::from(window.viewport_size().width) - side - 2. * PAGE_PAD
}

/// Last height of a home section far out of view, so a placeholder keeps its place; None when it is near, not
/// measured yet, or (with `width`) measured at another width.
fn far_height(scroll: &ScrollHandle, index: usize, rank: u8, width: Option<f32>) -> Option<f32> {
    if rank != LATER {
        return None;
    }
    let bounds = scroll.bounds_for_item(index)?;
    if width.is_some_and(|w| (f32::from(bounds.size.width) - w).abs() > 0.5) {
        return None;
    }
    Some(f32::from(bounds.size.height))
}

/// An empty placeholder for a section out of view.
fn placeholder(height: f32) -> AnyElement {
    div().flex_none().h(px(height)).into_any_element()
}

impl AlptraApp {
    pub(super) fn vod_page_view(&mut self, palette: &Palette, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        self.vod.posters.next_frame(window.scale_factor());
        let Some(page) = self.vod.page.as_ref() else { return div().into_any_element() };
        let focus = page.focus.clone();
        let status = page.status;
        let mut root = div()
            .id("vod-page")
            .absolute()
            .inset_0()
            .bg(page_ground(palette))
            .text_color(palette.text)
            .flex()
            .flex_col()
            .track_focus(&focus)
            .on_key_down(cx.listener(Self::vod_page_key))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|app, _: &MouseDownEvent, window, cx| {
                    if let Some(page) = &app.vod.page {
                        window.focus(&page.focus);
                    }
                    cx.stop_propagation();
                }),
            );
        root = match status {
            Status::Loading => root.child(self.vod_splash(palette)),
            Status::Failed => root.child(self.vod_failed(palette, cx)),
            Status::Ready => {
                let docked = docked(window);
                let main = if self.vod.page.as_ref().is_some_and(|p| p.detail.is_some()) {
                    self.vod_detail_view(palette, window, cx)
                } else {
                    let toolbar = self.vod_toolbar(docked, palette, window, cx);
                    let body = if self.vod.page.as_ref().is_some_and(|p| p.mode == Mode::Home) {
                        self.vod_home(palette, window, cx)
                    } else {
                        self.vod_grid_panel(palette, window, cx)
                    };
                    div().flex_1().min_h_0().flex().flex_col().child(toolbar).child(body).into_any_element()
                };
                let side = docked.then(|| self.vod_side(palette, cx));
                root.child(
                    div()
                        .flex_1()
                        .min_h_0()
                        .flex()
                        .children(side)
                        .child(div().flex_1().min_w_0().min_h_0().flex().flex_col().child(main)),
                )
            }
        };
        root.children(self.vod_popup_layer(palette, window, cx)).children(self.vod_dialog_layer(palette, window, cx)).into_any_element()
    }

    fn vod_page_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let keystroke = &event.keystroke;
        match keystroke.key.as_str() {
            "escape" => {
                if !self.vod_try_go_back(window, cx) {
                    self.vod_set_page_visible(false, true, cx);
                }
            }
            // Focus the search box, as its hint says.
            "f" if keystroke.modifiers.control => {
                let page = self.vod.page.as_ref().filter(|p| p.status == Status::Ready && p.detail.is_none() && p.dialog.is_none());
                if let Some(page) = page {
                    window.focus(&page.search.focus);
                    cx.notify();
                }
            }
            // Handled by the window: full screen.
            "f11" => return,
            _ => {}
        }
        cx.stop_propagation();
    }

    /// Closes a film or series screen so a side panel choice can show what it chose.
    fn vod_close_detail(&mut self) {
        if let Some(page) = self.vod_page() {
            page.detail = None;
        }
    }

    // --- splash screen and errors ---

    fn vod_splash(&self, palette: &Palette) -> AnyElement {
        // A spinner while the catalogue loads.
        let ring = ui::spinner("vod-splash-ring", 76., 4., palette.sky, palette.track);
        div()
            .flex_1()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap(px(12.))
            .child(
                div()
                    .relative()
                    .size(px(76.))
                    .child(ring)
                    .child(
                        div()
                            .absolute()
                            .top(px(14.))
                            .left(px(14.))
                            .right(px(14.))
                            .bottom(px(14.))
                            .rounded_full()
                            .bg(glass::accent_fill(palette))
                            .shadow(glass::accent_glow(palette))
                            .flex()
                            .items_center()
                            .justify_center()
                            .text_color(palette.on_accent)
                            .child(icon("film", 22.)),
                    ),
            )
            .child(div().mt(px(8.)).text_size(px(18.)).font_weight(FontWeight::EXTRA_BOLD).child(t("Films and series")))
            .child(div().text_size(px(13.)).text_color(palette.text_secondary).child(t("Reading the catalogue...")))
            .into_any_element()
    }

    fn vod_failed(&self, palette: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let critical = ui::critical(palette);
        div()
            .flex_1()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap(px(14.))
            .child(
                div()
                    .size(px(56.))
                    .rounded_full()
                    .bg(critical.opacity(0.12))
                    .border_1()
                    .border_color(critical.opacity(0.35))
                    .shadow(glass::glow(critical.opacity(0.25), 14.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_color(critical)
                    .child(icon("circle-alert", 24.)),
            )
            .child(div().max_w(px(360.)).text_size(px(13.)).text_color(palette.text_secondary).child(t("The catalogue could not be read.")))
            .child(
                pill_button("vod-retry", Some("rotate-ccw"), t("Try again"), Look::Standard, true, palette)
                    .on_click(cx.listener(|app, _: &ClickEvent, _, cx| app.vod_load_page(cx))),
            )
            .into_any_element()
    }

    // --- side panel ---

    /// Docked on the left: name and count, Movies and Series, home, all titles, categories with counts, and the
    /// channel commands at the bottom.
    fn vod_side(&mut self, palette: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let Some(page) = self.vod.page.as_ref() else { return div().into_any_element() };
        let Some(data) = page.data.as_ref() else { return div().into_any_element() };
        let (tab, mode, browsing) = (page.tab, page.mode, page.detail.is_none());
        let total = if tab == Tab::Movies { data.catalogue.movies.len() } else { data.catalogue.series.len() };
        let chosen = page.category.clone();
        let category_count = page.categories.len();
        let selecting = page.selection.is_some();

        let tab_chip = |id: &'static str, name: &'static str, label: &'static str, which: Tab, cx: &mut Context<Self>| {
            ui::tab_chip(id, Some(name), t(label), tab == which, palette).on_click(cx.listener(move |app, _: &ClickEvent, _, cx| {
                app.vod_close_detail();
                app.vod_set_tab(which, cx);
            }))
        };
        let head = div()
            .flex_none()
            .px(px(14.))
            .pt(px(14.))
            .pb(px(10.))
            .flex()
            .items_center()
            .justify_between()
            .gap(px(8.))
            .child(ui::panel_title(t("Films and series")))
            .child(
                ui::tabular(div())
                    .flex_none()
                    .text_size(px(12.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(palette.text_tertiary)
                    .child(total.to_string()),
            );
        let tabs = div()
            .flex_none()
            .px(px(14.))
            .pb(px(10.))
            .flex()
            .gap(px(4.))
            .child(tab_chip("vod-tab-movies", "film", "Movies", Tab::Movies, cx))
            .child(tab_chip("vod-tab-series", "tv", "Series", Tab::Series, cx));

        let side_scroll = self.vod.page.as_ref().map(|p| p.side_scroll.clone()).unwrap_or_default();
        let mut list = ui::scroll_column("vod-side-list", &side_scroll)
            .pl(px(8.))
            .pr(px(2.))
            .pb(px(16.))
            .gap(px(SIDE_GAP))
            .child(
                side_row("vod-side-home", Some("home"), t("Home"), None, browsing && mode == Mode::Home, palette).on_click(
                    cx.listener(|app, _: &ClickEvent, _, cx| {
                        app.vod_close_detail();
                        app.vod_go_home(cx);
                    }),
                ),
            )
            .child(
                side_row(
                    "vod-side-all",
                    Some("layout-grid"),
                    t("All categories"),
                    Some(total),
                    browsing && mode == Mode::Grid && chosen.is_empty(),
                    palette,
                )
                .on_click(cx.listener(|app, _: &ClickEvent, _, cx| {
                    app.vod_close_detail();
                    app.vod_open_category(String::new(), cx);
                })),
            );
        if category_count > 0 {
            list = list.child(
                div()
                    .flex_none()
                    .px(px(12.))
                    .pt(px(12.))
                    .pb(px(4.))
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(ui::section_heading(t("Categories"), palette))
                    .child(
                        ui::tabular(div()).text_size(px(11.)).text_color(palette.text_tertiary).child(category_count.to_string()),
                    ),
            );
            // Only rows near the viewport are built; the heading (third child) marks where they begin.
            let start = side_scroll.bounds_for_item(2).map(|heading| heading.bottom() + px(SIDE_GAP));
            let shown = ui::rows_in_view(&side_scroll, start, category_count, SIDE_ROW_H + SIDE_GAP, 60);
            let rows = ui::rows_with_room(shown, category_count, SIDE_ROW_H, SIDE_GAP, |index| {
                let (name, count) = &page.categories[index];
                let selected = browsing && mode == Mode::Grid && *name == chosen;
                let open = name.clone();
                side_row(("vod-side-category", index), None, name.clone(), Some(*count), selected, palette)
                    .on_click(cx.listener(move |app, _: &ClickEvent, _, cx| {
                        app.vod_close_detail();
                        app.vod_open_category(open.clone(), cx);
                    }))
                    .into_any_element()
            });
            list = list.children(rows);
        }

        let foot = (tab == Tab::Movies).then(|| {
            div()
                .flex_none()
                .p(px(8.))
                .border_t_1()
                .border_color(glass::hairline(palette))
                .flex()
                .flex_col()
                .gap(px(2.))
                .child(side_row("vod-select", Some("list-plus"), t("Create a channel"), None, selecting, palette).on_click(
                    cx.listener(|app, _: &ClickEvent, _, cx| {
                        app.vod_close_detail();
                        app.vod_toggle_selection(cx);
                    }),
                ))
                .child(
                    side_row("vod-movie-channels", Some("clapperboard"), t("Movie channels"), None, false, palette)
                        .on_click(cx.listener(|app, _: &ClickEvent, _, cx| app.vod_show_movie_channels(cx))),
                )
        });

        ui::side_panel(palette)
            .id("vod-side")
            .w(px(SIDE_W))
            .flex_none()
            .h_full()
            .flex()
            .flex_col()
            .child(head)
            .child(tabs)
            .child(ui::scroll_row(list, ui::scrollbar("vod-side-bar", &side_scroll, palette)).flex_1())
            .children(foot)
            .into_any_element()
    }

    // --- toolbar ---

    /// Above the shelves or grid: what is shown and its count, the view, advanced search and the search box.
    /// Without room for the side panel, also the tabs, category and channel commands.
    fn vod_toolbar(&mut self, docked: bool, palette: &Palette, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let Some(page) = self.vod.page.as_ref() else { return div().into_any_element() };
        let (tab, mode, advanced) = (page.tab, page.mode, page.advanced.is_some());
        let selecting = page.selection.is_some();
        let count = page.count_text();
        let narrowed = !page.category.is_empty();
        let category = if narrowed { page.category.clone() } else { t("All categories").to_owned() };
        let (heading_icon, heading) = match mode {
            Mode::Home => (if tab == Tab::Movies { "film" } else { "tv" }, t(if tab == Tab::Movies { "Movies" } else { "Series" }).to_owned()),
            Mode::Grid if !page.query.is_empty() => ("search", format!("\u{201c}{}\u{201d}", page.query)),
            Mode::Grid if narrowed => ("filter", page.category.clone()),
            Mode::Grid => ("layout-grid", t("All categories").to_owned()),
        };
        let can_clear = mode == Mode::Grid && page.query.is_empty() && narrowed && !advanced;

        let title = div()
            .flex_1()
            .min_w_0()
            .flex()
            .items_center()
            .gap(px(10.))
            .child(icon(heading_icon, 16.).text_color(palette.sky))
            .child(div().min_w_0().truncate().text_size(px(ui::PAGE_TITLE)).font_weight(FontWeight::EXTRA_BOLD).child(heading))
            .when(!count.is_empty(), |s| {
                s.child(
                    ui::tabular(div())
                        .flex_none()
                        .text_size(px(12.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(palette.text_tertiary)
                        .child(count),
                )
            })
            .when(can_clear, |s| {
                let weak = cx.entity().downgrade();
                s.child(ui::icon_button(
                    "vod-clear-category",
                    "x",
                    13.,
                    26.,
                    26.,
                    Some(t("All categories").to_owned()),
                    palette,
                    move |_, _, cx| {
                        let _ = weak.update(cx, |app, cx| app.vod_show_grid(String::new(), cx));
                    },
                ))
            });

        let mut bar = div().flex_none().px(px(PAGE_PAD)).pt(px(14.)).pb(px(12.)).flex().items_center().gap(px(10.));
        if !docked {
            let tab_segment = |id: &'static str, name: &'static str, label: &'static str, which: Tab, cx: &mut Context<Self>| {
                ui::segment(id, Some(name), Some(t(label).into()), tab == which, palette)
                    .on_click(cx.listener(move |app, _: &ClickEvent, _, cx| app.vod_set_tab(which, cx)))
            };
            bar = bar.child(
                ui::segmented(palette)
                    .flex_none()
                    .child(tab_segment("vod-tab-movies", "film", "Movies", Tab::Movies, cx))
                    .child(tab_segment("vod-tab-series", "tv", "Series", Tab::Series, cx)),
            );
        }
        bar = bar.child(title);
        if !docked && mode == Mode::Grid && !advanced {
            bar = bar.child(
                ui::filter_chip("vod-category", category, narrowed, palette)
                    .h(px(32.))
                    .px(px(12.))
                    .gap(px(6.))
                    .max_w(px(200.))
                    .overflow_hidden()
                    .text_size(px(13.))
                    .child(icon("chevron-down", 12.))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|app, event: &MouseDownEvent, _, cx| {
                            if let Some(page) = app.vod_page() {
                                page.popup = Some(Popup::Category(event.position));
                            }
                            cx.notify();
                            cx.stop_propagation();
                        }),
                    ),
            );
        }
        if !docked && tab == Tab::Movies {
            bar = bar
                .child(
                    ui::bar_button("vod-select", "list-plus", 16., selecting, palette)
                        .tooltip(ui::tip(t("Create a channel"), *palette))
                        .on_click(cx.listener(|app, _: &ClickEvent, _, cx| app.vod_toggle_selection(cx))),
                )
                .child(
                    ui::bar_button("vod-movie-channels", "clapperboard", 16., false, palette)
                        .tooltip(ui::tip(t("Movie channels"), *palette))
                        .on_click(cx.listener(|app, _: &ClickEvent, _, cx| app.vod_show_movie_channels(cx))),
                );
        }
        let view = ui::segmented(palette)
            .flex_none()
            .child(
                ui::segment("vod-view-home", Some("home"), None, mode == Mode::Home, palette)
                    .tooltip(ui::tip(t("Home"), *palette))
                    .on_click(cx.listener(|app, _: &ClickEvent, _, cx| app.vod_go_home(cx))),
            )
            .child(
                ui::segment("vod-view-grid", Some("layout-grid"), None, mode == Mode::Grid, palette)
                    .tooltip(ui::tip(t("All categories"), *palette))
                    .on_click(cx.listener(|app, _: &ClickEvent, _, cx| {
                        if app.vod.page.as_ref().is_some_and(|p| p.mode != Mode::Grid) {
                            app.vod_open_category(String::new(), cx);
                        }
                    })),
            );
        let lit = (glass::tint(palette), glass::lit_edge(palette), palette.focus);
        bar = bar
            .child(view)
            .child(
                ui::button("vod-advanced", t("Detailed search"), ui::ButtonKind::Secondary, Some("sliders"), palette)
                    .when(advanced, |s| s.bg(lit.0).border_color(lit.1).text_color(lit.2))
                    .on_click(cx.listener(|app, _: &ClickEvent, _, cx| app.vod_open_advanced(cx))),
            )
            .child(self.vod_field(Field::Search, t("Search"), Some("search"), Some(if docked { 240. } else { 200. }), palette, window, cx));
        bar.into_any_element()
    }

    // --- text boxes ---

    pub(super) fn vod_field_mut(&mut self, which: Field) -> Option<&mut super::text_field::TextField> {
        let page = self.vod.page.as_mut()?;
        match which {
            Field::Search => Some(&mut page.search),
            Field::FromYear => page.advanced.as_mut().map(|a| &mut a.from),
            Field::ToYear => page.advanced.as_mut().map(|a| &mut a.to),
            Field::DialogName => match page.dialog.as_mut()? {
                super::page::Dialog::ChannelName(name) => Some(name),
                super::page::Dialog::SeriesChannel { name, .. } => Some(name),
                super::page::Dialog::MovieChannels(_) => None,
            },
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn vod_field(
        &mut self,
        which: Field,
        placeholder: &str,
        glyph: Option<&'static str>,
        width: Option<f32>,
        palette: &Palette,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(field) = self.vod_field_mut(which) else { return div().into_any_element() };
        let id: &'static str = match which {
            Field::Search => "vod-search",
            Field::FromYear => "vod-from-year",
            Field::ToYear => "vod-to-year",
            Field::DialogName => "vod-dialog-name",
        };
        // The search box's shortcut hint, while it is empty and unfocused.
        let hint = which == Field::Search && field.text.is_empty() && !field.focus.is_focused(window);
        field
            .view(placeholder, glyph, palette, window)
            .when(hint, |s| s.child(ui::kbd("Ctrl F", palette)))
            .id(id)
            .when_some(width, |s, w| s.w(px(w)).flex_none())
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |app, _: &MouseDownEvent, window, cx| {
                    if let Some(field) = app.vod_field_mut(which) {
                        window.focus(&field.focus);
                    }
                    cx.stop_propagation();
                }),
            )
            .on_key_down(cx.listener(move |app, event: &KeyDownEvent, window, cx| {
                let Some(field) = app.vod_field_mut(which) else { return };
                let typed = field.key(event);
                match typed {
                    Typed::Changed => {
                        match which {
                            Field::Search => app.vod_search_changed(cx),
                            Field::FromYear | Field::ToYear => app.vod_apply_filter(cx),
                            Field::DialogName => cx.notify(),
                        }
                        cx.stop_propagation();
                    }
                    Typed::Enter => {
                        if which == Field::DialogName {
                            app.vod_confirm_dialog(window, cx);
                        }
                        cx.stop_propagation();
                    }
                    // Escape and window keys pass through to the page.
                    Typed::Escape | Typed::Passed => {}
                    Typed::Kept => cx.stop_propagation(),
                }
            }))
            .into_any_element()
    }

    // --- home screen ---

    fn vod_home(&mut self, palette: &Palette, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let Some(page) = self.vod.page.as_ref() else { return div().into_any_element() };
        // Nothing to shelve: show a status message rather than an empty page.
        if self.vod_catalogue_empty() {
            let glyph = if crate::app::iptv_updates::refreshing() { "refresh" } else { "film" };
            return div()
                .flex_1()
                .min_h_0()
                .flex()
                .items_center()
                .justify_center()
                .child(ui::empty_state(glyph, self.vod_empty_text(), palette).max_w(px(420.)))
                .into_any_element();
        }
        let scroll = page.home_scroll.clone();
        let shelf_count = page.shelves.len();
        let has_tiles = !page.tiles.is_empty();
        let viewport = content_width(window);
        // Sections are the scroll element's direct children, so the last frame gives each one's position. A section
        // more than a screen away is an empty placeholder of its last height; its posters are still requested as far.
        let has_hero = self.vod.page.as_ref().is_some_and(|p| p.data.is_some() && p.hero.get(p.hero_index).is_some());
        let total = usize::from(has_hero) + shelf_count + usize::from(has_tiles);
        let last = total.saturating_sub(1);
        let wrap = |at: usize, section: AnyElement| {
            div()
                .flex()
                .flex_col()
                .when(at > 0, |s| s.pt(px(24.)))
                .when(at == last, |s| s.pb(px(PAGE_PAD)))
                .child(section)
                .into_any_element()
        };
        let mut sections: Vec<AnyElement> = Vec::with_capacity(total);
        if has_hero {
            let hero = self.vod_hero(nearness(&scroll, 0), palette, cx).unwrap_or_else(|| div().into_any_element());
            sections.push(wrap(0, hero));
        }
        for index in 0..shelf_count {
            let at = sections.len();
            let rank = nearness(&scroll, at);
            sections.push(match far_height(&scroll, at, rank, None) {
                Some(height) => {
                    self.vod_shelf_posters_ahead(index);
                    placeholder(height)
                }
                None => wrap(at, self.vod_shelf(index, rank, viewport, palette, cx)),
            });
        }
        if has_tiles {
            let at = sections.len();
            let rank = nearness(&scroll, at);
            // Tiles wrap, so their height only holds at the width it was measured at.
            sections.push(match far_height(&scroll, at, rank, Some(home_width(window))) {
                Some(height) => {
                    self.vod_tile_posters_ahead();
                    placeholder(height)
                }
                None => wrap(at, self.vod_category_tiles(rank, palette, cx)),
            });
        }
        // Sections stay the scroll element's direct children; the scrollbar sits in the page's right padding.
        let scroller = div()
            .id("vod-home")
            .flex_1()
            .min_h_0()
            .px(px(PAGE_PAD))
            .overflow_y_scroll()
            .track_scroll(&scroll)
            .children(sections);
        div()
            .relative()
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            .child(scroller)
            .child(ui::scrollbar("vod-home-bar", &scroll, palette).absolute().top_0().bottom_0().right(px(4.)))
            .into_any_element()
    }

    fn vod_hero(&mut self, rank: u8, palette: &Palette, cx: &mut Context<Self>) -> Option<AnyElement> {
        let page = self.vod.page.as_ref()?;
        let data = page.data.as_ref()?;
        let card = page.hero.get(page.hero_index)?.clone();
        let others: Vec<String> = page.hero.iter().map(|c| c.poster_url(&data.catalogue).to_owned()).collect();
        let (count, index, tab) = (page.hero.len(), page.hero_index, page.tab);
        let catalogue = data.catalogue.clone();
        let caption = card.caption(&catalogue, &data.ratings, data.show_unverified);
        let title = card.title(&catalogue).to_owned();
        let description = card.description(&catalogue).to_owned();
        let poster = self.vod.posters.want(card.poster_url(&catalogue), DETAIL_WIDTH, rank);
        // Preload the next slides' posters so each is ready when its turn comes.
        for url in others {
            self.vod.posters.want(&url, DETAIL_WIDTH, rank.max(SOON));
        }
        let is_movie = matches!(card, Card::Movie(_));
        let white = glass::ink(1.);
        let soft = glass::ink(0.74);
        let on_picture = palette.on_picture();
        let sky = on_picture.sky;
        let radius = px(ui::RADIUS_PANEL);
        let mut text = div()
            .absolute()
            .left(px(64.))
            .right(px(64.))
            .bottom(px(34.))
            .max_w(px(620.))
            .flex()
            .flex_col()
            .gap(px(9.))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(7.))
                    .text_size(px(11.))
                    .font_weight(FontWeight::EXTRA_BOLD)
                    .text_color(sky)
                    .child(icon("sparkles", 12.))
                    .child(upper(if tab == Tab::Movies { t("Random films") } else { t("Random series") })),
            )
            .child(div().text_size(px(32.)).line_height(px(38.)).font_weight(FontWeight::EXTRA_BOLD).text_color(white).line_clamp(2).child(title));
        if !caption.is_empty() {
            text = text.child(ui::tabular(div()).text_size(px(13.)).font_weight(FontWeight::SEMIBOLD).text_color(soft).child(caption));
        }
        if !description.is_empty() {
            text = text.child(div().text_size(px(13.5)).line_height(px(21.)).text_color(soft).line_clamp(3).child(description));
        }
        let play = card.clone();
        text = text.child(
            div().mt(px(6.)).flex().child(
                ui::button(
                    "vod-hero-play",
                    if is_movie { t("Play") } else { t("Episodes") },
                    ui::ButtonKind::Primary,
                    Some(if is_movie { "play" } else { "list" }),
                    &on_picture,
                )
                .h(px(40.))
                .px(px(22.))
                .text_size(px(14.))
                .font_weight(FontWeight::BOLD)
                .shadow(glass::accent_glow(&on_picture))
                .on_click(cx.listener(move |app, _: &ClickEvent, _, cx| app.vod_activate(play.clone(), cx))),
            ),
        );
        let dots = div().absolute().bottom(px(14.)).left_0().right_0().flex().justify_center().items_center().gap(px(6.)).children(
            (0..count).map(|i| {
                let on = i == index;
                div()
                    .h(px(4.))
                    .w(px(if on { 18. } else { 6. }))
                    .rounded_full()
                    .bg(if on { sky } else { glass::ink(0.3) })
                    .when(on, |s| s.shadow(glass::glow(sky.opacity(0.8), 6.)))
            }),
        );
        let hero = div()
            .id("vod-hero")
            .relative()
            .h(px(330.))
            .rounded(radius)
            .overflow_hidden()
            .bg(glass::stage_ground(palette))
            .shadow(glass::panel_depth(palette))
            .children(poster.map(|image| {
                img(image).absolute().inset_0().size_full().rounded(radius).object_fit(ObjectFit::Cover).with_animation(
                    ("vod-hero-poster", index),
                    Animation::new(POSTER_FADE),
                    |img, delta| img.opacity(delta),
                )
            }))
            // Navy from the left under the text, and a shade at the bottom.
            .child(div().absolute().inset_0().rounded(radius).bg(linear_gradient(
                90.,
                linear_color_stop(glass::picture_fade(0.94), 0.),
                linear_color_stop(glass::picture_fade(0.1), 1.),
            )))
            .child(div().absolute().inset_0().rounded(radius).bg(linear_gradient(
                180.,
                linear_color_stop(glass::picture_fade(0.), 0.45),
                linear_color_stop(glass::picture_fade(0.7), 1.),
            )))
            .child(div().absolute().inset_0().rounded(radius).border_1().border_color(glass::picture_edge()))
            .child(text)
            .child(dots)
            .on_hover(cx.listener(|app, hovered: &bool, _, _| {
                if let Some(page) = app.vod_page() {
                    page.hero_hovered = *hovered;
                }
            }))
            .when(count > 1, |s| {
                s.child(
                    div().absolute().left(px(14.)).top(px(147.)).child(
                        stepper("vod-hero-left", "chevron-left", 36.)
                            .on_click(cx.listener(|app, _: &ClickEvent, _, cx| app.vod_hero_step(-1, cx))),
                    ),
                )
                .child(
                    div().absolute().right(px(14.)).top(px(147.)).child(
                        stepper("vod-hero-right", "chevron-right", 36.)
                            .on_click(cx.listener(|app, _: &ClickEvent, _, cx| app.vod_hero_step(1, cx))),
                    ),
                )
            });
        Some(div().pt(px(2.)).child(hero).into_any_element())
    }

    fn vod_shelf(&mut self, index: usize, rank: u8, viewport: f32, palette: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let Some(page) = self.vod.page.as_ref() else { return div().into_any_element() };
        let Some(shelf) = page.shelves.get(index) else { return div().into_any_element() };
        let (title, category, cards) = (shelf.title.clone(), shelf.category.clone(), shelf.cards.clone());
        let watching = matches!(cards.first(), Some(Card::Continue(_)));
        let row_width = cards.len() as f32 * (CARD_W + CARD_GAP);
        let max = (row_width - viewport).max(0.);
        let offset = page.shelf_offsets.get(index).copied().unwrap_or(0.).clamp(0., max);
        let step = (viewport - 140.).max(140.);
        // "Continue watching" counts its entries; a category shelf is a sample, so the full count is shown.
        let count = if watching {
            Some(cards.len().to_string())
        } else {
            page.category_sizes.get(&category).filter(|_| !category.is_empty()).map(usize::to_string)
        };
        let sky = palette.sky;
        let more = div()
            .id(("vod-more", index))
            .flex_none()
            .h(px(24.))
            .px(px(6.))
            .flex()
            .items_center()
            .gap(px(3.))
            .rounded(px(ui::RADIUS_CHIP))
            .text_size(px(12.))
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(palette.text_secondary)
            .cursor_pointer()
            .hover(move |s| s.text_color(sky))
            .child(t("More"))
            .child(icon("chevron-right", 12.))
            .on_click(cx.listener(move |app, _: &ClickEvent, _, cx| app.vod_open_category(category.clone(), cx)));
        let header = div()
            .flex()
            .items_center()
            .gap(px(10.))
            .child(section_label(watching.then_some("history"), &title, count, palette).flex_1())
            .child(more);
        let mut row = div().absolute().top_0().left(px(-offset)).flex();
        for (at, card) in cards.into_iter().enumerate() {
            let left = at as f32 * (CARD_W + CARD_GAP) - offset;
            let rank = rank.max(posters::nearness(left, left + CARD_W, 0., viewport));
            if rank == LATER {
                // A screen or more to the side: its space kept, its poster still requested.
                self.vod_poster_ahead(&card);
                row = row.child(div().flex_none().w(px(CARD_W)).mr(px(CARD_GAP)).h(px(CARD_ROW_H)));
                continue;
            }
            row = row.child(self.vod_card(("card", at), card, rank, palette, cx));
        }
        let shift = move |delta: f32| {
            move |app: &mut AlptraApp, _: &ClickEvent, _: &mut Window, cx: &mut Context<AlptraApp>| {
                if let Some(slot) = app.vod_page().and_then(|p| p.shelf_offsets.get_mut(index)) {
                    *slot = (*slot + delta).clamp(0., max);
                }
                cx.notify();
            }
        };
        let stepper_top = LIFT + (POSTER_H - 36.) / 2.;
        let rail = div()
            .id(("vod-rail", index))
            .relative()
            .h(px(CARD_ROW_H))
            .child(div().absolute().inset_0().overflow_hidden().child(row))
            .when(offset > 1., |s| {
                s.child(
                    div().absolute().left(px(-12.)).top(px(stepper_top)).child(
                        stepper(("vod-rail-left", index), "chevron-left", 36.).on_click(cx.listener(shift(-step))),
                    ),
                )
            })
            .when(offset < max - 1., |s| {
                s.child(
                    div().absolute().right(px(-12.)).top(px(stepper_top)).child(
                        stepper(("vod-rail-right", index), "chevron-right", 36.).on_click(cx.listener(shift(step))),
                    ),
                )
            });
        div().id(("vod-shelf", index)).flex().flex_col().gap(px(4.)).child(header).child(rail).into_any_element()
    }

    /// A shelf out of view: requests its posters as far away, as when drawn there.
    fn vod_shelf_posters_ahead(&mut self, index: usize) {
        let Some(page) = self.vod.page.as_ref() else { return };
        let (Some(shelf), Some(data)) = (page.shelves.get(index), page.data.as_ref()) else { return };
        let width = self.vod.posters.card_width();
        for card in &shelf.cards {
            self.vod.posters.want(card.poster_url(&data.catalogue), width, LATER);
        }
    }

    /// A card not built: requests its poster as far away.
    fn vod_poster_ahead(&mut self, card: &Card) {
        let Some(data) = self.vod.page.as_ref().and_then(|p| p.data.as_ref()) else { return };
        let width = self.vod.posters.card_width();
        self.vod.posters.want(card.poster_url(&data.catalogue), width, LATER);
    }

    /// Category tiles out of view: requests their posters as far away.
    fn vod_tile_posters_ahead(&mut self) {
        let Some(page) = self.vod.page.as_ref() else { return };
        let width = self.vod.posters.card_width();
        for tile in &page.tiles {
            for url in &tile.posters {
                self.vod.posters.want(url, width, LATER);
            }
        }
    }

    fn vod_category_tiles(&mut self, rank: u8, palette: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let Some(page) = self.vod.page.as_ref() else { return div().into_any_element() };
        let tiles = page.tiles.clone();
        let count = tiles.len().to_string();
        let sky = palette.sky;
        let radius = px(ui::RADIUS_CARD);
        let mut wrap = div().flex().flex_wrap().gap(px(14.)).pt(px(LIFT));
        for (index, tile) in tiles.into_iter().enumerate() {
            let width = self.vod.posters.card_width();
            let posters: Vec<Option<_>> = tile.posters.iter().map(|url| self.vod.posters.want(url, width, rank)).collect();
            let name = tile.name.clone();
            let mosaic = div().absolute().inset_0().flex().flex_wrap().children(posters.into_iter().enumerate().map(|(at, poster)| {
                div().w(relative(0.5)).h(relative(0.5)).bg(ui::alt_fill(palette)).children(poster.map(|image| {
                    img(image).size_full().object_fit(ObjectFit::Cover).with_animation(
                        ("vod-tile-poster", at),
                        Animation::new(POSTER_FADE),
                        |img, delta| img.opacity(delta),
                    )
                }))
            }));
            let group: SharedString = format!("vod-tile-{index}").into();
            wrap = wrap.child(
                div()
                    .id(("vod-tile", index))
                    .group(group.clone())
                    .relative()
                    .w(px(176.))
                    .h(px(240.))
                    .cursor_pointer()
                    .child(
                        div()
                            .absolute()
                            .inset_0()
                            .rounded(radius)
                            .overflow_hidden()
                            .bg(glass::card(palette))
                            .shadow(glass::panel_depth(palette))
                            .group_hover(group.clone(), move |s| {
                                s.top(px(-LIFT / 2.)).bottom(px(LIFT / 2.)).shadow(glass::glow(sky.opacity(0.3), 14.))
                            })
                            .child(mosaic)
                            .child(div().absolute().inset_0().bg(linear_gradient(
                                180.,
                                linear_color_stop(glass::picture_fade(0.), 0.3),
                                linear_color_stop(glass::picture_fade(0.92), 1.),
                            )))
                            .child(
                                div()
                                    .absolute()
                                    .left(px(12.))
                                    .right(px(12.))
                                    .bottom(px(12.))
                                    .flex()
                                    .flex_col()
                                    .gap(px(3.))
                                    .child(
                                        div()
                                            .text_size(px(14.))
                                            .text_color(glass::ink(1.))
                                            .font_weight(FontWeight::EXTRA_BOLD)
                                            .line_clamp(2)
                                            .child(tile.name),
                                    )
                                    .child(ui::tabular(div()).text_size(px(11.5)).text_color(glass::ink(0.66)).child(tile.subtitle)),
                            )
                            .child(
                                div()
                                    .absolute()
                                    .inset_0()
                                    .rounded(radius)
                                    .border_1()
                                    .border_color(glass::picture_edge())
                                    .group_hover(group, move |s| s.border_color(sky.opacity(0.7))),
                            ),
                    )
                    .on_click(cx.listener(move |app, _: &ClickEvent, _, cx| app.vod_open_category(name.clone(), cx))),
            );
        }
        div()
            .flex()
            .flex_col()
            .gap(px(4.))
            .child(section_label(Some("layout-grid"), t("Choose a category"), Some(count), palette))
            .child(wrap)
            .into_any_element()
    }

    // --- cards ---

    pub(super) fn vod_card(
        &mut self,
        id: impl Into<ElementId>,
        card: Card,
        rank: u8,
        palette: &Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(page) = self.vod.page.as_ref() else { return div().into_any_element() };
        let Some(data) = page.data.as_ref() else { return div().into_any_element() };
        let catalogue = data.catalogue.clone();
        let title = card.title(&catalogue).to_owned();
        let caption = card.caption(&catalogue, &data.ratings, data.show_unverified);
        let progress = match &card {
            Card::Continue(c) => c.progress.filter(|p| *p > 0.),
            _ => None,
        };
        let mark = match (&page.selection, &card) {
            (Some(selection), Card::Movie(index)) => Some(selection.chosen.contains(index)),
            _ => None,
        };
        let width = self.vod.posters.card_width();
        let poster = self.vod.posters.want(card.poster_url(&catalogue), width, rank);
        let initials = catalogue::initials(&title);
        let chosen = mark == Some(true);
        let on_picture = palette.on_picture();
        let sky = palette.sky;
        let mut picture = div()
            .absolute()
            .left_0()
            .right_0()
            .top(px(LIFT))
            .h(px(POSTER_H))
            .rounded(px(CARD_R))
            .overflow_hidden()
            .bg(glass::card(palette))
            .shadow(glass::panel_depth(palette))
            .group_hover("vod-card", move |s| s.top(px(LIFT / 2.)).shadow(glass::glow(sky.opacity(0.35), 14.)));
        picture = match poster {
            // Images are not clipped by the parent's rounded corners, so they round their own.
            Some(image) => picture.child(
                img(image).absolute().inset_0().size_full().rounded(px(CARD_R)).object_fit(ObjectFit::Cover).with_animation(
                    "vod-poster",
                    Animation::new(POSTER_FADE),
                    |img, delta| img.opacity(delta),
                ),
            ),
            None => picture.child(
                div()
                    .absolute()
                    .inset_0()
                    .pb(px(40.))
                    .flex()
                    .flex_col()
                    .items_center()
                    .justify_center()
                    .gap(px(8.))
                    .text_color(palette.text_tertiary)
                    .child(icon("film", 26.))
                    .child(div().text_size(px(16.)).font_weight(FontWeight::EXTRA_BOLD).child(initials)),
            ),
        };
        // The title and its subtitle over a navy fade at the bottom of the poster.
        picture = picture.child(
            div()
                .absolute()
                .left_0()
                .right_0()
                .bottom_0()
                .h(px(100.))
                .rounded_b(px(CARD_R))
                .bg(linear_gradient(180., linear_color_stop(glass::picture_fade(0.), 0.), linear_color_stop(glass::picture_fade(0.92), 1.))),
        );
        picture = picture.child(
            div()
                .absolute()
                .left(px(10.))
                .right(px(10.))
                .bottom(px(9.))
                .flex()
                .flex_col()
                .gap(px(2.))
                .child(
                    div()
                        .text_size(px(12.5))
                        .line_height(px(16.))
                        .font_weight(FontWeight::BOLD)
                        .text_color(glass::ink(1.))
                        .line_clamp(2)
                        .child(title.clone()),
                )
                .when(!caption.is_empty(), |s| {
                    s.child(ui::tabular(div()).truncate().text_size(px(11.)).text_color(glass::ink(0.66)).child(caption))
                })
                .when_some(progress, |s, share| s.child(ui::row_progress(Some(share as f32), &on_picture).h(px(3.)).mt(px(6.)))),
        );
        picture = picture.child(
            div().absolute().inset_0().pb(px(40.)).flex().items_center().justify_center().child(
                div()
                    .size(px(42.))
                    .rounded_full()
                    .bg(glass::accent_fill(palette))
                    .shadow(glass::accent_glow(palette))
                    .text_color(glass::ink(1.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .opacity(0.)
                    .group_hover("vod-card", |s| s.opacity(1.))
                    .child(div().ml(px(2.)).child(icon("play", 17.))),
            ),
        );
        if let Some(chosen) = mark {
            picture = picture.child(
                div()
                    .absolute()
                    .top(px(8.))
                    .right(px(8.))
                    .size(px(22.))
                    .rounded_full()
                    .when(chosen, |s| s.bg(glass::accent_fill(palette)).shadow(glass::accent_glow(palette)).text_color(glass::ink(1.)))
                    .when(!chosen, |s| s.border_1().border_color(glass::ink(0.5)).bg(glass::shade(0.6)))
                    .flex()
                    .items_center()
                    .justify_center()
                    .when(chosen, |s| s.child(icon("check", 12.))),
            );
        }
        // The border over the poster: sky when selected and on hover.
        picture = picture.child(
            div()
                .absolute()
                .inset_0()
                .rounded(px(CARD_R))
                .map(|s| if chosen { s.border_2().border_color(sky) } else { s.border_1().border_color(glass::picture_edge()) })
                .when(!chosen, |s| s.group_hover("vod-card", move |s| s.border_color(sky.opacity(0.75)))),
        );
        div()
            .id(id)
            .group("vod-card")
            .relative()
            .flex_none()
            .w(px(CARD_W))
            .mr(px(CARD_GAP))
            .h(px(CARD_ROW_H))
            .cursor(CursorStyle::PointingHand)
            .child(picture)
            .tooltip(ui::tip(title, *palette))
            .on_click(cx.listener(move |app, _: &ClickEvent, _, cx| app.vod_activate(card.clone(), cx)))
            .into_any_element()
    }

    // --- grid ---

    /// Prefetches a screen of rows below the view and one above, behind what is on screen.
    fn vod_grid_prefetch(&mut self, grid: &[Card], scroll: &UniformListScrollHandle, per_row: usize, rows: usize) {
        let (top, height) = {
            let state = scroll.0.borrow();
            (-f32::from(state.base_handle.offset().y), f32::from(state.base_handle.bounds().size.height))
        };
        if height <= 0. || rows == 0 {
            return;
        }
        let first = ((top / CARD_ROW_H).floor().max(0.) as usize).min(rows);
        let shown = (height / CARD_ROW_H).ceil() as usize + 1;
        let ahead = (first + shown).min(rows)..(first + 2 * shown).min(rows);
        let behind = first.saturating_sub(shown)..first;
        let urls: Vec<String> = {
            let Some(data) = self.vod.page.as_ref().and_then(|p| p.data.as_ref()) else { return };
            ahead
                .chain(behind)
                .flat_map(|row| &grid[row * per_row..((row + 1) * per_row).min(grid.len())])
                .map(|card| card.poster_url(&data.catalogue).to_owned())
                .collect()
        };
        let width = self.vod.posters.card_width();
        for url in urls {
            self.vod.posters.want(&url, width, SOON);
        }
    }

    fn vod_grid_panel(&mut self, palette: &Palette, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let Some(page) = self.vod.page.as_ref() else { return div().into_any_element() };
        let grid: Rc<Vec<Card>> = page.grid.clone();
        let scroll = page.grid_scroll.clone();
        let selecting = page.selection.is_some();
        let selected = page.selected_count();
        let advanced = page.advanced.is_some();
        let width = content_width(window);
        let per_row = (((width + CARD_GAP) / (CARD_W + CARD_GAP)).floor() as usize).max(1);
        let rows = grid.len().div_ceil(per_row);
        self.vod_grid_prefetch(&grid, &scroll, per_row, rows);
        let mut panel = div().flex_1().min_h_0().px(px(PAGE_PAD)).flex().flex_col();
        if advanced {
            panel = panel.child(self.vod_advanced_panel(palette, window, cx));
        }
        if grid.is_empty() {
            panel = panel.child(ui::empty_state("search", self.vod_empty_text(), palette).flex_1().max_w_full());
        } else {
            let weak = cx.entity().downgrade();
            let palette = *palette;
            let list =
                uniform_list("vod-grid", rows, move |range, _, cx| {
                    let grid = grid.clone();
                    weak.update(cx, |app, cx| {
                        range
                            .map(|row| {
                                let from = row * per_row;
                                let cards = grid[from..(from + per_row).min(grid.len())].to_vec();
                                let mut line = div().flex();
                                for (at, card) in cards.into_iter().enumerate() {
                                    line = line.child(app.vod_card(("card", from + at), card, NOW, &palette, cx));
                                }
                                line.into_any_element()
                            })
                            .collect::<Vec<_>>()
                    })
                    .unwrap_or_default()
                })
                .track_scroll(scroll.clone())
                .flex_1()
                .min_h_0()
                .pb(px(PAGE_PAD));
            let bar = ui::list_scrollbar("vod-grid-bar", &scroll, &palette);
            // The scrollbar sits in the page's right padding, so rows keep the width they are laid out for.
            panel = panel.child(
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .flex_col()
                    .child(list)
                    .child(bar.absolute().top_0().bottom_0().right(px(4. - PAGE_PAD))),
            );
        }
        if selecting {
            panel = panel.child(
                ui::panel(palette)
                    .flex_none()
                    .my(px(12.))
                    .py(px(8.))
                    .pl(px(14.))
                    .pr(px(8.))
                    .flex()
                    .items_center()
                    .gap(px(10.))
                    .child(icon("list-plus", 16.).text_color(palette.sky))
                    .child(ui::tabular(div()).flex_1().min_w_0().truncate().font_weight(FontWeight::SEMIBOLD).child(self.vod_selection_text()))
                    .child(
                        pill_button("vod-create-channel", Some("check"), t("Create channel"), Look::Accent, selected > 0, palette)
                            .on_click(cx.listener(|app, _: &ClickEvent, _, cx| app.vod_create_from_selection(cx))),
                    )
                    .child(
                        pill_button("vod-cancel-selection", None, t("Cancel"), Look::Standard, true, palette)
                            .on_click(cx.listener(|app, _: &ClickEvent, _, cx| app.vod_toggle_selection(cx))),
                    ),
            );
        }
        panel.into_any_element()
    }

    fn vod_advanced_panel(&mut self, palette: &Palette, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let Some(page) = self.vod.page.as_ref() else { return div().into_any_element() };
        let Some(advanced) = page.advanced.as_ref() else { return div().into_any_element() };
        let genre = advanced.genre.as_deref().map_or_else(|| t("All genres").to_owned(), catalogue::local_genre);
        let category = if page.category.is_empty() { t("All categories").to_owned() } else { page.category.clone() };
        let rating = catalogue::RATING_CHOICES.get(advanced.rating).copied().unwrap_or("6.0+");
        let (genre_on, category_on, rating_on) = (advanced.genre.is_some(), !page.category.is_empty(), advanced.rating > 0);
        let drop = |id: &'static str, name: &'static str, label: String, on: bool, popup: fn(gpui::Point<gpui::Pixels>) -> Popup, cx: &mut Context<Self>| {
            ui::filter_chip(id, label, on, palette)
                .h(px(32.))
                .px(px(12.))
                .gap(px(6.))
                .max_w(px(240.))
                .overflow_hidden()
                .text_size(px(13.))
                .child(icon(name, 13.))
                .child(icon("chevron-down", 11.))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |app, event: &MouseDownEvent, _, cx| {
                        if let Some(page) = app.vod_page() {
                            page.popup = Some(popup(event.position));
                        }
                        cx.notify();
                        cx.stop_propagation();
                    }),
                )
        };
        ui::panel(palette)
            .flex_none()
            .mb(px(14.))
            .p(px(12.))
            .flex()
            .flex_wrap()
            .items_center()
            .gap(px(10.))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .mr(px(4.))
                    .child(icon("sliders", 14.).text_color(palette.sky))
                    .child(div().text_size(px(13.)).font_weight(FontWeight::BOLD).child(t("Detailed search"))),
            )
            .child(drop("vod-genre", "tag", genre, genre_on, Popup::Genre, cx))
            .child(drop("vod-provider-category", "filter", category, category_on, Popup::ProviderCategory, cx))
            .child(drop("vod-rating", "star", rating.to_owned(), rating_on, Popup::Rating, cx))
            .child(self.vod_field(Field::FromYear, t("From year"), None, Some(100.), palette, window, cx))
            .child(self.vod_field(Field::ToYear, t("To year"), None, Some(100.), palette, window, cx))
            .child(div().flex_1())
            .child(
                pill_button("vod-clear-filters", Some("filter-x"), t("Clear filters"), Look::Ghost, true, palette)
                    .on_click(cx.listener(|app, _: &ClickEvent, _, cx| app.vod_clear_advanced(cx))),
            )
            .into_any_element()
    }
}
