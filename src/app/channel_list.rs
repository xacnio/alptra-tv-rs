//! The channel panel at the window's left: header, list tabs, chips, virtualised rows, signal footer and
//! the resize grip. Without a title bar it carries the search too.

use std::cell::RefCell;
use std::rc::{Rc, Weak};

use alptra_engine::catalog::category_codes;
use gpui::{
    div, prelude::*, px, relative, uniform_list, AnyElement, ClickEvent, Context, CursorStyle, FontWeight,
    KeyDownEvent, MouseButton, MouseDownEvent, MouseMoveEvent, Window,
};

use super::dock_focus::Zone;
use super::lists::ROW_HEIGHT;
use super::receiver::gauges;
use super::rows::{self, KindFilter, ListSource, Lists, Row};
use super::settings::{IPTV_GROUP, MANUAL_IPTV_GROUP, RECEIVER_GROUP};
use super::tv::{MenuKind, DEFAULT_PANEL_WIDTH};
use super::ui::{self, icon, tip};
use super::{glass, AlptraApp};
use crate::i18n::t;
use crate::theme::Palette;

/// What the chips are worked out and laid out from, kept between drawings.
#[derive(Default)]
pub struct ChipCache {
    /// The internet groups with their labels, and the lists, playlist and language they are for.
    groups: RefCell<Option<(Weak<Lists>, Option<i64>, i32, Rc<Vec<(String, String)>>)>>,
}

/// The internet groups of `source` (every playlist for None) in the chips' order, each with its label; none
/// when there is only one, as a single unnamed group says nothing.
fn group_chips(iptv: &[Row], source: Option<i64>) -> Vec<(String, String)> {
    let mut groups: Vec<String> = iptv
        .iter()
        .filter_map(|row| row.iptv.as_ref())
        .filter(|c| source.is_none_or(|id| c.source_id == id))
        .map(|c| c.group.clone())
        .collect();
    groups.sort_by_cached_key(|g| g.to_lowercase());
    groups.dedup();
    if groups.len() > 1 {
        groups.into_iter().map(|g| (rows::group_name(Some(&g)), g)).collect()
    } else {
        Vec::new()
    }
}

/// The handle's width, where it lies over the panel's edge.
const GRIP_W: f32 = 8.;
/// The internet gauges: the rate a full ring stands for, in Mb/s, and the seconds a full buffer is.
const BUFFER_FULL: f32 = 10.;

impl AlptraApp {
    /// The panel `width` wide: docked at the left, or over the picture on a full screen.
    pub(super) fn sidebar(
        &mut self,
        width: f32,
        overlay: bool,
        palette: &Palette,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let bare = window.is_fullscreen() || self.shape.bare();
        let panel = if overlay {
            div()
                .rounded(px(ui::RADIUS_PANEL))
                .bg(glass::sheet(palette))
                .border_1()
                .border_color(glass::edge_strong(palette))
                .shadow_xl()
        } else {
            ui::side_panel(palette)
        };
        let card = panel
            .size_full()
            .flex()
            .flex_col()
            .overflow_hidden()
            .child(self.list_header(bare, palette, window, cx))
            .child(self.rows_or_empty(palette, cx))
            .child(self.list_footer(palette, cx));
        div()
            .id(if overlay { "sidebar-overlay" } else { "sidebar" })
            .w(px(width))
            .h_full()
            .flex_none()
            .child(card)
            .into_any_element()
    }

