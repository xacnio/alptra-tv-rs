//! The manager page: toolbar, filters, table, and a right panel with the preview and actions for the selection.

use std::rc::Rc;

use alptra_engine::lists::{ChannelSource, KindFilter};
use gpui::{
    div, prelude::*, px, relative, uniform_list, AnyElement, ClickEvent, Context, FontWeight, MouseButton,
    MouseDownEvent, MouseMoveEvent, Window,
};

use super::menu::Popup;
use super::table::{self, sort_title, Entry, SortColumn};
use super::{Manager, ROW_H};
use crate::app::chrome::GUTTER;
use crate::app::rows::group_name;
use crate::app::ui::{self, icon, icon_button, tip};
use crate::app::{glass, AlptraApp};
use crate::i18n::{f, t};
use crate::theme::Palette;

const FILTERS_W: f32 = 272.;
const ACTIONS_W: f32 = 320.;
const SLOT_H: f32 = 164.;
/// Width of the number column and logo, shared by the header and rows.
const NUMBER_W: f32 = 52.;
const LOGO_W: f32 = 40.;
const MARKS_W: f32 = 88.;

type Run = Rc<dyn Fn(&mut AlptraApp, &mut Window, &mut Context<AlptraApp>)>;

fn run(f: impl Fn(&mut AlptraApp, &mut Window, &mut Context<AlptraApp>) + 'static) -> Run {
    Rc::new(f)
}

/// A full-width button with icon and label in the panel style: a quiet pane with a hairline border.
fn labelled_button(
    id: impl Into<gpui::ElementId>,
    name: &'static str,
    label: &str,
    palette: &Palette,
    cx: &mut Context<AlptraApp>,
    action: Run,
) -> gpui::Stateful<gpui::Div> {
    let weak = cx.entity().downgrade();
    let (hover, pressed, over) = (glass::pane_hover(palette), palette.caption_pressed, palette.text);
    div()
        .id(id)
        .group("labelled")
        .min_h(px(32.))
        .px(px(10.))
        .flex()
        .items_center()
        .gap(px(9.))
        .rounded(px(ui::RADIUS_CONTROL))
        .bg(glass::pane(palette))
        .border_1()
        .border_color(glass::hairline(palette))
        .cursor_pointer()
        .hover(move |s| s.bg(hover))
        .active(move |s| s.bg(pressed))
        .text_size(px(12.5))
        .font_weight(FontWeight::MEDIUM)
        .child(icon(name, 14.).text_color(palette.text_secondary).group_hover("labelled", move |s| s.text_color(over)))
        .child(div().flex_1().min_w_0().truncate().child(label.to_owned()))
        .on_click(move |_, window, cx| {
            let action = action.clone();
            let _ = weak.update(cx, |app, cx| action(app, window, cx));
        })
}

/// A toolbar button with an icon and a label, drawn like the bar's square buttons.
fn bar_label_button(id: &'static str, name: &'static str, label: String, palette: &Palette) -> gpui::Stateful<gpui::Div> {
    let (hover, pressed, over) = (glass::pane_hover(palette), palette.caption_pressed, palette.text);
    div()
        .id(id)
        .h(px(34.))
        .flex_none()
        .pl(px(9.))
        .pr(px(11.))
        .flex()
        .items_center()
        .gap(px(7.))
        .rounded(px(ui::RADIUS_CONTROL))
        .text_size(px(12.5))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(palette.text_secondary)
        .cursor_pointer()
        .hover(move |s| s.bg(hover).text_color(over))
        .active(move |s| s.bg(pressed))
        .child(icon(name, 15.))
        .child(div().whitespace_nowrap().child(label))
}

fn note(text: impl Into<String>, palette: &Palette) -> AnyElement {
    ui::tabular(div()).text_size(px(12.)).line_height(px(17.)).text_color(palette.text_secondary).child(text.into()).into_any_element()
}

/// A side panel section: navy glass, a title rule, then its parts.
fn section(title: &str, parts: Vec<AnyElement>, palette: &Palette) -> AnyElement {
    ui::panel(palette)
        .p(px(14.))
        .flex()
        .flex_col()
        .gap(px(10.))
        .child(ui::section_rule(title, None, palette))
        .children(parts)
        .into_any_element()
}

/// Buttons two per row in equal halves; an odd last one spans both.
fn buttons(id: &'static str, list: Vec<(String, &'static str, Run)>, palette: &Palette, cx: &mut Context<AlptraApp>) -> AnyElement {
    let mut grid = div().flex().flex_col().gap(px(8.));
    let mut row = div().flex().gap(px(8.));
    let count = list.len();
    for (index, (label, name, action)) in list.into_iter().enumerate() {
        row = row.child(labelled_button((id, index), name, &label, palette, cx, action).flex_1().min_w_0());
        if index % 2 == 1 || index == count - 1 {
            grid = grid.child(row);
            row = div().flex().gap(px(8.));
        }
    }
    grid.into_any_element()
}

