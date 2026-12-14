//! A film's information screen and a series' seasons and episodes.

use std::sync::Arc;

use gpui::{
    div, img, linear_color_stop, linear_gradient, prelude::*, px, AnyElement, ClickEvent, Context, Div, FontWeight,
    ObjectFit, RenderImage, ScrollHandle, SharedString, Window,
};

use super::catalogue;
use super::page::{Detail, MovieDetail, SeriesDetail};
use super::posters::{BANNER_WIDTH, DETAIL_WIDTH};
use super::view::{page_ground, pill_button, section_label, Look};
use crate::app::glass;
use crate::app::ui::{self, icon};
use crate::app::AlptraApp;
use crate::i18n::{self, f, t};
use crate::theme::Palette;

/// Height of the soft poster backdrop behind a detail header.
const BACKDROP_H: f32 = 460.;

/// The poster again, small and stretched to read as a blur, dimmed under a navy gradient into the page background.
fn backdrop(image: Option<Arc<RenderImage>>, palette: &Palette) -> Div {
    let ground = page_ground(palette);
    let tint = if palette.dark { glass::picture_fade(1.) } else { ground };
    div()
        .absolute()
        .top_0()
        .left_0()
        .right_0()
        .h(px(BACKDROP_H))
        .overflow_hidden()
        .children(image.map(|image| img(image).absolute().inset_0().size_full().object_fit(ObjectFit::Cover).opacity(0.34)))
        .child(div().absolute().inset_0().bg(linear_gradient(
            90.,
            linear_color_stop(tint.opacity(0.9), 0.),
            linear_color_stop(tint.opacity(0.25), 1.),
        )))
        .child(div().absolute().inset_0().bg(linear_gradient(
            180.,
            linear_color_stop(ground.opacity(0.1), 0.),
            linear_color_stop(ground, 1.),
        )))
}

/// A poster in its rounded frame, or the film icon when there is none.
fn poster_frame(image: Option<Arc<RenderImage>>, width: f32, height: f32, palette: &Palette) -> Div {
    div()
        .relative()
        .flex_none()
        .w(px(width))
        .h(px(height))
        .rounded(px(ui::RADIUS_PANEL))
        .bg(glass::card(palette))
        .shadow(glass::panel_depth(palette))
        .shadow_2xl()
        .flex()
        .items_center()
        .justify_center()
        .map(|s| match image {
            // Images are not clipped by the parent's rounded corners, so they round their own.
            Some(image) => s.child(img(image).absolute().inset_0().size_full().rounded(px(ui::RADIUS_PANEL)).object_fit(ObjectFit::Cover)),
            None => s.child(icon("film", 36.).text_color(palette.text_tertiary)),
        })
        .child(div().absolute().inset_0().rounded(px(ui::RADIUS_PANEL)).border_1().border_color(glass::picture_edge()))
}

