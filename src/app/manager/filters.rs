//! The filter column on the page's left: search, lists, marks and multi-select value facets, counted over the
//! shown source's channels.

use std::collections::{BTreeSet, HashMap};

use alptra_engine::lists::channel_query::quality_of;
use alptra_engine::lists::{BackupFilter, ChannelQuery, ChannelSource, KindFilter, ManagedChannel, QualityTag, Tri};
use gpui::{div, prelude::*, px, AnyElement, ClickEvent, Context, Window};

use super::dialogs::tick_row;
use super::menu::{Act, Popup};
use super::table::quality_name;
use super::Field;
use crate::app::rows::group_name;
use crate::app::ui::{self, icon, MenuEntry};
use crate::app::AlptraApp;
use crate::i18n::{t, t_owned};
use crate::theme::Palette;

/// A filter on the values channels have.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Facet {
    Playlist,
    Country,
    Group,
    Category,
    Quality,
    Satellite,
    Transponder,
    Polarisation,
    CaSystem,
}

impl Facet {
    fn title(self) -> &'static str {
        match self {
            Self::Playlist => "Playlist",
            Self::Country => "Country",
            Self::Group => "IPTV group",
            Self::Category => "Category",
            Self::Quality => "Quality",
            Self::Satellite => "Satellite",
            Self::Transponder => "Transponder",
            Self::Polarisation => "Polarisation",
            Self::CaSystem => "Card system",
        }
    }

    fn values_of(self, channel: &ManagedChannel) -> Vec<String> {
        let satellite = channel.source == ChannelSource::Satellite;
        let internet = channel.source == ChannelSource::Iptv;
        match self {
            Self::Playlist if internet => vec![channel.playlist.clone()],
            Self::Country if internet => vec![channel.country.clone().unwrap_or_default()],
            Self::Group if internet => vec![channel.group.clone()],
            Self::Category => channel.categories.iter().map(i32::to_string).collect(),
            Self::Quality => quality_values(quality_of(channel)),
            Self::Satellite if satellite => vec![channel.satellite.clone()],
            Self::Transponder if satellite => vec![channel.transponder()],
            Self::Polarisation if satellite => vec![channel.polarisation.to_string()],
            Self::CaSystem if satellite => vec![channel.ca_system.clone()],
            _ => Vec::new(),
        }
    }

    fn label(self, value: &str, categories: &HashMap<i32, String>) -> String {
        match self {
            Self::Playlist => t_owned(value),
            Self::Country if value.is_empty() => t("No country").to_owned(),
            Self::Group => group_name(Some(value)),
            Self::Category => value.parse::<i32>().ok().and_then(|code| categories.get(&code).cloned()).unwrap_or_else(|| value.to_owned()),
            Self::Quality if value == "Unmarked" => t("Not said").to_owned(),
            Self::Quality => QualityTag::NAMED.iter().find(|(_, n)| *n == value).map_or_else(|| value.to_owned(), |(tag, _)| quality_name(*tag)),
            Self::Polarisation if value == "H" => t("Horizontal").to_owned(),
            Self::Polarisation if value == "V" => t("Vertical").to_owned(),
            Self::CaSystem if value.is_empty() => t("Free").to_owned(),
            _ => value.to_owned(),
        }
    }

    fn chosen(self, query: &ChannelQuery) -> BTreeSet<String> {
        match self {
            Self::Playlist => query.playlists.clone(),
            Self::Country => query.countries.clone(),
            Self::Group => query.groups.clone(),
            Self::Category => query.categories.iter().map(i32::to_string).collect(),
            Self::Quality => quality_values(query.qualities).into_iter().collect(),
            Self::Satellite => query.satellites.clone(),
            Self::Transponder => query.transponders.clone(),
            Self::Polarisation => query.polarisations.iter().map(char::to_string).collect(),
            Self::CaSystem => query.ca_systems.clone(),
        }
    }

    fn set(self, query: &mut ChannelQuery, values: BTreeSet<String>) {
        match self {
            Self::Playlist => query.playlists = values,
            Self::Country => query.countries = values,
            Self::Group => query.groups = values,
            Self::Category => query.categories = values.iter().filter_map(|v| v.parse().ok()).collect(),
            Self::Quality => {
                query.qualities = values.iter().fold(QualityTag::NONE, |all, v| {
                    all | QualityTag::NAMED.iter().find(|(_, n)| n == v).map_or(QualityTag::NONE, |(tag, _)| *tag)
                })
            }
            Self::Satellite => query.satellites = values,
            Self::Transponder => query.transponders = values,
            Self::Polarisation => query.polarisations = values.iter().filter_map(|v| v.chars().next()).collect(),
            Self::CaSystem => query.ca_systems = values,
        }
    }
}