    /// Which list as tabs: everything together, the satellite's, the internet's; favourites over any of them.
    /// The user's own lists are behind the lists button.
    fn source_tabs(&self, palette: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let source = self.tv.source;
        let favourites = self.tv.view.filter == KindFilter::Favourites;
        let (satellite, internet) = (self.uses_satellite(), self.uses_internet());
        let walk = |id: &str, chip| super::dock_focus::walkable_in(Zone::Header, &self.tv.header_cursor, id, chip, palette);
        let tab = |id: &'static str, leading: Option<&'static str>, label: &str, tooltip: &str, on: bool| {
            let chip = ui::tab_chip(id, leading, label.to_owned(), on, palette).tooltip(tip(tooltip.to_owned(), *palette));
            walk(id, chip)
        };
        div()
            .flex()
            .flex_wrap()
            .gap(px(4.))
            .when(satellite && internet, |s| {
                s.child(
                    tab("source-mixed", None, t("All"), t("Satellite and internet channels in one list"), source == ListSource::Mixed)
                        .on_click(cx.listener(|app, _, _, cx| app.set_source(ListSource::Mixed, cx))),
                )
            })
            .when(satellite, |s| {
                s.child(
                    tab("source-satellite", None, t("Satellite"), t("Satellite"), source == ListSource::Satellite)
                        .on_click(cx.listener(|app, _, _, cx| app.set_source(ListSource::Satellite, cx))),
                )
            })
            .when(internet, |s| {
                s.child(
                    tab("source-iptv", None, t("Internet"), "IPTV", source == ListSource::Iptv)
                        .on_click(cx.listener(|app, _, _, cx| app.set_source(ListSource::Iptv, cx))),
                )
            })
            .child(
                tab("filter-favourites", Some(if favourites { "star-fill" } else { "star" }), t("Favourites"), t("Favourites"), favourites)
                    .on_click(cx.listener(move |app, _, _, cx| {
                        app.set_kind_filter(if favourites { KindFilter::All } else { KindFilter::Favourites }, cx)
                    })),
            )
            .into_any_element()
    }

    /// The search field when there is no title bar to carry it: typed into while it has the focus, Esc closes
    /// it, Enter opens the first channel.
    fn search_box(&self, palette: &Palette, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let focused = self.tv.search_focus.is_focused(window);
        let field = ui::search_field("search", &self.tv.view.search, t("Search channels"), focused, palette);
        super::dock_focus::walkable_in(Zone::Header, &self.tv.header_cursor, "search", field, palette)
            .flex_1()
            .min_w_0()
            .track_focus(&self.tv.search_focus)
            .on_click(cx.listener(|app, _, window, cx| {
                if app.tv.search_open {
                    window.focus(&app.tv.search_focus);
                } else {
                    app.toggle_search(window, cx);
                }
            }))
            .on_key_down(cx.listener(Self::search_key))
            .when(self.tv.search_open, |s| {
                s.child(
                    ui::icon_button("search-keyboard", "keyboard", 12., 22., 22., Some(t("On-screen keyboard").into()), palette, {
                        let weak = cx.entity().downgrade();
                        move |_, _, cx| {
                            let _ = weak.update(cx, |app, cx| app.open_search_keyboard(cx));
                            cx.stop_propagation();
                        }
                    })
                    .text_color(palette.text_tertiary),
                )
                .child(
                    ui::icon_button("search-toggle", "x", 12., 22., 22., Some(t("Search channels").into()), palette, {
                        let weak = cx.entity().downgrade();
                        move |_, window, cx| {
                            let _ = weak.update(cx, |app, cx| app.toggle_search(window, cx));
                            cx.stop_propagation();
                        }
                    })
                    .text_color(palette.text_tertiary),
                )
            })
            .into_any_element()
    }