/// A fact chip beside a title, like the chips on the poster: year, rating, genre.
fn fact(leading: Option<(&'static str, gpui::Hsla)>, text: impl Into<SharedString>, palette: &Palette) -> Div {
    ui::tabular(div())
        .flex_none()
        .h(px(22.))
        .px(px(8.))
        .flex()
        .items_center()
        .gap(px(5.))
        .rounded(px(ui::RADIUS_BADGE))
        .bg(if palette.dark { glass::picture_chip() } else { palette.raised })
        .border_1()
        .border_color(if palette.dark { glass::ink(0.14) } else { glass::hairline(palette) })
        .text_size(px(11.))
        .font_weight(FontWeight::EXTRA_BOLD)
        .text_color(palette.text_secondary)
        .when_some(leading, |s, (name, colour)| s.child(icon(name, 12.).text_color(colour)))
        .child(text.into())
}

impl AlptraApp {
    pub(super) fn vod_detail_view(&mut self, palette: &Palette, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        match self.vod.page.as_ref().and_then(|p| p.detail.as_ref()) {
            Some(Detail::Movie(_)) => {
                let scroll = ui::kept_scroll("vod-movie-detail-scroll", window, cx);
                let body = self.vod_movie_detail(&scroll, palette, cx);
                with_bar(body, "vod-movie-detail-bar", &scroll, palette)
            }
            Some(Detail::Series(_)) => {
                let scroll = ui::kept_scroll("vod-episodes-scroll", window, cx);
                let seasons = ui::kept_scroll("vod-seasons-scroll", window, cx);
                let body = self.vod_series_detail(&scroll, &seasons, palette, cx);
                with_bar(body, "vod-episodes-bar", &scroll, palette)
            }
            None => div().into_any_element(),
        }
    }

    fn vod_back_button(&self, palette: &Palette, cx: &mut Context<Self>) -> impl IntoElement {
        ui::bar_button("vod-detail-back", "arrow-left", 16., false, palette)
            .bg(glass::pane(palette))
            .border_1()
            .border_color(glass::hairline(palette))
            .tooltip(ui::tip(t("Back"), *palette))
            .on_click(cx.listener(|app, _: &ClickEvent, _, cx| {
                if let Some(page) = app.vod_page() {
                    page.detail = None;
                }
                cx.notify();
            }))
    }

    fn vod_movie_detail(&mut self, scroll: &ScrollHandle, palette: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let Some(page) = self.vod.page.as_ref() else { return div().into_any_element() };
        let Some(Detail::Movie(detail)) = page.detail.as_ref() else { return div().into_any_element() };
        let Some(movie) = page.catalogue().and_then(|c| c.movies.get(detail.movie).cloned()) else {
            return div().into_any_element();
        };
        let texts = movie_texts(detail, &movie);
        let poster = self.vod.posters.get(&movie.poster_url, DETAIL_WIDTH);
        let soft = self.vod.posters.get(&movie.poster_url, BANNER_WIDTH);
        let back = self.vod_back_button(palette, cx);
        let amber = ui::caution(palette);
        let facts = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(px(6.))
            .when(!movie.year.is_empty(), |s| s.child(fact(Some(("calendar", palette.text_tertiary)), movie.year.clone(), palette)))
            .when_some(texts.rating, |s, rating| s.child(fact(Some(("star-fill", amber)), rating, palette)))
            .children(texts.genres.into_iter().map(|genre| fact(None, genre, palette)));
        let mut text = div()
            .flex_1()
            .min_w_0()
            .pt(px(8.))
            .flex()
            .flex_col()
            .gap(px(14.))
            .child(
                div()
                    .text_size(px(34.))
                    .line_height(px(40.))
                    .font_weight(FontWeight::EXTRA_BOLD)
                    .line_clamp(3)
                    .child(movie.name.clone()),
            )
            .child(facts);
        if !texts.plot.is_empty() {
            text = text.child(
                div().max_w(px(680.)).text_size(px(14.)).line_height(px(22.)).text_color(palette.text_secondary).child(texts.plot),
            );
        }
        if let Some(label) = texts.toggle {
            text = text.child(
                div().mt(px(-6.)).flex().child(
                    div()
                        .id("vod-translate")
                        .flex()
                        .items_center()
                        .gap(px(5.))
                        .text_size(px(12.))
                        .text_color(palette.sky)
                        .cursor_pointer()
                        .hover(|s| s.underline())
                        .child(icon("globe", 12.))
                        .child(label)
                        .on_click(cx.listener(|app, _: &ClickEvent, _, cx| app.vod_toggle_original(cx))),
                ),
            );
        }
        text = text.child(
            div().mt(px(8.)).flex().child(
                pill_button("vod-movie-play", Some("play"), t("Play"), Look::Accent, true, palette)
                    .h(px(40.))
                    .px(px(24.))
                    .text_size(px(14.))
                    .font_weight(FontWeight::BOLD)
                    .on_click(cx.listener(|app, _: &ClickEvent, _, cx| app.vod_play_open_movie(cx))),
            ),
        );
        div()
            .id("vod-movie-detail")
            .relative()
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .track_scroll(scroll)
            .child(backdrop(soft, palette))
            .child(
                div()
                    .relative()
                    .px(px(20.))
                    .pt(px(4.))
                    .pb(px(24.))
                    .flex()
                    .flex_col()
                    .gap(px(16.))
                    .child(div().flex().child(back))
                    .child(
                        div()
                            .max_w(px(1040.))
                            .flex()
                            .gap(px(32.))
                            .child(poster_frame(poster, 240., 360., palette))
                            .child(text),
                    ),
            )
            .into_any_element()
    }

    fn vod_series_detail(
        &mut self,
        scroll: &ScrollHandle,
        seasons_scroll: &ScrollHandle,
        palette: &Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(page) = self.vod.page.as_ref() else { return div().into_any_element() };
        let Some(Detail::Series(detail)) = page.detail.as_ref() else { return div().into_any_element() };
        let Some(series) = page.catalogue().and_then(|c| c.series.get(detail.series).cloned()) else {
            return div().into_any_element();
        };
        let has_episodes = detail.episodes.as_ref().is_some_and(|e| !e.is_empty());
        let seasons = detail.seasons();
        let season = detail.season;
        let rows = season_episodes(detail);
        let places = detail.places.clone();
        let status = series_status(detail);
        let poster = self.vod.posters.get(&series.poster_url, DETAIL_WIDTH);
        let soft = self.vod.posters.get(&series.poster_url, BANNER_WIDTH);
        let back = self.vod_back_button(palette, cx);
        let facts = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(px(6.))
            .when(!series.year.is_empty(), |s| s.child(fact(Some(("calendar", palette.text_tertiary)), series.year.clone(), palette)))
            .when(!series.category.is_empty(), |s| s.child(fact(None, series.category.clone(), palette)));
        let text = div()
            .flex_1()
            .min_w_0()
            .pt(px(4.))
            .flex()
            .flex_col()
            .gap(px(12.))
            .child(
                div()
                    .text_size(px(30.))
                    .line_height(px(36.))
                    .font_weight(FontWeight::EXTRA_BOLD)
                    .line_clamp(2)
                    .child(series.name.clone()),
            )
            .child(facts)
            .when(!series.description.is_empty(), |s| {
                s.child(
                    div()
                        .max_w(px(760.))
                        .text_size(px(14.))
                        .line_height(px(21.))
                        .text_color(palette.text_secondary)
                        .line_clamp(4)
                        .child(series.description.clone()),
                )
            })
            .child(
                div().mt(px(4.)).flex().child(
                    pill_button("vod-series-channel", Some("list-plus"), t("Create a channel"), Look::Standard, has_episodes, palette)
                        .when(has_episodes, |s| {
                            s.on_click(cx.listener(|app, _: &ClickEvent, _, cx| app.vod_open_series_channel(cx)))
                        }),
                ),
            );
        let mut column = div()
            .relative()
            .px(px(20.))
            .pt(px(4.))
            .pb(px(24.))
            .flex()
            .flex_col()
            .gap(px(16.))
            .child(div().flex().child(back))
            .child(div().max_w(px(1040.)).flex().gap(px(28.)).child(poster_frame(poster, 176., 264., palette)).child(text));
        let episode_count = rows.len();
        if seasons.len() > 1 {
            let mut bar = div().flex().flex_none().gap(px(4.));
            for (index, number) in seasons.into_iter().enumerate() {
                bar = bar.child(
                    ui::tab_chip(("vod-season", index), None, f("Season {0}", &[&number]), number == season, palette)
                        .on_click(cx.listener(move |app, _: &ClickEvent, _, cx| app.vod_select_season(number, cx))),
                );
            }
            column = column.child(
                div()
                    .mt(px(6.))
                    .max_w(px(1040.))
                    .relative()
                    .pb(px(ui::SCROLLBAR_W))
                    .child(div().id("vod-seasons").overflow_x_scroll().track_scroll(seasons_scroll).child(bar))
                    .child(ui::horizontal_scrollbar("vod-seasons-bar", seasons_scroll, palette).absolute().left_0().right_0().bottom_0()),
            );
        }
        if status.is_none() {
            column = column.child(
                div().max_w(px(1040.)).child(section_label(None, t("Episodes"), Some(episode_count.to_string()), palette)),
            );
        }
        let list = match status {
            Some((reading, text)) => ui::empty_state(if reading { "sync" } else { "info-circle" }, text, palette)
                .h(px(160.))
                .when(reading, |s| s.text_color(palette.sky))
                .into_any_element(),
            None => {
                // A daily show's season can have hundreds of episodes: rows far out of view are empty placeholders.
                let mut list = div().flex().flex_col().gap(px(2.)).on_children_prepainted(places.recorder(scroll));
                for (index, at) in rows.into_iter().enumerate() {
                    if let Some(height) = places.far(scroll, index) {
                        list = list.child(div().flex_none().h(height));
                        continue;
                    }
                    let episode = match self.vod.page.as_ref().and_then(|p| p.detail.as_ref()) {
                        Some(Detail::Series(detail)) => detail.episodes.as_ref().and_then(|e| e.get(at)),
                        _ => None,
                    };
                    let Some(row) = episode.map(episode_row) else { continue };
                    list = list.child(self.vod_episode_row(index, row, palette, cx));
                }
                list.into_any_element()
            }
        };
        column = column.child(div().max_w(px(1040.)).child(list));
        div()
            .id("vod-episodes")
            .relative()
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .track_scroll(scroll)
            .child(backdrop(soft, palette))
            .child(column)
            .into_any_element()
    }

    fn vod_episode_row(&self, index: usize, row: EpisodeRow, palette: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let episode = row.episode.clone();
        let group: SharedString = format!("vod-episode-{index}").into();
        let on_accent = palette.on_accent;
        let number = ui::tabular(div())
            .flex_none()
            .w(px(30.))
            .flex()
            .justify_end()
            .text_size(px(14.))
            .font_weight(FontWeight::EXTRA_BOLD)
            .text_color(palette.text_tertiary)
            .group_hover(group.clone(), |s| s.text_color(palette.sky))
            .child(row.number.to_string());
        // A play button that takes the accent gradient on hover.
        let play = div()
            .relative()
            .flex_none()
            .size(px(30.))
            .flex()
            .items_center()
            .justify_center()
            .text_color(palette.text_tertiary)
            .group_hover(group.clone(), move |s| s.text_color(on_accent))
            .child(
                div()
                    .absolute()
                    .inset_0()
                    .rounded_full()
                    .bg(glass::accent_fill(palette))
                    .shadow(glass::accent_glow(palette))
                    .opacity(0.)
                    .group_hover(group.clone(), |s| s.opacity(1.)),
            )
            .child(div().relative().ml(px(1.)).child(icon("play", 13.)));
        ui::list_row(("vod-episode", index), false, palette)
            .group(group)
            .pl(px(6.))
            .pr(px(10.))
            .py(px(8.))
            .gap(px(14.))
            .child(number)
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap(px(2.))
                    .child(div().truncate().text_size(px(14.)).font_weight(FontWeight::BOLD).child(row.title))
                    .child(
                        div()
                            .flex()
                            .gap(px(8.))
                            .text_size(px(12.))
                            .text_color(palette.text_secondary)
                            .child(ui::tabular(div()).flex_none().text_color(palette.text_tertiary).child(row.label))
                            .when(!row.description.is_empty(), |s| s.child(div().min_w_0().truncate().child(row.description))),
                    ),
            )
            .child(play)
            .on_click(cx.listener(move |app, _: &ClickEvent, _, cx| app.vod_play_episode(episode.clone(), cx)))
            .into_any_element()
    }
}