/// A facet list entry: the value, its label, the lower-cased label for filtering, and its channel count.
pub struct FacetItem {
    value: String,
    label: String,
    lower: String,
    count: usize,
}

impl FacetItem {
    fn new(label: String, value: String, count: usize) -> Self {
        Self { lower: label.to_lowercase(), value, label, count }
    }
}

const FACET_ROW_H: f32 = 32.;

fn quality_values(tags: QualityTag) -> Vec<String> {
    QualityTag::NAMED.iter().filter(|(tag, _)| tags.contains(*tag)).map(|(_, name)| (*name).to_owned()).collect()
}

/// A filter of a few fixed choices, chosen from a menu.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Choice {
    MyList,
    Favourite,
    Hidden,
    Scrambled,
    Guide,
    Duplicates,
    Backup,
}

fn tri_index(tri: Tri) -> usize {
    match tri {
        Tri::Any => 0,
        Tri::Yes => 1,
        Tri::No => 2,
    }
}

fn tri_of(index: usize) -> Tri {
    match index {
        1 => Tri::Yes,
        2 => Tri::No,
        _ => Tri::Any,
    }
}

impl AlptraApp {
    fn choice_options(&self, choice: Choice) -> (Vec<String>, usize) {
        let Some(m) = self.manager.as_ref() else { return (Vec::new(), 0) };
        let tri = |value: Tri| (vec![t("Any").to_owned(), t("Yes").to_owned(), t("No").to_owned()], tri_index(value));
        match choice {
            Choice::MyList => {
                let mut options = vec![t("Any").to_owned()];
                options.extend(m.custom_lists.iter().map(|l| l.name.clone()));
                let at = m.query.custom_list.and_then(|id| m.custom_lists.iter().position(|l| l.id == id)).map_or(0, |i| i + 1);
                (options, at)
            }
            Choice::Favourite => tri(m.query.favourite),
            Choice::Hidden => tri(m.query.hidden),
            Choice::Scrambled => tri(m.query.scrambled),
            Choice::Guide => tri(m.query.guide),
            Choice::Duplicates => tri(m.query.duplicates),
            Choice::Backup => (
                ["Any", "Has one", "Has none", "Chosen by hand"].iter().map(|s| t_owned(s)).collect(),
                match m.query.backup {
                    BackupFilter::Any => 0,
                    BackupFilter::With => 1,
                    BackupFilter::Without => 2,
                    BackupFilter::Chosen => 3,
                },
            ),
        }
    }

    pub(super) fn choice_entries(&self, choice: Choice) -> Vec<MenuEntry<Act>> {
        let (options, at) = self.choice_options(choice);
        options.into_iter().enumerate().map(|(i, label)| MenuEntry::choice(label, i == at, Act::Choose(i))).collect()
    }

    pub(super) fn choice_made(&mut self, choice: Choice, index: usize, cx: &mut Context<Self>) {
        let Some(m) = self.manager.as_mut() else { return };
        let q = &mut m.query;
        match choice {
            Choice::MyList => q.custom_list = index.checked_sub(1).and_then(|i| m.custom_lists.get(i)).map(|l| l.id),
            Choice::Favourite => q.favourite = tri_of(index),
            Choice::Hidden => q.hidden = tri_of(index),
            Choice::Scrambled => q.scrambled = tri_of(index),
            Choice::Guide => q.guide = tri_of(index),
            Choice::Duplicates => q.duplicates = tri_of(index),
            Choice::Backup => {
                q.backup = match index {
                    1 => BackupFilter::With,
                    2 => BackupFilter::Without,
                    3 => BackupFilter::Chosen,
                    _ => BackupFilter::Any,
                }
            }
        }
        self.manager_filter(None, None, false, cx);
    }

