//! The title bar's search: what it finds among the channels (by name, number or what is on now) and the films
//! and series, in a list under it. A choice opens it; the channel list is left as it is.

use gpui::{anchored, deferred, div, point, prelude::*, px, AnyElement, App, Context, Entity, FontWeight, KeyDownEvent, Window};

use super::rows::{self, Row};
use super::text_input::{TextInput, TextInputEvent};
use super::ui::{self, icon};
use super::vod::QuickTitle;
use super::{glass, AlptraApp};
use crate::i18n::t;
use crate::theme::Palette;

const CHANNELS: usize = 6;
const TITLES: usize = 4;
const FILTERS: usize = 4;
/// The list's narrowest; it is the field's width when the field is wider.
const LIST_W: f32 = 320.;
/// The list's tallest; past it, it scrolls.
const LIST_MAX_H: f32 = 420.;

#[derive(Clone)]
pub enum Hit {
    /// A channel, and what is on it now when that is what matched.
    Channel(Box<Row>, String),
    Title(QuickTitle),
    /// Something the channel list or the films page can be narrowed to.
    Filter(Filter),
}

#[derive(Clone)]
pub enum Filter {
    /// A satellite category: its code and name.
    Category(i32, String),
    /// A playlist group: as stored, as shown, and how many channels it has.
    Group(String, String, usize),
    /// A language of the internet channels: its code, its name, how many channels.
    Language(String, String, usize),
    /// A category of films (true) or series, its name, how many titles.
    Titles(bool, String, usize),
}

impl AlptraApp {
    /// What the search finds now, in the order it is listed.
    fn quick_hits(&mut self, cx: &mut Context<Self>) -> Vec<Hit> {
        let query = super::vod::fold(self.tv.quick_text.trim());
        if query.is_empty() {
            return Vec::new();
        }
        let offset = rows::offset_of(self.tv.settings.clock_offset_minutes);
        let lists = self.tv.lists.clone();
        let mut seen = std::collections::HashSet::new();
        let mut groups: std::collections::BTreeMap<String, usize> = std::collections::BTreeMap::new();
        let mut languages: std::collections::BTreeMap<String, usize> = std::collections::BTreeMap::new();
        for channel in lists.iptv.iter().filter_map(|r| r.iptv.as_ref()) {
            if !channel.group.trim().is_empty() {
                *groups.entry(channel.group.clone()).or_default() += 1;
            }
            for code in channel.languages() {
                *languages.entry(code.to_lowercase()).or_default() += 1;
            }
        }
        let mut named = Vec::new();
        let mut showing = Vec::new();
        for row in lists.satellite.iter().chain(lists.iptv.iter()) {
            if !seen.insert(row.key.clone()) {
                continue;
            }
            let name = super::vod::fold(&row.name);
            if name.contains(&query) || row.number.to_string() == query {
                named.push((!name.starts_with(&query), name.len(), row));
            } else if showing.len() < CHANNELS {
                let source = if row.satellite.is_some() { rows::ListSource::Satellite } else { rows::ListSource::Iptv };
                let now = lists.now_line(row, source, offset);
                if super::vod::fold(&now).contains(&query) {
                    showing.push((row, now));
                }
            }
        }
        named.sort_by_key(|(later, len, row)| (*later, *len, row.number));
        let mut hits: Vec<Hit> = named.into_iter().take(CHANNELS).map(|(_, _, row)| Hit::Channel(Box::new(row.clone()), String::new())).collect();
        let room = CHANNELS.saturating_sub(hits.len());
        hits.extend(showing.into_iter().take(room).map(|(row, now)| Hit::Channel(Box::new(row.clone()), now)));
        let mut filters = Vec::new();
        for category in &lists.categories {
            if category.code != alptra_engine::catalog::category_codes::ALL && super::vod::fold(&category.name).contains(&query) {
                filters.push(Filter::Category(category.code, category.name.clone()));
            }
        }
        for (group, count) in groups {
            let label = rows::group_name(Some(&group));
            if super::vod::fold(&label).contains(&query) || super::vod::fold(&group).contains(&query) {
                filters.push(Filter::Group(group, label, count));
            }
        }
        for (code, count) in languages {
            let label = super::playback::language_name(&code);
            if code == query || (query.chars().count() >= 2 && super::vod::fold(&label).contains(&query)) {
                filters.push(Filter::Language(code, label, count));
            }
        }
        filters.truncate(FILTERS);
        let typed = self.tv.quick_text.clone();
        let room = (FILTERS + 2).saturating_sub(filters.len());
        filters.extend(self.vod_quick_categories(&typed, room.min(FILTERS)).into_iter().map(|(movie, name, count)| Filter::Titles(movie, name, count)));
        hits.extend(filters.into_iter().map(Hit::Filter));
        hits.extend(self.vod_quick_titles(&typed, TITLES, cx).into_iter().map(Hit::Title));
        hits
    }