impl AlptraApp {
    pub(in crate::app) fn manager_page(&mut self, palette: &Palette, window: &mut Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        self.manager.as_ref()?;
        let bare = window.is_fullscreen() || self.shape.bare();
        let header = self.manager_header(palette, cx);
        let filters = self.filters_column(palette, window, cx);
        let table = self.manager_table(palette, window, cx);
        let right = self.manager_right(palette, window, cx);
        // Filters docked at the left like the channel panel; toolbar, table and actions beside them.
        let main = div()
            .flex_1()
            .min_w_0()
            .h_full()
            .flex()
            .flex_col()
            .px(px(GUTTER))
            .pb(px(GUTTER))
            .when(!bare, |s| s.pt(px(GUTTER / 2.)))
            .child(header)
            .child(div().flex_1().min_h_0().flex().gap(px(GUTTER)).child(table).child(right));
        let mut root = div()
            .id("manager-page")
            .flex_1()
            .min_h_0()
            .flex()
            .relative()
            .track_focus(&self.tv.focus)
            .on_key_down(cx.listener(Self::manager_key))
            .on_mouse_move(cx.listener(|app, event: &MouseMoveEvent, _, cx| {
                if event.pressed_button == Some(MouseButton::Left) {
                    app.drag_moved(event.position, cx);
                }
            }))
            .on_mouse_up(MouseButton::Left, cx.listener(|app, _, _, cx| app.drag_released(cx)))
            .child(div().w(px(FILTERS_W)).flex_none().h_full().child(filters))
            .child(main);
        root = root.children(self.manager_notice(palette, cx));
        root = root.children(self.manager_popup_layer(palette, window, cx));
        root = root.children(self.dialog_layer(true, palette, window, cx));
        Some(root.into_any_element())
    }