    fn open_facet(&mut self, facet: Facet, at: gpui::Point<gpui::Pixels>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(m) = self.manager.as_ref() else { return };
        let names = super::table::category_names(&m.categories);
        let mut counts: HashMap<String, usize> = HashMap::new();
        for e in m.rows.iter().filter(|e| m.query.source.is_none_or(|s| e.channel.source == s)) {
            for value in facet.values_of(&e.channel) {
                *counts.entry(value).or_insert(0) += 1;
            }
        }
        let mut items: Vec<FacetItem> =
            counts.into_iter().map(|(value, count)| FacetItem::new(facet.label(&value, &names), value, count)).collect();
        items.sort_by(|a, b| b.count.cmp(&a.count).then_with(|| a.lower.cmp(&b.lower)));
        // A previously chosen value that no longer exists stays selectable so it can be cleared.
        for value in facet.chosen(&m.query) {
            if !items.iter().any(|item| item.value == value) {
                items.insert(0, FacetItem::new(facet.label(&value, &names), value, 0));
            }
        }
        let mut narrow = Field::new(cx);
        narrow.placeholder = "Narrow down";
        let focus = narrow.focus.clone();
        if let Some(m) = self.manager.as_mut() {
            m.popup = Some(Popup::Facet { at, facet, narrow, items });
        }
        window.focus(&focus);
        cx.notify();
    }

    fn facet_toggled(&mut self, value: String, cx: &mut Context<Self>) {
        let Some(m) = self.manager.as_mut() else { return };
        let Some(Popup::Facet { facet, .. }) = m.popup.as_ref() else { return };
        let facet = *facet;
        let mut chosen = facet.chosen(&m.query);
        if !chosen.remove(&value) {
            chosen.insert(value);
        }
        facet.set(&mut m.query, chosen);
        self.manager_filter_soon(cx);
    }

    fn facet_cleared(&mut self, cx: &mut Context<Self>) {
        let Some(m) = self.manager.as_mut() else { return };
        let Some(Popup::Facet { facet, .. }) = m.popup.as_ref() else { return };
        let facet = *facet;
        facet.set(&mut m.query, BTreeSet::new());
        self.manager_filter(None, None, false, cx);
    }

    fn facet_key(&mut self, event: &gpui::KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        cx.stop_propagation();
        if event.keystroke.key == "escape" {
            self.close_manager_popup(cx);
            window.focus(&self.tv.focus);
            return;
        }
        if let Some(Popup::Facet { narrow, .. }) = self.manager.as_mut().and_then(|m| m.popup.as_mut()) {
            if narrow.key(event, cx) {
                cx.notify();
            }
        }
    }

    pub(super) fn facet_card(&mut self, palette: &Palette, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let Some(m) = self.manager.as_ref() else { return div().into_any_element() };
        let Some(Popup::Facet { facet, narrow, items, .. }) = m.popup.as_ref() else { return div().into_any_element() };
        let chosen = facet.chosen(&m.query);
        let text = narrow.text.trim().to_lowercase();
        let weak = cx.entity().downgrade();
        let scroll = ui::kept_scroll("facet-items-scroll", window, cx);
        let found: Vec<&FacetItem> = items.iter().filter(|item| text.is_empty() || item.lower.contains(&text)).collect();
        // Only rows near the viewport are built (a playlist can have thousands of groups).
        let start = (scroll.bounds().size.height > px(0.)).then(|| scroll.bounds().top());
        let shown = ui::rows_in_view(&scroll, start, found.len(), FACET_ROW_H, 40);
        let rows = ui::rows_with_room(shown, found.len(), FACET_ROW_H, 0., |index| {
            let item = found[index];
            let on = chosen.contains(&item.value);
            let value = item.value.clone();
            let toggle = weak.clone();
            tick_row(("facet-item", index), &item.label, on, false, palette)
                .h(px(FACET_ROW_H))
                .child(ui::tabular(div()).flex_none().text_size(px(11.)).text_color(palette.text_tertiary).child(super::table::grouped(item.count)))
                .on_click(move |_, _, cx| {
                    let value = value.clone();
                    let _ = toggle.update(cx, |app, cx| app.facet_toggled(value, cx));
                })
                .into_any_element()
        });
        let list = ui::scroll_column("facet-items", &scroll).children(rows);
        let focus = narrow.focus.clone();
        let key = weak.clone();
        let clear = weak.clone();
        ui::menu_sheet(palette)
            .w(px(300.))
            .max_w(px(300.))
            .p(px(10.))
            .gap(px(8.))
            .child(ui::section_heading(t(facet.title()), palette).px(px(4.)).pt(px(2.)))
            .child(
                narrow
                    .search_view("facet-narrow", palette, window)
                    .on_click(move |_, window, _| window.focus(&focus))
                    .on_key_down(move |event, window, cx| {
                        let _ = key.update(cx, |app, cx| app.facet_key(event, window, cx));
                    }),
            )
            .child(ui::scroll_row(list, ui::scrollbar("facet-items-bar", &scroll, palette)).max_h(px(380.)).mr(px(-8.)))
            .child(div().flex().justify_end().child(
                super::dialogs::dialog_button("facet-clear", t("Clear"), false, palette).on_click(move |_, _, cx| {
                    let _ = clear.update(cx, |app, cx| app.facet_cleared(cx));
                }),
            ))
            .into_any_element()
    }