    /// The field, made the first time it is asked for.
    pub(super) fn quick_input(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Entity<TextInput> {
        if let Some((input, _)) = &self.tv.quick_input {
            return input.clone();
        }
        let selection = glass::selection();
        let input = cx.new(|cx| {
            let mut input = TextInput::new(window, cx).with_placeholder(t("Search channels, programmes, films")).max_chars(80);
            input.set_selection_color(selection);
            input
        });
        let subscription = cx.subscribe_in(&input, window, |app, input, event, window, cx| match event {
            TextInputEvent::Changed => {
                app.tv.quick_text = input.read(cx).text().to_owned();
                app.tv.quick_selected = 0;
                cx.notify();
            }
            TextInputEvent::Submitted => {
                let hits = app.quick_hits(cx);
                if let Some(hit) = hits.get(app.tv.quick_selected.min(hits.len().saturating_sub(1))).cloned() {
                    app.open_hit(hit, window, cx);
                }
            }
            TextInputEvent::Blurred => cx.notify(),
        });
        self.tv.quick_input = Some((input.clone(), subscription));
        input
    }

    /// Whether the field has the keyboard.
    pub(super) fn quick_focused(&self, window: &Window, cx: &App) -> bool {
        self.tv.quick_input.as_ref().is_some_and(|(input, _)| input.read(cx).is_focused(window))
    }

    /// Ctrl+K, or a click on the field: the keyboard to it; the catalogue starts being read.
    pub(super) fn focus_quick_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let input = self.quick_input(window, cx);
        input.read(cx).focus(window);
        self.vod_read_quick_index(cx);
        cx.notify();
    }

    /// Empties the field; the keyboard stays where it is.
    pub(super) fn clear_quick_search(&mut self, cx: &mut Context<Self>) {
        self.tv.quick_text.clear();
        self.tv.quick_selected = 0;
        if let Some((input, _)) = &self.tv.quick_input {
            input.update(cx, |input, cx| input.set_text("", cx));
        }
    }