/// A film screen's text besides its name.
struct MovieTexts {
    rating: Option<String>,
    genres: Vec<String>,
    plot: String,
    /// Label of the original/translation toggle.
    toggle: Option<&'static str>,
}

fn movie_texts(detail: &MovieDetail, movie: &alptra_engine::iptv::xtream::XtreamVodMovie) -> MovieTexts {
    let rating = match (&detail.meta.tmdb, &detail.meta.omdb) {
        (Some(tmdb), _) if tmdb.rating > 0. => Some(format!("{:.1} · TMDB", tmdb.rating)),
        (_, Some(omdb)) if omdb.rating > 0. => Some(format!("{:.1} · IMDb", omdb.rating)),
        _ => None,
    };
    let is_tmdb = detail.overview_is_tmdb();
    let original = detail.showing_original && is_tmdb;
    let raw = detail.raw_genres();
    let genres = if original { raw } else { catalogue::local_genres(&raw) };
    let genres = genres.split(',').map(str::trim).filter(|g| !g.is_empty()).map(str::to_owned).collect();
    let translated = detail.translated(&movie.description);
    let plot = if original { detail.original.clone().unwrap_or(translated) } else { translated };
    let toggle = (is_tmdb && i18n::language() != i18n::ENGLISH).then(|| {
        if detail.translating {
            t("Translating...")
        } else if original {
            t("Show translation")
        } else {
            t("Show original")
        }
    });
    MovieTexts { rating, genres, plot, toggle }
}