    /// The toolbar: back, title and count, current work, then view tools and selection tools.
    fn manager_header(&mut self, palette: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let Some(m) = self.manager.as_ref() else { return div().into_any_element() };
        let satellite = m.shown.iter().filter(|&&i| m.rows[i].channel.source == ChannelSource::Satellite).count();
        let count = if m.loaded {
            f(
                "{0} of {1} channels  ·  {2} satellite, {3} internet",
                &[&table::grouped(m.shown.len()), &table::grouped(m.rows.len()), &satellite, &(m.shown.len() - satellite)],
            )
        } else {
            String::new()
        };
        let weak = cx.entity().downgrade();
        let sort_text = format!("{} {}", t(sort_title(m.sort)), if m.descending { "▼" } else { "▲" });
        let filtered = !m.query.is_empty();
        let marked = m.marked.len();

        let go_weak = weak.clone();
        let sort_weak = weak.clone();
        let saved_weak = weak.clone();
        let clear_weak = weak.clone();
        let all_weak = weak.clone();
        let unmark_weak = weak.clone();
        let tools = div()
            .flex_none()
            .flex()
            .items_center()
            .gap(px(2.))
            .child(
                ui::bar_button("manager-playing", "locate", 15., false, palette)
                    .tooltip(tip(t("The channel on screen"), *palette))
                    .on_click(move |_, _, cx| {
                        let _ = go_weak.update(cx, |app, cx| app.go_to_playing(cx));
                    }),
            )
            .child(bar_label_button("manager-sort", "arrow-up-down", sort_text, palette).on_click(move |event: &ClickEvent, _, cx| {
                let at = event.position();
                let _ = sort_weak.update(cx, |app, cx| {
                    if let Some(m) = app.manager.as_mut() {
                        m.popup = Some(Popup::Sort { at });
                        cx.notify();
                    }
                });
            }))
            .child(
                ui::bar_button("manager-saved", "bookmark", 15., false, palette)
                    .tooltip(tip(t("Saved filters"), *palette))
                    .on_click(move |event: &ClickEvent, _, cx| {
                        let at = event.position();
                        let _ = saved_weak.update(cx, |app, cx| app.open_saved_filters(at, cx));
                    }),
            )
            .child(
                ui::bar_button("manager-clear", "filter-x", 15., filtered, palette)
                    .tooltip(tip(t("Clear filters"), *palette))
                    .when(!filtered, |s| s.opacity(ui::DISABLED))
                    .on_click(move |_, _, cx| {
                        let _ = clear_weak.update(cx, |app, cx| {
                            if let Some(m) = app.manager.as_mut() {
                                m.query = Default::default();
                                m.search.text.clear();
                            }
                            app.manager_filter(None, None, false, cx);
                        });
                    }),
            )
            .child(ui::vertical_rule(20., palette).mx(px(6.)))
            .child(bar_label_button("manager-mark-all", "check", t("Mark all").to_owned(), palette).on_click(move |_, _, cx| {
                let _ = all_weak.update(cx, |app, cx| app.manager_mark_all(cx));
            }))
            .when(marked > 0, |s| {
                s.child(ui::tabular(ui::tinted_badge(table::grouped(marked), palette.sky)).mx(px(4.)))
            })
            .child(
                ui::bar_button("manager-unmark", "x", 15., false, palette)
                    .tooltip(tip(t("Clear the mark"), *palette))
                    .when(marked == 0, |s| s.opacity(ui::DISABLED))
                    .on_click(move |_, _, cx| {
                        let _ = unmark_weak.update(cx, |app, cx| app.manager_clear_marks(cx));
                    }),
            );

        let working = m.working.clone();
        div()
            .flex_none()
            .h(px(ui::TOOLBAR_H))
            .flex()
            .items_center()
            .gap(px(12.))
            .child(
                ui::back_button("manager-back", palette)
                    .on_click(move |_, window, cx| {
                        let _ = weak.update(cx, |app, cx| {
                            app.close_manager(cx);
                            window.focus(&app.tv.focus);
                        });
                    }),
            )
            .child(ui::page_title(t("Channel manager"), Some(count.into()), palette))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .text_size(px(12.))
                    .text_color(palette.text_secondary)
                    .when_some(working, |s, text| {
                        s.child(icon("loader", 14.).text_color(palette.focus)).child(div().truncate().child(text))
                    }),
            )
            .child(tools)
            .into_any_element()
    }

    fn manager_notice(&mut self, palette: &Palette, cx: &mut Context<Self>) -> Option<AnyElement> {
        let text = self.manager.as_ref()?.notice.clone()?;
        let weak = cx.entity().downgrade();
        Some(
            div()
                .absolute()
                .bottom(px(28.))
                .left_0()
                .right_0()
                .flex()
                .justify_center()
                .child(
                    div()
                        .id("manager-notice")
                        .occlude()
                        .max_w(px(560.))
                        .pl(px(16.))
                        .pr(px(8.))
                        .py(px(8.))
                        .rounded(px(ui::RADIUS_CARD))
                        .bg(glass::sheet(palette))
                        .border_1()
                        .border_color(glass::edge_strong(palette))
                        .shadow_xl()
                        .flex()
                        .items_center()
                        .gap(px(10.))
                        .text_size(px(13.))
                        .child(icon("info-circle", 15.).text_color(palette.focus))
                        .child(div().flex_1().min_w_0().child(text))
                        .child(icon_button("manager-notice-close", "x", 12., 28., 28., None, palette, move |_, _, cx| {
                            let _ = weak.update(cx, |app, cx| app.hide_manager_notice(cx));
                        })),
                )
                .into_any_element(),
        )
    }

    fn manager_table(&mut self, palette: &Palette, _: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let Some(m) = self.manager.as_ref() else { return div().into_any_element() };
        let weak = cx.entity().downgrade();
        let mut column = ui::panel(palette).flex_1().min_w_0().h_full().overflow_hidden().flex().flex_col();
        if !m.picking.is_empty() {
            let text = if m.picking.len() == 1 {
                f(
                    "Move {0} with up and down, then OK to leave it there. Back or Cancel puts it back.",
                    &[&m.rows[m.picking[0]].channel.name],
                )
            } else {
                f(
                    "Move the {0} marked channels with up and down, then OK to leave them there. Back or Cancel puts them back.",
                    &[&table::grouped(m.picking.len())],
                )
            };
            let cancel = weak.clone();
            column = column.child(
                div()
                    .flex_none()
                    .px(px(14.))
                    .py(px(9.))
                    .bg(glass::lit(palette))
                    .border_b_1()
                    .border_color(glass::lit_edge(palette))
                    .flex()
                    .items_center()
                    .gap(px(12.))
                    .child(icon("move", 16.).text_color(palette.focus))
                    .child(div().flex_1().min_w_0().text_size(px(13.)).child(text))
                    .child(ui::button("manager-cancel-move", t("Cancel"), ui::ButtonKind::Secondary, Some("x"), palette).h(px(30.)).on_click(
                        move |_, _, cx| {
                            let _ = cancel.update(cx, |app, cx| app.cancel_move_picking(cx));
                        },
                    )),
            );
        }
        // Column headers in the row widths; clicking a sortable one sorts by it, again to reverse.
        let mut header = div()
            .flex_none()
            .h(px(34.))
            .pl(px(14.))
            // Includes the scrollbar width so headers stay aligned with their columns.
            .pr(px(14. + ui::SCROLLBAR_W))
            .flex()
            .items_center()
            .gap(px(10.))
            .bg(palette.well)
            .border_b_1()
            .border_color(glass::hairline(palette));
        for (index, (title, sort, width)) in [
            ("No.", Some(SortColumn::Number), Some(NUMBER_W)),
            ("Channel", Some(SortColumn::Name), None),
            ("Picture and broadcast", Some(SortColumn::Quality), None),
            ("Internet source", Some(SortColumn::Backup), None),
            ("Marks", None, Some(MARKS_W)),
        ]
        .into_iter()
        .enumerate()
        {
            let sorted = sort.is_some_and(|column| column == m.sort);
            let mark = if sorted { if m.descending { " ▼" } else { " ▲" } } else { "" };
            let mut cell = div()
                .id(("manager-column", index))
                .text_size(px(10.5))
                .font_weight(FontWeight::EXTRA_BOLD)
                .text_color(if sorted { palette.focus } else { palette.text_tertiary })
                .truncate()
                .child(format!("{}{mark}", crate::i18n::upper(t(title))));
            cell = match width {
                Some(w) => cell.w(px(w)).flex_none(),
                None => cell.flex_basis(relative(if index == 1 { 0.43 } else { 0.285 })).flex_grow().min_w_0(),
            };
            if index == 0 {
                cell = cell.flex().justify_end();
            }
            if let Some(column) = sort {
                let weak = weak.clone();
                let over = palette.text;
                cell = cell.cursor_pointer().hover(move |s| s.text_color(over)).on_click(move |_, _, cx| {
                    let _ = weak.update(cx, |app, cx| {
                        if let Some(m) = app.manager.as_mut() {
                            m.descending = m.sort == column && !m.descending;
                            m.sort = column;
                        }
                        app.manager_filter(None, None, false, cx);
                    });
                });
            }
            header = header.child(cell);
            if index == 0 {
                header = header.child(div().w(px(LOGO_W)).flex_none());
            }
        }
        column = column.child(header);

        let count = m.shown.len();
        let palette_copy = *palette;
        let list_weak = weak.clone();
        let list = uniform_list("manager-rows", count, move |range, _, cx| {
            let weak = list_weak.clone();
            list_weak
                .update(cx, |app, _| {
                    let Some(m) = app.manager.as_ref() else { return Vec::new() };
                    let logos = &mut app.tv.logos;
                    range
                        .filter_map(|at| {
                            let &row = m.shown.get(at)?;
                            let channel = &m.rows[row].channel;
                            let url = channel.iptv.as_ref().map(|c| c.logo_url.as_str()).filter(|u| !u.is_empty());
                            let logo = logos.get(&channel.key, &channel.name, url);
                            Some(manager_row(at, &m.rows[row], logo, m, &palette_copy, &weak))
                        })
                        .collect()
                })
                .unwrap_or_default()
        })
        .track_scroll(m.table.clone())
        .flex_1()
        .min_w_0()
        .pb(px(24.));
        let bar = ui::list_scrollbar("manager-rows-bar", &m.table, palette);

        let marker = m.drag.as_ref().and_then(|d| d.target).map(|target| {
            let offset = m.table.0.borrow().base_handle.offset();
            let y = target.line as f32 * ROW_H + f32::from(offset.y);
            div()
                .absolute()
                .left(px(8.))
                .right(px(8.))
                .top(px(y - 1.5))
                .h(px(3.))
                .rounded_full()
                .bg(palette.sky)
                .shadow(glass::sky_glow(palette))
        });
        let empty = m.loaded && count == 0;
        column
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .relative()
                    .flex()
                    .child(list)
                    .child(bar)
                    .children(marker)
                    .when(empty, |s| {
                        s.child(div().absolute().inset_0().flex().items_center().justify_center().child(ui::empty_state("filter", t("No channels"), palette)))
                    }),
            )
            .into_any_element()
    }

    fn manager_right(&mut self, palette: &Palette, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let slot = self.picture_slot(SLOT_H, window);
        let panel = self.actions_panel(palette, cx);
        let scroll = self.manager.as_ref().map(|m| m.actions_scroll.clone()).unwrap_or_default();
        div()
            .w(px(ACTIONS_W))
            .flex_none()
            .h_full()
            .flex()
            .flex_col()
            .gap(px(GUTTER))
            .child(slot)
            .child(
                ui::scroll_row(
                    ui::scroll_column("manager-actions", &scroll)
                        .pb(px(32.))
                        .when(self.manager.as_ref().is_some_and(|m| m.working.is_some()), |s| s.opacity(0.6))
                        .child(panel),
                    ui::scrollbar("manager-actions-bar", &scroll, palette),
                )
                .flex_1()
                .mr(px(-ui::SCROLLBAR_W)),
            )
            .into_any_element()
    }

    /// The right panel with actions for the current selection.
    fn actions_panel(&mut self, palette: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let Some(m) = self.manager.as_ref() else { return div().into_any_element() };
        let mut panel = div().flex().flex_col().gap(px(GUTTER));
        let selected = m.selected_shared();
        if selected.is_empty() {
            panel = panel.child(
                ui::panel(palette)
                    .p(px(14.))
                    .flex()
                    .gap(px(10.))
                    .child(icon("info-circle", 15.).text_color(palette.sky).mt(px(1.)))
                    .child(div().flex_1().min_w_0().child(note(
                        t("Mark channels in the table to change them together: a click, or OK on a remote, marks one; Ctrl and Shift mark several with the mouse; Mark all, above the table, marks everything the filters show. Enter watches, Delete hides, F marks a favourite, F2 renames; dragging moves them while sorted by number."),
                        palette,
                    ))),
            );
            if m.query.mixed {
                let parts = vec![
                    note(t("Satellite and internet channels together, in one order: a channel can go on any number. The operator's channels on Automatic keep their numbers; others can go on the numbers it leaves empty. What is at the end without a number is not in the list; drag it up to put it in."), palette),
                    buttons("reset-mixed", vec![(t("Put it together by itself again").to_owned(), "rotate-ccw", run(|app, window, cx| app.ask_reset_order(true, window, cx)))], palette, cx),
                ];
                panel = panel.child(section(t("All channels"), parts, palette));
            } else if m.query.source == Some(ChannelSource::Iptv) && m.query.custom_list.is_none() {
                let parts = vec![buttons(
                    "reset-iptv",
                    vec![(t("Back to the playlists' order").to_owned(), "rotate-ccw", run(|app, window, cx| app.ask_reset_order(false, window, cx)))],
                    palette,
                    cx,
                )];
                panel = panel.child(section(t("IPTV list"), parts, palette));
            }
            return panel.into_any_element();
        }

        let satellite = m.of_source(&selected, ChannelSource::Satellite);
        let internet = m.of_source(&selected, ChannelSource::Iptv);
        let title = if selected.len() == 1 {
            m.rows[selected[0]].channel.name.clone()
        } else {
            f("{0} channels chosen", &[&table::grouped(selected.len())])
        };
        let mut summary = div().flex().flex_col().gap(px(4.));
        if selected.len() > 1 {
            summary = summary
                .child(div().flex().items_center().gap(px(10.)).child(ui::big_number(table::grouped(selected.len()), 26., palette)).child(
                    div().flex_1().min_w_0().text_size(px(15.)).font_weight(FontWeight::EXTRA_BOLD).child(title),
                ))
                .child(note(f("{0} satellite, {1} internet", &[&satellite.len(), &internet.len()]), palette));
        } else {
            let entry = &m.rows[selected[0]];
            let url = entry.channel.iptv.as_ref().map(|c| c.logo_url.as_str()).filter(|u| !u.is_empty());
            let logo = self.tv.logos.get(&entry.channel.key, &entry.channel.name, url);
            summary = summary.child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(10.))
                    .mb(px(4.))
                    .child(ui::logo_plate(logo, crate::app::rows::initials(&entry.channel.name), 48., 36., palette))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .child(ui::tabular(div()).text_size(px(11.)).font_weight(FontWeight::EXTRA_BOLD).text_color(palette.text_tertiary).child(entry.number_text()))
                            .child(div().truncate().text_size(px(16.)).font_weight(FontWeight::EXTRA_BOLD).child(title)),
                    ),
            );
            for line in details(entry) {
                summary = summary.child(note(line, palette));
            }
        }

        // The most-used actions, stacked.
        let sel = selected.clone();
        let mut quick: Vec<(String, &'static str, Run)> = Vec::new();
        if selected.len() == 1 {
            let channel = m.rows[selected[0]].channel.clone();
            quick.push((t("Watch").to_owned(), "play", run(move |app, _, cx| app.play_from_manager(&channel, cx))));
        }
        let favourite = selected.iter().all(|&i| m.rows[i].channel.favourite);
        {
            let sel = sel.clone();
            let (label, name) = if favourite { (t("Remove from favourites"), "heart-off") } else { (t("Add to favourites"), "heart") };
            quick.push((label.to_owned(), name, run(move |app, _, cx| app.manager_set_favourite(sel.to_vec(), !favourite, cx))));
        }
        {
            let top = sel.clone();
            quick.push((t("To the top").to_owned(), "arrow-up-to-line", run(move |app, _, cx| app.manager_move_rows(top.to_vec(), table::MovePlace::Top, None, None, cx))));
            let bottom = sel.clone();
            quick.push((
                t("To the bottom").to_owned(),
                "arrow-down-to-line",
                run(move |app, _, cx| app.manager_move_rows(bottom.to_vec(), table::MovePlace::Bottom, None, None, cx)),
            ));
            let pick = sel.clone();
            quick.push((t("To a spot in the table...").to_owned(), "crosshair", run(move |app, _, cx| app.begin_move_picking(pick.to_vec(), cx))));
            let number = sel.clone();
            quick.push((t("Move to a number...").to_owned(), "hash", run(move |app, window, cx| app.ask_number(number.to_vec(), false, window, cx))));
            let rename = sel.clone();
            let label = if selected.len() == 1 { t("Rename") } else { t("Rename...") };
            quick.push((label.to_owned(), "pencil", run(move |app, window, cx| app.rename_quick(rename.to_vec(), false, window, cx))));
        }
        if !internet.is_empty() {
            let hidden = internet.iter().all(|&i| m.rows[i].channel.out_of_list());
            let rows = internet.clone();
            let (label, name) = if hidden { (t("Show"), "eye") } else { (t("Hide"), "eye-off") };
            quick.push((label.to_owned(), name, run(move |app, _, cx| app.manager_set_hidden(rows.clone(), !hidden, cx))));
        }
        if !satellite.is_empty() && !m.categories.is_empty() {
            let rows = satellite.clone();
            quick.push((t("Categories...").to_owned(), "tag", run(move |app, window, cx| app.ask_categories(rows.clone(), window, cx))));
        }
        let mut bar = div().flex().flex_col().gap(px(6.)).mt(px(4.));
        for (index, (label, name, action)) in quick.into_iter().enumerate() {
            bar = bar.child(labelled_button(("quick", index), name, &label, palette, cx, action));
        }
        panel = panel.child(ui::panel(palette).p(px(14.)).flex().flex_col().gap(px(10.)).child(summary).child(bar));

        // The mixed list holds every internet channel except those a satellite channel uses as its source.
        if !internet.is_empty() {
            let outside: Vec<usize> = internet.iter().copied().filter(|&i| m.rows[i].channel.mixed_number.is_none()).collect();
            let inside: Vec<usize> = internet.iter().copied().filter(|&i| m.rows[i].channel.mixed_number.is_some()).collect();
            let mut parts = Vec::new();
            if !outside.is_empty() && inside.is_empty() {
                parts.push(note(t("Not in the list: a satellite channel there takes it as its internet source."), palette));
            }
            parts.push(buttons(
                "mixed",
                vec![
                    (t("Put in the list").to_owned(), "plus", run(move |app, _, cx| app.manager_set_in_mixed(outside.clone(), true, cx))),
                    (t("Take out of the list").to_owned(), "minus", run(move |app, _, cx| app.manager_set_in_mixed(inside.clone(), false, cx))),
                ],
                palette,
                cx,
            ));
            panel = panel.child(section(t("All channels"), parts, palette));
            let hide = internet.clone();
            let show = internet.clone();
            let parts = vec![buttons(
                "groups",
                vec![
                    (t("Hide their groups").to_owned(), "eye-off", run(move |app, _, cx| app.manager_set_groups_hidden(hide.clone(), true, cx))),
                    (t("Show their groups").to_owned(), "eye", run(move |app, _, cx| app.manager_set_groups_hidden(show.clone(), false, cx))),
                ],
                palette,
                cx,
            )];
            panel = panel.child(section(t("In the IPTV list"), parts, palette));
        }

        // Custom lists.
        let mut parts: Vec<AnyElement> = Vec::new();
        if !m.custom_lists.is_empty() {
            let mut ticks = div().id("manager-list-ticks").max_h(px(240.)).overflow_y_scroll().flex().flex_col();
            for (index, list) in m.custom_lists.iter().enumerate() {
                let holding = selected.iter().filter(|&&i| m.rows[i].channel.lists.contains_key(&list.id)).count();
                let all = holding == selected.len();
                let some = holding > 0 && !all;
                let rows = sel.clone();
                let chosen = list.clone();
                let weak = cx.entity().downgrade();
                ticks = ticks.child(super::dialogs::tick_row(("list-tick", index), &list.name, all && holding > 0, some, palette).on_click(
                    move |_, _, cx| {
                        let (rows, chosen) = (rows.to_vec(), chosen.clone());
                        let _ = weak.update(cx, |app, cx| app.manager_set_in_list(rows, chosen, !(all && holding > 0), cx));
                    },
                ));
            }
            parts.push(ticks.into_any_element());
        }
        let mut list_actions: Vec<(String, &'static str, Run)> = Vec::new();
        {
            let rows = sel.clone();
            list_actions.push((t("New list with these...").to_owned(), "list-plus", run(move |app, window, cx| app.ask_new_list(rows.to_vec(), window, cx))));
        }
        if let Some(list) = m.query.custom_list.and_then(|id| m.custom_lists.iter().find(|l| l.id == id)).cloned() {
            let rows = sel.clone();
            list_actions.push((
                t("Take out of this list").to_owned(),
                "minus",
                run(move |app, _, cx| app.manager_set_in_list(rows.to_vec(), list.clone(), false, cx)),
            ));
        }
        parts.push(buttons("lists", list_actions, palette, cx));
        panel = panel.child(section(t("My lists"), parts, palette));

        // The mixed list's sources.
        if let (false, Some(mixed)) = (satellite.is_empty(), m.mixed.as_ref()) {
            let mut parts = Vec::new();
            if satellite.len() == 1 {
                let entry = &m.rows[satellite[0]];
                if let Some(now) = entry.backup_tip() {
                    parts.push(note(now, palette));
                }
                let variants = mixed.channel_match().candidates(&entry.channel.name);
                if variants.is_empty() {
                    parts.push(note(t("No variant was found by name; search the IPTV list for it."), palette));
                } else {
                    let mut list = div().id("manager-variants").max_h(px(200.)).overflow_y_scroll().flex().flex_col();
                    for (index, variant) in variants.iter().enumerate() {
                        let chosen = entry.channel.backup_name == variant.name
                            && matches!(entry.channel.backup, alptra_engine::lists::BackupState::Chosen);
                        let rows = satellite.clone();
                        let variant_owned = variant.clone();
                        let weak = cx.entity().downgrade();
                        let label = format!("{}  ·  {}", variant.name, group_name(Some(&variant.group)));
                        list = list.child(super::dialogs::tick_row(("variant", index), &label, chosen, false, palette).on_click(
                            move |_, _, cx| {
                                let (rows, variant) = (rows.clone(), variant_owned.clone());
                                let _ = weak.update(cx, |app, cx| app.manager_set_backup(rows, Some(variant), false, cx));
                            },
                        ));
                    }
                    parts.push(list.into_any_element());
                }
                let rows = satellite.clone();
                parts.push(buttons(
                    "search-backup",
                    vec![(t("Search the IPTV list").to_owned(), "search", run(move |app, window, cx| app.ask_backup(rows.clone(), window, cx)))],
                    palette,
                    cx,
                ));
            }
            let automatic = satellite.clone();
            let none = satellite.clone();
            parts.push(buttons(
                "backup",
                vec![
                    (t("Automatic").to_owned(), "sync", run(move |app, _, cx| app.manager_set_backup(automatic.clone(), None, false, cx))),
                    (t("None").to_owned(), "x", run(move |app, _, cx| app.manager_set_backup(none.clone(), None, true, cx))),
                ],
                palette,
                cx,
            ));
            panel = panel.child(section(t("Internet source in the All list"), parts, palette));
        }

        if !satellite.is_empty() {
            let rows = satellite.clone();
            let parts = vec![buttons(
                "remove",
                vec![(t("Remove from list...").to_owned(), "trash", run(move |app, window, cx| app.ask_remove_satellite(rows.clone(), window, cx)))],
                palette,
                cx,
            )];
            panel = panel.child(section(t("Satellite list"), parts, palette));
        }
        panel.into_any_element()
    }
}