    pub(super) fn search_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let keystroke = &event.keystroke;
        let m = &keystroke.modifiers;
        if !m.control && !m.alt && !m.shift && self.search_keyboard_key(keystroke.key.as_str(), cx) {
            cx.stop_propagation();
            return;
        }
        match keystroke.key.as_str() {
            "escape" => self.toggle_search(window, cx),
            "backspace" => {
                let mut text = self.tv.view.search.clone();
                if m.control {
                    text.clear();
                } else {
                    text.pop();
                }
                self.set_search(text, cx);
            }
            // Enter on an empty search is a wish to type, which a remote cannot: the keyboard comes up.
            "enter" if self.tv.view.search.is_empty() => self.open_search_keyboard(cx),
            "enter" => {
                if let Some(row) = self.selected_row().or_else(|| self.tv.visible.first().cloned()) {
                    self.invoke_row(row, cx);
                }
            }
            "down" => self.move_selection(1, cx),
            "up" => self.move_selection(-1, cx),
            _ => {
                let Some(typed) = keystroke.key_char.as_ref().filter(|_| !m.control && !m.alt) else { return };
                if typed.chars().all(|ch| !ch.is_control()) {
                    let text = format!("{}{typed}", self.tv.view.search);
                    self.set_search(text, cx);
                }
            }
        }
        cx.stop_propagation();
    }

    /// The panel's header: its title and count with its buttons, the search without a title bar, which list,
    /// the kinds and groups as chips, and what narrows the list.
    fn list_header(&self, bare: bool, palette: &Palette, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let view = &self.tv.view;
        let source = self.tv.source;
        let mut narrowing = view.summary(source, &self.tv.lists.sources, &self.tv.lists.categories);
        if let Some(code) = &self.tv.language {
            narrowing.push(super::playback::language_name(code));
        }
        let filters_on = !narrowing.is_empty() && !(narrowing.len() == 1 && view.filter != KindFilter::All);
        let title = if source == ListSource::Custom {
            self.tv
                .lists
                .custom_lists
                .iter()
                .find(|l| l.id == self.tv.custom_list)
                .map(|l| l.name.clone())
                .unwrap_or_else(|| t("My lists").to_owned())
        } else {
            t("Channels").to_owned()
        };
        super::dock_focus::begin_frame(Zone::Header);
        let walk = |id: &str, button| super::dock_focus::walkable_in(Zone::Header, &self.tv.header_cursor, id, button, palette);
        let weak = cx.entity().downgrade();
        let menu_button = |id: &'static str, name: &'static str, on: bool, tooltip: &str, kind: MenuKind| {
            let weak = weak.clone();
            let spot = ui::Spot::default();
            walk(id, ui::bar_button(id, name, 14., on, palette))
                .size(px(28.))
                .child(ui::spot_probe(&spot))
                .tooltip(tip(tooltip.to_owned(), *palette))
                .on_mouse_down(
                MouseButton::Left,
                move |event: &MouseDownEvent, _, cx| {
                    let at = crate::app::menus::menu_point(kind, &spot, event.position);
                    let _ = weak.update(cx, |app, cx| app.open_menu(kind, at, cx));
                    cx.stop_propagation();
                },
            )
        };
        let title_row = div()
            .flex()
            .items_center()
            .gap(px(8.))
            .child(div().flex_none().max_w(relative(0.6)).truncate().text_size(px(15.)).font_weight(FontWeight::EXTRA_BOLD).child(title))
            .child(
                ui::tabular(div())
                    .flex_1()
                    .min_w_0()
                    .text_size(px(12.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(palette.text_tertiary)
                    .when(self.tv.loaded, |s| s.child(self.tv.visible.len().to_string())),
            )
            .child(
                walk("go-to-current", ui::bar_button("go-to-current", "locate", 14., false, palette))
                    .size(px(28.))
                    .tooltip(tip(t("Go to the channel on screen"), *palette))
                    .on_click(cx.listener(|app, _, _, cx| app.go_to_current(cx))),
            )
            .child(menu_button("source-lists", "list", source == ListSource::Custom, t("My lists"), MenuKind::Lists))
            .child(menu_button("filters", "filter", filters_on, t("Filters"), MenuKind::Filters));
        let mut header = div()
            .flex_none()
            .px(px(12.))
            .pt(px(12.))
            .pb(px(8.))
            .flex()
            .flex_col()
            .gap(px(9.))
            .child(title_row)
            .when(bare, |s| s.child(self.search_box(palette, window, cx)))
            .child(self.source_tabs(palette, cx))
            .child(self.filter_chips(palette, cx));
        if !narrowing.is_empty() {
            header = header.child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .text_size(px(11.5))
                    .text_color(palette.text_secondary)
                    .child(div().flex_1().min_w_0().truncate().child(narrowing.join(" · ")))
                    .child(
                        walk("clear-filters", div().id("clear-filters"))
                            .flex_none()
                            .cursor_pointer()
                            .text_color(palette.focus)
                            .on_click(cx.listener(|app, _, _, cx| app.clear_filters(cx)))
                            .child(t("Clear filters")),
                    ),
            );
        }
        header.into_any_element()
    }

    /// The panel's foot: the signal and quality of the channel on screen, or for an internet channel its rate
    /// and what is buffered.
    fn list_footer(&mut self, palette: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let searching = self.tv.opening && self.tv.current.is_some();
        let (share, words): (Option<f32>, Vec<(String, String)>) = if self.tv.current_is_iptv() {
            let rate = self.tv.received_kbps as f32 / 1000.;
            let held = self.tv.buffered_ms as f32 / 1000.;
            (
                Some((held / BUFFER_FULL).min(1.)),
                vec![
                    ("Mb/s".to_owned(), if rate > 0. { format!("{rate:.1}") } else { "–".to_owned() }),
                    (t("Buffer").to_owned(), format!("{held:.1} s")),
                ],
            )
        } else {
            let (signal, quality) = if self.tv.current.is_some() { gauges(self.signal_status().as_ref()) } else { (None, None) };
            let figure = |v: Option<f32>| v.map_or_else(|| "–".to_owned(), |v| format!("{v:.0}%"));
            (
                signal.map(|v| v / 100.),
                vec![(t("Signal").to_owned(), figure(signal)), (t("Quality").to_owned(), figure(quality))],
            )
        };
        let mut line = ui::tabular(div()).flex_1().min_w_0().flex().items_center().gap(px(4.)).overflow_hidden().whitespace_nowrap();
        for (index, (label, value)) in words.into_iter().enumerate() {
            if index > 0 {
                line = line.child(div().text_color(palette.text_tertiary).child("·"));
            }
            line = line.child(label).child(div().font_weight(FontWeight::EXTRA_BOLD).text_color(palette.text).child(value));
        }
        div()
            .id("list-footer")
            .flex_none()
            .h(px(40.))
            .px(px(14.))
            .flex()
            .items_center()
            .gap(px(9.))
            .border_t_1()
            .border_color(glass::hairline(palette))
            .text_size(px(12.))
            .text_color(palette.text_secondary)
            .cursor_pointer()
            .tooltip(tip(self.status_details(), *palette))
            .on_click(cx.listener(|app, _, _, cx| app.open_settings_at(Some(RECEIVER_GROUP), cx)))
            .child(if searching {
                ui::spinner("list-signal-search", 16., 2.5, palette.sky, palette.track_strong).into_any_element()
            } else {
                ui::signal_ring(share, 16., 2.5, palette.sky, palette.track_strong).into_any_element()
            })
            .child(line)
            .into_any_element()
    }

    /// The internet groups the chips offer, in their order, each with its label; none for a single one. Kept
    /// until the lists, the playlist chosen or the language change.
    pub(super) fn chip_groups(&self) -> Rc<Vec<(String, String)>> {
        let lists = &self.tv.lists;
        let source = self.tv.view.iptv_source;
        let language = crate::i18n::language();
        let mut cache = self.tv.chips.groups.borrow_mut();
        if let Some((from, for_source, for_language, groups)) = cache.as_ref() {
            if from.as_ptr() == Rc::as_ptr(lists) && *for_source == source && *for_language == language {
                return groups.clone();
            }
        }
        let groups = Rc::new(group_chips(&lists.iptv, source));
        *cache = Some((Rc::downgrade(lists), source, language, groups.clone()));
        groups
    }

    /// The kinds as chips, then one chip that opens the categories or internet groups as a menu. A chosen
    /// kind clicked again goes back to all.
    fn filter_chips(&self, palette: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let view = &self.tv.view;
        let source = self.tv.source;
        let mut row = div().flex().items_center().gap(px(4.)).min_w_0();
        for kind in [KindFilter::Tv, KindFilter::Radio] {
            let on = view.filter == kind;
            let id = if kind == KindFilter::Tv { "filter-tv" } else { "filter-radio" };
            let chip = super::dock_focus::walkable_in(Zone::Header, &self.tv.header_cursor, id, ui::filter_chip(id, kind.label(), on, palette), palette);
            row = row.child(chip.on_click(cx.listener(move |app, _, _, cx| {
                app.set_kind_filter(if on { KindFilter::All } else { kind }, cx)
            })));
        }
        let categories = (source == ListSource::Satellite || source.combined()) && !self.tv.lists.categories.is_empty();
        let groups = source != ListSource::Satellite && !self.tv.lists.sources.is_empty() && !self.chip_groups().is_empty();
        if categories || groups {
            let chosen = if view.category != category_codes::ALL {
                self.tv.lists.categories.iter().find(|c| c.code == view.category).map(|c| c.name.clone())
            } else {
                view.iptv_group.as_deref().map(|g| rows::group_name(Some(g)))
            };
            let on = chosen.is_some();
            let label = chosen.unwrap_or_else(|| if categories { t("All categories").to_owned() } else { rows::group_name(None) });
            let open = self.tv.menu.is_some_and(|m| m.kind == MenuKind::Groups);
            let weak = cx.entity().downgrade();
            let groups_spot = ui::Spot::default();
            row = row.child(
                super::dock_focus::walkable_in(
                    Zone::Header,
                    &self.tv.header_cursor,
                    "filter-groups",
                    ui::filter_chip("filter-groups", label, on || open, palette),
                    palette,
                )
                    .flex_shrink()
                    .min_w_0()
                    .gap(px(5.))
                    .child(icon("chevron-down", 10.).flex_none())
                    .relative()
                    .child(ui::spot_probe(&groups_spot))
                    .on_mouse_down(MouseButton::Left, move |event: &MouseDownEvent, _, cx| {
                        let at = crate::app::menus::menu_point(MenuKind::Groups, &groups_spot, event.position);
                        let _ = weak.update(cx, |app, cx| app.open_menu(MenuKind::Groups, at, cx));
                        cx.stop_propagation();
                    }),
            );
        }
        row.into_any_element()
    }

    fn rows_or_empty(&self, palette: &Palette, cx: &mut Context<Self>) -> AnyElement {
        if !self.tv.loaded {
            return div().flex_1().into_any_element();
        }
        if self.tv.source == ListSource::Iptv && self.tv.lists.iptv.is_empty() {
            let weak = cx.entity().downgrade();
            let other = weak.clone();
            return ui::empty_state("globe", t("No internet channels yet. Add a channel, an M3U playlist or an Xtream Codes account."), palette)
                .flex_1()
                .child(ui::primary_button("add-channel", t("Add channel..."), palette).on_click(move |_, _, cx| {
                    let _ = weak.update(cx, |app, cx| app.open_settings_at(Some(MANUAL_IPTV_GROUP), cx));
                }))
                .child(ui::secondary_button("add-playlist", t("Add a playlist"), palette).on_click(move |_, _, cx| {
                    let _ = other.update(cx, |app, cx| app.open_settings_at(Some(IPTV_GROUP), cx));
                }))
                .into_any_element();
        }
        if self.tv.visible.is_empty() {
            return div().flex_1().child(ui::empty_state("search", t("No matches"), palette)).into_any_element();
        }
        let rows = self.tv.visible.clone();
        let lists = self.tv.lists.clone();
        let source = self.tv.source;
        let offset = rows::offset_of(self.tv.settings.clock_offset_minutes);
        let selected = self.tv.selected.clone();
        let current = self.tv.current.as_ref().map(|r| r.key.clone());
        let now_utc = chrono::Utc::now();
        let palette = *palette;
        let weak = cx.entity().downgrade();
        let list = uniform_list("channels", rows.len(), move |range, _, cx| {
            range
                .filter_map(|index| {
                    let row = rows.get(index)?;
                    let url = row.iptv.as_ref().or(row.backup.as_ref()).map(|c| c.logo_url.as_str()).filter(|u| !u.is_empty());
                    let logo = weak.update(cx, |app, _| app.tv.logos.get(&row.key, &row.name, url)).ok().flatten();
                    let now = lists.now_line(row, source, offset);
                    let share = lists.now_share(row, source, now_utc);
                    let on_screen = current.as_deref() == Some(row.key.as_str());
                    let chosen = selected.as_deref() == Some(row.key.as_str());
                    Some(channel_row(index, row, logo, (now, share), on_screen, chosen, source, &palette, &weak, cx))
                })
                .collect()
        })
        .track_scroll(self.tv.scroll.clone())
        .flex_1()
        .min_w_0()
        .pb(px(6.));
        ui::scroll_row(list, ui::list_scrollbar("channels-bar", &self.tv.scroll, &palette)).flex_1().into_any_element()
    }

    /// The handle between the list and the picture: a strip in the gap before the picture, clear of the
    /// list's scroll bar.
    pub(super) fn grip(&self, palette: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let dragging = self.tv.grip.is_some();
        let (rest, over) = (gpui::transparent_black(), palette.sky);
        div()
            .id("sidebar-grip")
            .group("sidebar-grip")
            .w(px(GRIP_W))
            .mr(px(-GRIP_W))
            .h_full()
            .flex_none()
            .flex()
            .items_center()
            .justify_center()
            .cursor(CursorStyle::ResizeLeftRight)
            .tooltip(tip(t("Drag to change the list's width; double-click for the default"), *palette))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|app, event: &MouseDownEvent, _, cx| {
                    app.tv.grip = Some((f32::from(event.position.x), app.tv.panel_width));
                    cx.stop_propagation();
                }),
            )
            .on_click(cx.listener(|app, event: &ClickEvent, _, cx| {
                if event.click_count() == 2 {
                    app.tv.grip = None;
                    app.tv.panel_width = DEFAULT_PANEL_WIDTH;
                    app.tv.save_setting("panel_width", DEFAULT_PANEL_WIDTH as i32);
                    cx.notify();
                }
            }))
            .child(
                div()
                    .w(px(3.))
                    .h(px(40.))
                    .rounded_full()
                    .bg(if dragging { over } else { rest })
                    .group_hover("sidebar-grip", move |s| s.bg(over)),
            )
            .into_any_element()
    }

    pub(super) fn grip_moved(&mut self, event: &MouseMoveEvent, window: &mut Window, cx: &mut Context<Self>) {
        let Some((from_x, from_percent)) = self.tv.grip else { return };
        if event.pressed_button != Some(MouseButton::Left) {
            self.grip_released(cx);
            return;
        }
        let width = f32::from(window.viewport_size().width).max(1.);
        let percent = (from_percent + (f32::from(event.position.x) - from_x) / width * 100.).clamp(15., 50.);
        if (percent - self.tv.panel_width).abs() > 0.05 {
            self.tv.panel_width = percent;
            cx.notify();
        }
    }

    pub(super) fn grip_released(&mut self, cx: &mut Context<Self>) {
        if self.tv.grip.take().is_some() {
            let percent = self.tv.panel_width.round() as i32;
            self.tv.panel_width = percent as f32;
            self.tv.save_setting("panel_width", percent);
            self.fit_window_shape(cx);
            cx.notify();
        }
    }

    /// Ctrl+B: the list beside the picture, or over it on a full screen.
    pub(super) fn toggle_sidebar(&mut self, cx: &mut Context<Self>) {
        if self.tv.was_fullscreen {
            self.tv.overlay_list = !self.tv.overlay_list;
            if self.tv.overlay_list {
                if let Some(current) = self.tv.current.clone() {
                    self.select_key(&current.key, true);
                }
            }
        } else {
            self.tv.sidebar_visible = !self.tv.sidebar_visible;
            // Without a frame the window keeps the picture's shape only while the list is closed.
            self.fit_window_shape(cx);
        }
        cx.notify();
    }
}