    pub(super) fn filters_column(&mut self, palette: &Palette, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let Some(m) = self.manager.as_ref() else { return div().into_any_element() };
        let weak = cx.entity().downgrade();
        let search_focus = m.search.focus.clone();
        let search_key = weak.clone();
        let search = m
            .search
            .search_view("manager-search", palette, window)
            .on_click(move |_, window, _| window.focus(&search_focus))
            .on_key_down(move |event, window, cx| {
                let _ = search_key.update(cx, |app, cx| app.manager_search_key(event, window, cx));
            });

        let list_value = if m.query.mixed {
            0
        } else {
            match m.query.source {
                Some(ChannelSource::Satellite) => 1,
                Some(ChannelSource::Iptv) => 2,
                None => 0,
            }
        };
        let kind_value = match m.query.kind {
            KindFilter::Any => 0,
            KindFilter::Tv => 1,
            KindFilter::Radio => 2,
        };
        let filters_scroll = m.filters_scroll.clone();
        let mut column = ui::scroll_column("manager-filters", &filters_scroll)
            .pl(px(14.))
            .pr(px(4.))
            .pb(px(32.))
            .gap(px(10.))
            .child(search)
            .child(segments(
                "manager-list",
                t("List"),
                &[t("All"), t("Satellite"), "IPTV"],
                list_value,
                palette,
                {
                    let weak = weak.clone();
                    move |index, cx| {
                        let _ = weak.update(cx, |app, cx| {
                            if let Some(m) = app.manager.as_mut() {
                                m.query.mixed = index == 0;
                                m.query.source = match index {
                                    1 => Some(ChannelSource::Satellite),
                                    2 => Some(ChannelSource::Iptv),
                                    _ => None,
                                };
                            }
                            app.manager_filter(None, None, false, cx);
                        });
                    }
                },
            ))
            .child(chips(vec![self.facet_button(Facet::Playlist, palette, cx)]))
            .child(segments(
                "manager-kind",
                t("Kind"),
                &[t("All"), t("TV"), t("Radio")],
                kind_value,
                palette,
                {
                    let weak = weak.clone();
                    move |index, cx| {
                        let _ = weak.update(cx, |app, cx| {
                            if let Some(m) = app.manager.as_mut() {
                                m.query.kind = match index {
                                    1 => KindFilter::Tv,
                                    2 => KindFilter::Radio,
                                    _ => KindFilter::Any,
                                };
                            }
                            app.manager_filter(None, None, false, cx);
                        });
                    }
                },
            ));
        if !m.custom_lists.is_empty() {
            column = column.child(self.choice_row(Choice::MyList, t("My list"), palette, cx));
        }
        column = column
            .child(heading(t("Marks"), palette))
            .child(self.choice_row(Choice::Favourite, t("Favourite"), palette, cx))
            .child(self.choice_row(Choice::Hidden, t("Hidden from the list"), palette, cx))
            .child(self.choice_row(Choice::Scrambled, t("Scrambled"), palette, cx))
            .child(heading(t("Grouping"), palette))
            .child(chips(vec![
                self.facet_button(Facet::Country, palette, cx),
                self.facet_button(Facet::Group, palette, cx),
                self.facet_button(Facet::Category, palette, cx),
            ]))
            .child(heading(t("Broadcast"), palette))
            .child(chips(vec![
                self.facet_button(Facet::Quality, palette, cx),
                self.facet_button(Facet::Satellite, palette, cx),
                self.facet_button(Facet::Transponder, palette, cx),
                self.facet_button(Facet::Polarisation, palette, cx),
                self.facet_button(Facet::CaSystem, palette, cx),
            ]))
            .child(heading(t("Matching and guide"), palette))
            .child(self.choice_row(Choice::Guide, t("Guide information"), palette, cx))
            .child(self.choice_row(Choice::Duplicates, t("Same name more than once"), palette, cx))
            .child(self.choice_row(Choice::Backup, t("Internet source"), palette, cx));
        let narrowed = !m.query.is_empty();
        let title = div()
            .flex_none()
            .h(px(52.))
            .px(px(14.))
            .flex()
            .items_center()
            .gap(px(8.))
            .child(icon("filter", 15.).text_color(if narrowed { palette.sky } else { palette.text_secondary }))
            .child(ui::panel_title(t("Filters")).flex_1())
            .when(narrowed, |s| s.child(div().size(px(7.)).rounded_full().bg(palette.sky).shadow(crate::app::glass::sky_glow(palette))));
        ui::side_panel(palette)
            .size_full()
            .overflow_hidden()
            .flex()
            .flex_col()
            .child(title)
            .child(ui::scroll_row(column, ui::scrollbar("manager-filters-bar", &filters_scroll, palette)).flex_1())
            .into_any_element()
    }