fn details(entry: &Entry) -> Vec<String> {
    let channel = &entry.channel;
    let mut lines = Vec::new();
    if let Some(satellite) = &channel.satellite_channel {
        lines.push(format!("{}  ·  {}", channel.satellite, channel.transponder()));
        lines.push(format!(
            "SID {}  ·  PMT {}  ·  V {}  ·  A {}",
            satellite.service_id, satellite.pmt_pid, satellite.video_pid, satellite.audio_pid
        ));
        if !channel.ca_system.is_empty() {
            lines.push(f("Scrambled, {0}", &[&channel.ca_system]));
        }
    } else if let Some(iptv) = &channel.iptv {
        lines.push(format!("{}  ·  {}", channel.playlist, group_name(Some(&iptv.group))));
        if channel.original_name != channel.name {
            lines.push(f("The provider calls it {0}", &[&channel.original_name]));
        }
        if channel.out_of_list() {
            lines.push(t(if channel.group_hidden { "Its group is hidden." } else { "Hidden from the list." }).to_owned());
        }
    }
    lines
}

/// A table row: tabular numbers, logo on its plate, source badge, hairlines between rows; selected rows use the
/// selected gradient, the cursor row a sky-blue edge.
fn manager_row(
    at: usize,
    entry: &Entry,
    logo: Option<std::sync::Arc<gpui::Image>>,
    m: &Manager,
    palette: &Palette,
    weak: &gpui::WeakEntity<AlptraApp>,
) -> AnyElement {
    let channel = &entry.channel;
    let key = entry.key();
    let marked = m.marked.contains(key);
    let playing = m.playing.as_deref() == Some(key);
    let moving = m.picking.iter().any(|&i| m.rows[i].key() == key);
    let landed = m.landed.contains(key);
    let cursor = m.cursor == Some(at);
    let dragged = m.drag.as_ref().is_some_and(|d| d.active && d.rows.iter().any(|&i| m.rows[i].key() == key));
    let hover = palette.caption_hover;
    let focus = palette.focus;
    let marks = div()
        .w(px(MARKS_W))
        .flex_none()
        .flex()
        .items_center()
        .gap(px(6.))
        .text_color(palette.text_tertiary)
        .when(marked, |s| s.child(icon("check", 13.).text_color(focus)))
        .when(channel.favourite, |s| s.child(icon("heart-fill", 12.).text_color(ui::critical(palette))))
        .when(channel.out_of_list(), |s| s.child(icon("eye-off", 12.)))
        .when(channel.scrambled, |s| s.child(icon("lock", 12.)))
        .when(channel.has_guide, |s| s.child(icon("calendar", 12.)));
    let source = if channel.source == ChannelSource::Satellite { "SAT" } else { "IPTV" };
    let radio = channel.is_radio && m.query.kind == KindFilter::Any;
    let click = weak.clone();
    let menu = weak.clone();
    let press = weak.clone();
    let body = div()
        .id(("manager-row-body", at))
        .relative()
        .size_full()
        .pl(px(8.))
        .pr(px(8.))
        .flex()
        .items_center()
        .gap(px(10.))
        .rounded(px(ui::RADIUS_ROW))
        .border_1()
        .border_color(gpui::transparent_black())
        .map(|s| {
            if moving {
                s.bg(glass::tint(palette)).border_color(glass::lit_edge(palette))
            } else if landed {
                s.bg(palette.accent.opacity(0.14))
            } else if marked {
                s.bg(glass::lit(palette))
            } else {
                s.hover(move |s| s.bg(hover))
            }
        })
        .when(cursor, |s| s.border_color(glass::focus_edge(palette)))
        .child(
            ui::tabular(div())
                .w(px(NUMBER_W))
                .flex_none()
                .flex()
                .items_center()
                .justify_end()
                .gap(px(6.))
                .text_size(px(12.))
                .font_weight(FontWeight::EXTRA_BOLD)
                .text_color(if playing || marked { palette.text } else { palette.text_tertiary })
                .when(playing, |s| s.child(ui::equaliser(palette)))
                .child(entry.number_text()),
        )
        .child(ui::logo_plate(logo, crate::app::rows::initials(&channel.name), LOGO_W, 28., palette))
        .child(
            div()
                .flex_basis(relative(0.43))
                .flex_grow()
                .min_w_0()
                .flex()
                .flex_col()
                .gap(px(1.))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(6.))
                        .child(ui::badge(Some(source), 34., palette).h(px(16.)).text_size(px(9.)))
                        .when(radio, |s| s.child(icon("radio", 11.).text_color(palette.text_tertiary)))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_size(px(13.5))
                                .font_weight(FontWeight::BOLD)
                                .when(playing, |s| s.text_color(focus))
                                .child(channel.name.clone()),
                        ),
                )
                .child(div().truncate().text_size(px(12.)).text_color(palette.text_secondary).child(entry.subtitle.clone())),
        )
        .child(
            div()
                .flex_basis(relative(0.285))
                .flex_grow()
                .min_w_0()
                .flex()
                .flex_col()
                .gap(px(1.))
                .child(ui::tabular(div()).truncate().text_size(px(12.5)).child(entry.info_top().to_owned()))
                .child(ui::tabular(div()).truncate().text_size(px(11.5)).text_color(palette.text_secondary).child(entry.info_bottom.clone())),
        )
        .child(
            div()
                .flex_basis(relative(0.285))
                .flex_grow()
                .min_w_0()
                .truncate()
                .text_size(px(12.5))
                .text_color(palette.text_secondary)
                .child(entry.backup_text.clone()),
        )
        .child(marks);
    div()
        .id(("manager-row", at))
        .h(px(ROW_H))
        .px(px(6.))
        .py(px(1.))
        .border_b_1()
        .border_color(palette.separator)
        .when(channel.out_of_list(), |s| s.opacity(0.55))
        .when(dragged, |s| s.opacity(0.4))
        .on_mouse_down(MouseButton::Left, move |event: &MouseDownEvent, _, cx| {
            let position = event.position;
            let _ = press.update(cx, |app, _| app.drag_start(at, position));
        })
        .on_click(move |event: &ClickEvent, _, cx| {
            let shift = event.modifiers().shift;
            let twice = event.click_count() == 2;
            let _ = click.update(cx, |app, cx| app.row_clicked(at, shift, twice, cx));
        })
        .on_mouse_down(MouseButton::Right, move |event: &MouseDownEvent, _, cx| {
            let position = event.position;
            let _ = menu.update(cx, |app, cx| app.open_table_menu(at, position, cx));
        })
        .child(body)
        .into_any_element()
}