/// One row: its number, its logo on a rounded plate, its name with its marks, what is on and how far it has run.
/// The row on screen takes the selected gradient and the equaliser.
#[allow(clippy::too_many_arguments)]
fn channel_row(
    index: usize,
    row: &Row,
    logo: Option<std::sync::Arc<gpui::Image>>,
    (now, share): (String, Option<f32>),
    on_screen: bool,
    chosen: bool,
    source: ListSource,
    palette: &Palette,
    weak: &gpui::WeakEntity<AlptraApp>,
    cx: &mut gpui::App,
) -> AnyElement {
    // The highlighted row and the one on screen slide a name or programme that does not fit; the rest cut it.
    let slide = if chosen {
        Some(("list-chosen-name", "list-chosen-now"))
    } else if on_screen {
        Some(("list-current-name", "list-current-now"))
    } else {
        None
    };
    let name_line = match slide {
        Some((id, _)) => super::marquee::marquee(id, row.name.clone(), cx),
        None => div().truncate().child(row.name.clone()),
    };
    let now_line = match slide {
        Some((_, id)) => super::marquee::marquee(id, now, cx),
        None => div().truncate().child(now),
    };
    let mut marks = div().flex_none().flex().items_center().gap(px(5.)).text_color(palette.text_tertiary);
    if source.combined() && row.is_iptv() {
        marks = marks.child(icon("globe", 11.));
    }
    if row.scrambled() {
        marks = marks.child(icon("lock", 11.));
    } else if row.is_radio() {
        marks = marks.child(icon("music-note", 11.));
    }
    if row.favourite {
        marks = marks.child(icon("star-fill", 11.).text_color(ui::caution(palette)));
    }
    let open_row = row.clone();
    let menu_row = row.clone();
    let open = weak.clone();
    let menu = weak.clone();
    let (warm, warm_key) = (weak.clone(), row.key.clone());
    let hover = palette.caption_hover;
    let lit = glass::lit(palette);
    let lit_edge = glass::lit_edge(palette);
    div()
        .id(("channel", index))
        .h(px(ROW_HEIGHT))
        .pl(px(6.))
        .py(px(1.))
        .on_hover(move |hovered, _, cx| {
            let key = hovered.then(|| warm_key.clone());
            let _ = warm.update(cx, |app, cx| app.youtube_warm_soon(key, cx));
        })
        .child(
            div()
                .id(("channel-body", index))
                .relative()
                .size_full()
                .pl(px(4.))
                .pr(px(10.))
                .rounded(px(ui::RADIUS_ROW))
                .border_1()
                .flex()
                .items_center()
                .gap(px(10.))
                .cursor_pointer()
                .when(on_screen, |s| s.bg(lit))
                .when(chosen, |s| s.border_color(lit_edge))
                .when(!chosen, |s| s.border_color(gpui::transparent_black()))
                .when(!on_screen, |s| s.when(chosen, |s| s.bg(hover)).hover(move |s| s.bg(hover)))
                .on_click(move |event: &ClickEvent, window, cx| {
                    if event.is_right_click() {
                        return;
                    }
                    let row = open_row.clone();
                    let _ = open.update(cx, |app, cx| {
                        app.select_key(&row.key, false);
                        window.focus(&app.tv.focus);
                        app.invoke_row(row, cx);
                    });
                })
                .on_mouse_down(MouseButton::Right, move |event: &MouseDownEvent, _, cx| {
                    let row = menu_row.clone();
                    let at = event.position;
                    let _ = menu.update(cx, |app, cx| {
                        app.select_key(&row.key, false);
                        app.tv.menu_row = Some(row);
                        app.tv.menu = None;
                        app.open_menu(MenuKind::Channel, at, cx);
                    });
                    cx.stop_propagation();
                })
                .child(
                    ui::tabular(div())
                        .w(px(28.))
                        .flex_none()
                        .flex()
                        .justify_end()
                        .text_size(px(12.))
                        .font_weight(FontWeight::EXTRA_BOLD)
                        .text_color(if on_screen { palette.text } else { palette.text_tertiary })
                        .child(row.number.to_string()),
                )
                .child(ui::logo_plate(logo, row.initials(), 42., 32., palette))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .gap(px(1.))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(6.))
                                .child(name_line.flex_1().min_w_0().text_size(px(13.5)).font_weight(FontWeight::BOLD))
                                .child(marks)
                                // On the name's line, so the programme and its progress keep the row's width.
                                .when(on_screen, |s| s.child(ui::equaliser(palette))),
                        )
                        .child(now_line.text_size(px(12.)).text_color(palette.text_secondary))
                        .children(share.map(|share| ui::row_progress(Some(share), palette).mt(px(4.)))),
                ),
        )
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use alptra_engine::iptv::models::IptvChannel;

    use super::*;

    fn channels(count: usize, groups: usize) -> Vec<Row> {
        (0..count)
            .map(|i| {
                let channel = IptvChannel {
                    source_id: 1 + (i % 2) as i64,
                    name: format!("Channel {i}"),
                    group: if groups == 3 { ["beta", "Alpha", "gamma"][i % 3].to_owned() } else { format!("Group {}", (i * 31) % groups) },
                    ..Default::default()
                };
                Row::from_iptv(channel, i as i32 + 1)
            })
            .collect()
    }

    #[test]
    fn group_chips_sorted_without_case_and_deduplicated() {
        let rows = channels(12, 3);
        let all = group_chips(&rows, None);
        let names: Vec<&str> = all.iter().map(|(_, g)| g.as_str()).collect();
        assert_eq!(names, ["Alpha", "beta", "gamma"]);
        assert_eq!(group_chips(&rows, Some(2)).len(), 3);
        // One group says nothing.
        assert!(group_chips(&channels(1, 1), None).is_empty());
    }

    /// Timing of the group chips. Run with `cargo test group_chip_timings -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn group_chip_timings() {
        let rows = channels(10_000, 600);
        let started = std::time::Instant::now();
        let groups = group_chips(&rows, None);
        println!("groups of 10 000 channels: {} in {:.2} ms", groups.len(), started.elapsed().as_secs_f64() * 1000.);
    }
}