    /// A value filter as a chip: highlighted with the chosen count, opens a menu on click.
    fn facet_button(&self, facet: Facet, palette: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let count = self.manager.as_ref().map_or(0, |m| facet.chosen(&m.query).len());
        let title = t(facet.title());
        let caption = if count > 0 { format!("{title}  ·  {count}") } else { title.to_owned() };
        let weak = cx.entity().downgrade();
        ui::filter_chip(("facet", facet as usize), caption, count > 0, palette)
            .gap(px(5.))
            .child(icon("chevron-down", 10.))
            .on_click(move |event: &ClickEvent, window, cx| {
                let at = event.position();
                let _ = weak.update(cx, |app, cx| app.open_facet(facet, at, window, cx));
            })
            .into_any_element()
    }

    /// A fixed-choice filter: its name and the choice as a chip, highlighted when it narrows the table.
    fn choice_row(&self, choice: Choice, title: &str, palette: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let (options, at) = self.choice_options(choice);
        let weak = cx.entity().downgrade();
        div()
            .flex()
            .items_center()
            .gap(px(8.))
            .child(div().flex_1().min_w_0().truncate().text_size(px(13.)).text_color(palette.text_secondary).child(title.to_owned()))
            .child(
                ui::filter_chip(("choice", choice as usize), options.get(at).cloned().unwrap_or_default(), at != 0, palette)
                    .max_w(px(140.))
                    .gap(px(5.))
                    .child(icon("chevron-down", 10.))
                    .on_click(move |event: &ClickEvent, _, cx| {
                        let at = event.position();
                        let _ = weak.update(cx, |app, cx| {
                            if let Some(m) = app.manager.as_mut() {
                                m.popup = Some(Popup::Choice { at, choice });
                                cx.notify();
                            }
                        });
                    }),
            )
            .into_any_element()
    }
}

fn heading(text: &str, palette: &Palette) -> AnyElement {
    ui::section_rule(text, None, palette).mt(px(10.)).into_any_element()
}

/// Chips that wrap onto more lines.
fn chips(list: Vec<AnyElement>) -> AnyElement {
    div().flex().flex_wrap().gap(px(6.)).children(list).into_any_element()
}

/// A segmented choice under its title, one of which is always on.
fn segments(
    id: &'static str,
    title: &str,
    options: &[&str],
    current: usize,
    palette: &Palette,
    set: impl Fn(usize, &mut gpui::App) + Clone + 'static,
) -> AnyElement {
    let mut row = ui::segmented(palette).w_full();
    for (index, label) in options.iter().enumerate() {
        let set = set.clone();
        row = row.child(
            ui::segment((id, index), None, Some((*label).to_owned().into()), index == current, palette)
                .flex_1()
                .min_w_0()
                .on_click(move |_, _, cx| set(index, cx)),
        );
    }
    div()
        .flex()
        .flex_col()
        .gap(px(6.))
        .child(ui::section_heading(title, palette))
        .child(row)
        .into_any_element()
}