    fn close_quick_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.clear_quick_search(cx);
        window.focus(&self.tv.focus);
        cx.notify();
    }

    /// What the field leaves to the list: the arrows through the results and Escape. Editing is the field's.
    pub(super) fn quick_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        match event.keystroke.key.as_str() {
            "escape" => self.close_quick_search(window, cx),
            "down" => self.tv.quick_selected += 1,
            "up" => self.tv.quick_selected = self.tv.quick_selected.saturating_sub(1),
            _ => return,
        }
        cx.stop_propagation();
        cx.notify();
    }

    /// Where a channel comes from: its satellite, or the internet list it is on.
    fn row_source(&mut self, row: &Row) -> String {
        if let Some(channel) = &row.satellite {
            let name = self.satellite_name(channel.satellite_id);
            return if name.is_empty() { t("Satellite").to_owned() } else { name };
        }
        row.iptv
            .as_ref()
            .and_then(|c| self.tv.lists.sources.iter().find(|s| s.id == c.source_id))
            .map(|s| crate::i18n::t_owned(&s.name))
            .unwrap_or_default()
    }

    fn open_hit(&mut self, hit: Hit, window: &mut Window, cx: &mut Context<Self>) {
        self.close_quick_search(window, cx);
        match hit {
            Hit::Channel(row, _) => {
                if self.destination() != super::chrome::Destination::Tv {
                    self.leave_for_tv(window, cx);
                }
                self.select_key(&row.key, true);
                self.invoke_row(*row, cx);
            }
            Hit::Title(title) => self.vod_show_title(title, cx),
            Hit::Filter(Filter::Titles(movie, name, _)) => self.vod_show_category(movie, name, cx),
            Hit::Filter(filter) => self.narrow_to(filter, window, cx),
        }
    }

    /// The channel list narrowed by what was chosen, on the list that has it, and shown.
    fn narrow_to(&mut self, filter: Filter, window: &mut Window, cx: &mut Context<Self>) {
        if self.destination() != super::chrome::Destination::Tv {
            self.leave_for_tv(window, cx);
        }
        let source = self.tv.source;
        match filter {
            Filter::Category(code, _) => {
                if !matches!(source, rows::ListSource::Satellite | rows::ListSource::Mixed) {
                    self.set_source(rows::ListSource::Satellite, cx);
                }
                self.set_category(code, cx);
            }
            Filter::Group(group, _, _) => {
                if !matches!(source, rows::ListSource::Iptv | rows::ListSource::Mixed) {
                    self.set_source(rows::ListSource::Iptv, cx);
                }
                self.set_iptv_group(Some(group), cx);
            }
            Filter::Language(code, _, _) => {
                if !matches!(source, rows::ListSource::Iptv | rows::ListSource::Mixed) {
                    self.set_source(rows::ListSource::Iptv, cx);
                }
                self.tv.language = Some(code);
                self.filter_changed(cx);
            }
            Filter::Titles(..) => {}
        }
        if !self.tv.sidebar_visible {
            self.toggle_sidebar(cx);
        }
    }

    /// The list under the field while it has the keyboard and something typed.
    pub(super) fn quick_layer(&mut self, palette: &Palette, window: &mut Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        if !self.quick_focused(window, cx) || self.tv.quick_text.trim().is_empty() {
            self.tv.quick_shown = None;
            return None;
        }
        let field = self.tv.quick_spot.get()?;
        let hits = self.quick_hits(cx);
        let selected = self.tv.quick_selected.min(hits.len().saturating_sub(1));
        self.tv.quick_selected = selected;
        // Only when the choice moves, so the wheel is left alone.
        if self.tv.quick_shown != Some(selected) {
            self.tv.quick_shown = Some(selected);
            self.tv.quick_scroll.scroll_to_item(selected);
        }
        let width = LIST_W.max(f32::from(field.size.width));
        let viewport = window.viewport_size();
        // From the field's left edge, as wide as the field; kept inside the window.
        let left = f32::from(field.left()).min(f32::from(viewport.width) - width - 8.).max(8.);
        let top = field.bottom() + px(6.);
        let at = point(px(left), top);
        let room = (f32::from(viewport.height - top) - 8. - 12.).clamp(120., LIST_MAX_H);

        // One child a hit, its heading in it, so a hit's place is its index.
        let mut list = div()
            .id("quick-rows")
            .max_h(px(room))
            .overflow_y_scroll()
            .track_scroll(&self.tv.quick_scroll)
            .flex()
            .flex_col();
        let offset = rows::offset_of(self.tv.settings.clock_offset_minutes);
        let mut heading = None;
        for (index, hit) in hits.iter().enumerate() {
            let section = match hit {
                Hit::Channel(..) => t("Channels"),
                Hit::Filter(Filter::Language(..)) => t("Language"),
                Hit::Filter(_) => t("Categories"),
                Hit::Title(title) if title.movie => t("Movies"),
                Hit::Title(_) => t("Series"),
            };
            let title = (heading != Some(section)).then(|| {
                heading = Some(section);
                ui::section_heading(section, palette).px(px(12.)).pt(px(8.)).pb(px(4.))
            });
            let mut source = None;
            let (mark, name, detail) = match hit {
                Hit::Channel(row, now) => {
                    source = Some(self.row_source(row));
                    let url = row.iptv.as_ref().or(row.backup.as_ref()).map(|c| c.logo_url.as_str()).filter(|u| !u.is_empty());
                    let logo = self.tv.logos.get(&row.key, &row.name, url);
                    let source = if row.satellite.is_some() { rows::ListSource::Satellite } else { rows::ListSource::Iptv };
                    let line = if now.is_empty() { self.tv.lists.now_line(row, source, offset) } else { now.clone() };
                    (
                        ui::logo_plate(logo, row.initials(), 40., 30., palette).into_any_element(),
                        format!("{}  {}", row.number, row.name),
                        line,
                    )
                }
                Hit::Filter(filter) => {
                    let (glyph, name, detail) = match filter {
                        Filter::Category(_, name) => ("filter", name.clone(), format!("{} · {}", t("Channel list"), t("Satellite"))),
                        Filter::Group(_, label, count) => ("filter", label.clone(), format!("{} · {}", t("Channel list"), crate::i18n::f("{0} channels", &[count]))),
                        Filter::Language(_, label, count) => ("globe", label.clone(), format!("{} · {}", t("Channel list"), crate::i18n::f("{0} channels", &[count]))),
                        Filter::Titles(movie, name, count) => (
                            if *movie { "film" } else { "clapperboard" },
                            name.clone(),
                            format!("{} · {}", if *movie { t("Movies") } else { t("Series") }, crate::i18n::f("{0} titles", &[count])),
                        ),
                    };
                    let mark = div()
                        .w(px(40.))
                        .h(px(30.))
                        .flex_none()
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded(px(ui::RADIUS_ROW))
                        .bg(ui::alt_fill(palette))
                        .child(icon(glyph, 15.).text_color(palette.focus))
                        .into_any_element();
                    (mark, name, detail)
                }
                Hit::Title(title) => {
                    let mark = div()
                        .w(px(40.))
                        .h(px(30.))
                        .flex_none()
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded(px(ui::RADIUS_ROW))
                        .bg(ui::alt_fill(palette))
                        .child(icon(if title.movie { "film" } else { "clapperboard" }, 15.).text_color(palette.text_secondary))
                        .into_any_element();
                    let detail = [title.year.as_str(), title.category.as_str()].iter().filter(|s| !s.is_empty()).copied().collect::<Vec<_>>().join(" · ");
                    (mark, title.name.clone(), detail)
                }
            };
            let chosen = index == selected;
            let open = hit.clone();
            list = list.child(div().flex().flex_col().children(title).child(
                div()
                    .id(("quick-hit", index))
                    .mx(px(6.))
                    .px(px(6.))
                    .py(px(5.))
                    .flex()
                    .items_center()
                    .gap(px(10.))
                    .rounded(px(ui::RADIUS_ROW))
                    .cursor_pointer()
                    .when(chosen, |s| s.bg(glass::lit(palette)))
                    .when(!chosen, |s| s.hover(|s| s.bg(palette.caption_hover)))
                    .child(mark)
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .child(div().truncate().text_size(px(13.)).font_weight(FontWeight::SEMIBOLD).child(name))
                            .when(!detail.is_empty(), |s| {
                                s.child(div().truncate().text_size(px(11.5)).text_color(palette.text_secondary).child(detail))
                            }),
                    )
                    .children(source.filter(|s| !s.is_empty()).map(|source| {
                        div()
                            .flex_none()
                            .max_w(px(150.))
                            .truncate()
                            .text_size(px(11.))
                            .text_color(palette.text_tertiary)
                            .child(source)
                    }))
                    // Before the field loses the keyboard to the click.
                    .on_mouse_down(
                        gpui::MouseButton::Left,
                        cx.listener(move |app, _, window, cx| {
                            app.open_hit(open.clone(), window, cx);
                            cx.stop_propagation();
                        }),
                    ),
            ));
        }
        let mut sheet = ui::menu_sheet(palette).w(px(width)).py(px(6.)).flex().flex_col().child(list);
        if hits.is_empty() {
            sheet = sheet.child(div().px(px(14.)).py(px(10.)).text_size(px(12.5)).text_color(palette.text_secondary).child(t("No matches")));
        }
        // A click elsewhere puts it away; on the field itself the field takes the keyboard back.
        let sheet = sheet.on_mouse_down_out(cx.listener(move |app, event: &gpui::MouseDownEvent, window, cx| {
            if !field.contains(&event.position) {
                window.focus(&app.tv.focus);
                cx.notify();
            }
        }));
        // Kept under the field: a list taller than the room would otherwise turn above it.
        let place = anchored().position(at).snap_to_window_with_margin(px(8.));
        Some(deferred(place.child(sheet)).with_priority(2).into_any_element())
    }
}