struct EpisodeRow {
    number: i32,
    label: String,
    title: String,
    description: String,
    episode: alptra_engine::iptv::xtream::XtreamVodEpisode,
}

/// The season's episodes, as indexes into the series' episodes.
fn season_episodes(detail: &SeriesDetail) -> Vec<usize> {
    detail.episodes.iter().flatten().enumerate().filter(|(_, e)| e.season == detail.season).map(|(i, _)| i).collect()
}

fn episode_row(e: &alptra_engine::iptv::xtream::XtreamVodEpisode) -> EpisodeRow {
    let label = f("Episode {0}", &[&e.number]);
    EpisodeRow {
        number: e.number,
        title: if e.title.is_empty() { label.clone() } else { e.title.clone() },
        label,
        description: e.description.clone(),
        episode: e.clone(),
    }
}

/// Text shown instead of the episodes, and whether they are still loading.
fn series_status(detail: &SeriesDetail) -> Option<(bool, &'static str)> {
    if detail.failed {
        return Some((false, t("The episodes could not be read.")));
    }
    match &detail.episodes {
        None => Some((true, t("Reading the episodes..."))),
        Some(episodes) if episodes.is_empty() => Some((false, t("This series has no episodes listed."))),
        Some(_) => None,
    }
}

/// A detail page with its scrollbar over its right edge, in the page padding.
fn with_bar(body: AnyElement, id: &'static str, scroll: &ScrollHandle, palette: &Palette) -> AnyElement {
    div()
        .relative()
        .flex_1()
        .min_h_0()
        .flex()
        .flex_col()
        .child(body)
        .child(ui::scrollbar(id, scroll, palette).absolute().top_0().bottom_0().right(px(4.)))
        .into_any_element()
}
