//! The panel beside a playing film or episode, in place of the channel list: poster, name and facts, overview,
//! the next episode, and a series' seasons and episodes.

use std::rc::Rc;

use alptra_engine::iptv::xtream::XtreamVodEpisode;
use gpui::{div, img, prelude::*, px, AnyElement, ClickEvent, Context, FontWeight, ObjectFit, ScrollHandle, Window};

use super::catalogue::{self, VodPlayable};
use super::load::{self, MovieMeta};
use super::page::Detail;
use super::posters::DETAIL_WIDTH;
use super::view::{pill_button, Look};
use crate::app::ui::{self, icon};
use crate::app::{glass, tv, AlptraApp};
use crate::i18n::{f, t};
use crate::theme::Palette;

/// The panel poster's width.
const POSTER_W: f32 = 84.;
const POSTER_H: f32 = 126.;
/// Overview lines shown before "More".
const OVERVIEW_LINES: usize = 5;

/// What the panel shows for the playing title; kept while episodes of one series follow each other.
pub struct Watching {
    source_id: i64,
    kind: String,
    item_id: String,
    name: String,
    poster_url: String,
    year: String,
    category: String,
    rating: String,
    description: String,
    meta: Option<MovieMeta>,
    /// A series' episodes in order; None while loading.
    episodes: Option<Rc<Vec<XtreamVodEpisode>>>,
    failed: bool,
    season: i32,
    /// Shows the whole overview, not just its first lines.
    more: bool,
    serial: u64,
}

impl Watching {
    fn is_series(&self) -> bool {
        self.kind == "series"
    }

    fn same_title(&self, item: &VodPlayable) -> bool {
        self.source_id == item.source_id && self.kind == item.kind && self.item_id == item.item_id
    }

    fn seasons(&self) -> Vec<i32> {
        let mut seasons: Vec<i32> = self.episodes.iter().flat_map(|e| e.iter().map(|e| e.season)).collect();
        seasons.sort_unstable();
        seasons.dedup();
        seasons
    }
}

/// The episode after `episode_id` in series order; after a season's last, the next season's first.
fn next_episode<'a>(episodes: &'a [XtreamVodEpisode], episode_id: &str) -> Option<&'a XtreamVodEpisode> {
    let mut ordered: Vec<&XtreamVodEpisode> = episodes.iter().collect();
    ordered.sort_by_key(|e| (e.season, e.number));
    let at = ordered.iter().position(|e| e.id == episode_id)?;
    ordered.get(at + 1).copied()
}

impl AlptraApp {
    /// A title starts playing: the panel follows it, loading what it does not have yet.
    pub(super) fn vod_watching_follow(&mut self, item: &VodPlayable, cx: &mut Context<Self>) {
        if let Some(watching) = self.vod.watching.as_mut().filter(|w| w.same_title(item)) {
            if item.season > 0 {
                watching.season = item.season;
            }
            return;
        }
        self.vod.watching_serial += 1;
        let serial = self.vod.watching_serial;
        let catalogue = self.vod.page.as_ref().and_then(|p| p.catalogue());
        let mut watching = Watching {
            source_id: item.source_id,
            kind: item.kind.clone(),
            item_id: item.item_id.clone(),
            name: if item.title.is_empty() { item.name.clone() } else { item.title.clone() },
            poster_url: item.poster_url.clone(),
            year: String::new(),
            category: String::new(),
            rating: String::new(),
            description: if item.kind == "series" { String::new() } else { item.description.clone() },
            meta: None,
            episodes: None,
            failed: false,
            season: item.season,
            more: false,
            serial,
        };
        if watching.is_series() {
            let series = catalogue.as_ref().and_then(|c| c.series.iter().find(|s| s.source_id == item.source_id && s.id == item.item_id).cloned());
            if let Some(series) = &series {
                watching.name = series.name.clone();
                watching.year = series.year.clone();
                watching.category = series.category.clone();
                watching.rating = series.rating.clone();
                watching.description = series.description.clone();
                if watching.poster_url.is_empty() {
                    watching.poster_url = series.poster_url.clone();
                }
            }
            // The series page may have loaded them already.
            let open = self.vod.page.as_ref().and_then(|p| match (&p.detail, p.catalogue()) {
                (Some(Detail::Series(detail)), Some(c)) => {
                    c.series.get(detail.series).filter(|s| s.source_id == item.source_id && s.id == item.item_id)?;
                    detail.episodes.clone()
                }
                _ => None,
            });
            match open {
                Some(episodes) => watching.episodes = Some(Rc::new(episodes)),
                None => {
                    let source = self.tv.lists.sources.iter().find(|s| s.id == item.source_id).cloned();
                    let (id, name) = (item.item_id.clone(), watching.name.clone());
                    tv::work(cx, move || load::episodes(source, &id, &name), move |app, episodes, cx| {
                        let Some(watching) = app.vod.watching.as_mut().filter(|w| w.serial == serial) else { return };
                        match episodes {
                            Some(episodes) => watching.episodes = Some(Rc::new(episodes)),
                            None => watching.failed = true,
                        }
                        cx.notify();
                    });
                }
            }
        } else {
            let movie = catalogue.as_ref().and_then(|c| c.movies.iter().find(|m| m.source_id == item.source_id && m.id == item.item_id).cloned());
            if let Some(movie) = &movie {
                watching.name = movie.name.clone();
                watching.year = movie.year.clone();
                watching.category = movie.category.clone();
                watching.rating = movie.rating.clone();
                if watching.description.is_empty() {
                    watching.description = movie.description.clone();
                }
            }
            let (name, year) = (watching.name.clone(), watching.year.clone());
            tv::work(cx, move || load::movie_meta(&name, &year), move |app, meta, cx| {
                let Some(watching) = app.vod.watching.as_mut().filter(|w| w.serial == serial) else { return };
                watching.meta = Some(meta);
                cx.notify();
            });
        }
        self.vod.watching = Some(watching);
    }

    fn vod_watching_season(&mut self, season: i32, cx: &mut Context<Self>) {
        if let Some(watching) = self.vod.watching.as_mut() {
            watching.season = season;
            cx.notify();
        }
    }

    fn vod_watching_episode(&mut self, episode: XtreamVodEpisode, cx: &mut Context<Self>) {
        let Some(playing) = self.vod.playing.as_ref() else { return };
        let Some(watching) = self.vod.watching.as_ref() else { return };
        let series = alptra_engine::iptv::xtream::XtreamVodSeries {
            id: watching.item_id.clone(),
            name: watching.name.clone(),
            category: watching.category.clone(),
            poster_url: if watching.poster_url.is_empty() { playing.item.poster_url.clone() } else { watching.poster_url.clone() },
            year: watching.year.clone(),
            rating: watching.rating.clone(),
            description: watching.description.clone(),
            added: 0,
            source_id: watching.source_id,
        };
        let label = f("Episode {0}", &[&episode.number]);
        self.vod_open_playable(catalogue::episode_playable(&series, &episode, &label), cx);
    }

    /// The next episode, if the playing one has one after it.
    pub(super) fn vod_next_episode(&self) -> Option<XtreamVodEpisode> {
        let playing = self.vod.playing.as_ref()?;
        let watching = self.vod.watching.as_ref().filter(|w| w.same_title(&playing.item))?;
        next_episode(watching.episodes.as_ref()?, &playing.item.episode_id).cloned()
    }

    pub(super) fn vod_play_next_episode(&mut self, cx: &mut Context<Self>) {
        if let Some(episode) = self.vod_next_episode() {
            self.vod_watching_episode(episode, cx);
        }
    }

    /// The panel, `width` wide, in place of the channel list.
    pub(in crate::app) fn vod_watching_panel(&mut self, width: f32, palette: &Palette, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let scroll = ui::kept_scroll("vod-watching-scroll", window, cx);
        let seasons_scroll = ui::kept_scroll("vod-watching-seasons", window, cx);
        let body = self.vod_watching_body(&seasons_scroll, palette, cx);
        div()
            .id("vod-watching")
            .w(px(width))
            .h_full()
            .flex_none()
            .child(
                ui::side_panel(palette)
                    .size_full()
                    .relative()
                    .flex()
                    .flex_col()
                    .overflow_hidden()
                    .child(self.vod_watching_header(palette, cx))
                    .child(div().id("vod-watching-body").flex_1().min_h_0().overflow_y_scroll().track_scroll(&scroll).child(body))
                    .child(ui::scrollbar("vod-watching-bar", &scroll, palette).absolute().top_0().bottom_0().right(px(2.))),
            )
            .into_any_element()
    }

    /// The way out: back to films and series, or to TV.
    fn vod_watching_header(&self, palette: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let weak = cx.entity().downgrade();
        let to_tv = weak.clone();
        let hover = glass::pane_hover(palette);
        div()
            .flex_none()
            .flex()
            .items_center()
            .gap(px(4.))
            .px(px(8.))
            .pt(px(8.))
            .pb(px(4.))
            .child(
                div()
                    .id("vod-watching-back")
                    .flex_1()
                    .min_w_0()
                    .h(px(32.))
                    .px(px(8.))
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .rounded(px(ui::RADIUS_CONTROL))
                    .cursor_pointer()
                    .hover(move |s| s.bg(hover))
                    .text_size(px(13.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(icon("arrow-left", 15.))
                    .child(div().truncate().child(if self.vod_plays_recording() { t("Recordings") } else { t("Films and series") }))
                    .on_click(move |_, _, cx| {
                        let _ = weak.update(cx, |app, cx| app.vod_back_to_catalogue(cx));
                    }),
            )
            .child(ui::icon_button("vod-watching-tv", "tv", 15., 32., 32., Some(t("Back to television").into()), palette, move |_, _, cx| {
                let _ = to_tv.update(cx, |app, cx| app.vod_exit_to_tv(cx));
            }))
            .into_any_element()
    }

    fn vod_watching_body(&mut self, seasons_scroll: &ScrollHandle, palette: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let Some(playing) = self.vod.playing.as_ref().map(|p| p.item.clone()) else { return div().into_any_element() };
        let next = self.vod_next_episode();
        let Some(watching) = self.vod.watching.as_ref() else { return div().into_any_element() };
        let poster = self.vod.posters.get(&watching.poster_url, DETAIL_WIDTH);
        let amber = ui::caution(palette);

        // The poster beside the name and facts.
        let poster_box = div()
            .flex_none()
            .w(px(POSTER_W))
            .h(px(POSTER_H))
            .rounded(px(ui::RADIUS_CONTROL))
            .bg(ui::alt_fill(palette))
            .border_1()
            .border_color(glass::hairline(palette))
            .shadow(glass::panel_depth(palette))
            .flex()
            .items_center()
            .justify_center()
            .map(|s| match poster {
                Some(image) => s.child(img(image).size_full().rounded(px(ui::RADIUS_CONTROL - 1.)).object_fit(ObjectFit::Cover)),
                None => s.child(icon(if watching.is_series() { "tv" } else { "film" }, 24.).text_color(palette.text_tertiary)),
            });
        let rating = match watching.meta.as_ref().map(|m| (&m.tmdb, &m.omdb)) {
            Some((Some(tmdb), _)) if tmdb.rating > 0. => Some(format!("{:.1}", tmdb.rating)),
            Some((_, Some(omdb))) if omdb.rating > 0. => Some(format!("{:.1}", omdb.rating)),
            _ => watching.rating.replace(',', ".").parse::<f32>().ok().filter(|r| *r > 0.).map(|r| format!("{:.1}", if r > 10. { r / 10. } else { r })),
        };
        let genres = watching
            .meta
            .as_ref()
            .and_then(|m| m.tmdb.as_ref().map(|t| t.genres.clone()).filter(|g| !g.trim().is_empty()).or_else(|| m.omdb.as_ref().map(|o| o.genres.clone())))
            .map(|raw| catalogue::local_genres(&raw))
            .filter(|g| !g.trim().is_empty())
            .unwrap_or_else(|| watching.category.clone());
        let mut facts = div().flex().flex_wrap().items_center().gap_x(px(8.)).gap_y(px(2.)).text_size(px(12.)).text_color(palette.text_secondary);
        if let Some(rating) = rating {
            facts = facts.child(div().flex().items_center().gap(px(3.)).child(icon("star-fill", 11.).text_color(amber)).child(ui::tabular(div()).child(rating)));
        }
        if !watching.year.is_empty() {
            facts = facts.child(ui::tabular(div()).child(watching.year.clone()));
        }
        if let Some(count) = watching.episodes.as_ref().filter(|e| !e.is_empty()).map(|e| e.len()) {
            facts = facts.child(f("{0} episodes", &[&count]));
        }
        let now_line = if watching.is_series() && !playing.subtitle.is_empty() { Some(playing.subtitle.clone()) } else { None };
        let head = div()
            .flex()
            .gap(px(12.))
            .child(poster_box)
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap(px(5.))
                    .child(div().text_size(px(17.)).line_height(px(22.)).font_weight(FontWeight::EXTRA_BOLD).line_clamp(3).child(watching.name.clone()))
                    .when_some(now_line, |s, line| {
                        s.child(div().text_size(px(12.5)).font_weight(FontWeight::BOLD).text_color(palette.sky).line_clamp(2).child(line))
                    })
                    .child(facts)
                    .when(!genres.is_empty(), |s| s.child(div().text_size(px(11.5)).text_color(palette.text_tertiary).line_clamp(2).child(genres))),
            );

        // The playing episode's overview, else the title's own.
        let episode_text = watching
            .episodes
            .as_ref()
            .and_then(|e| e.iter().find(|e| e.id == playing.episode_id))
            .map(|e| e.description.clone())
            .filter(|d| !d.trim().is_empty());
        let overview = match &watching.meta {
            Some(meta) => meta.tmdb.as_ref().map(|t| t.overview.clone()).filter(|o| !o.trim().is_empty()).unwrap_or_else(|| watching.description.clone()),
            None => watching.description.clone(),
        };
        let overview = episode_text.unwrap_or(overview);
        let more = watching.more;
        let long = overview.chars().count() > 220;

        let mut column = div().flex().flex_col().gap(px(14.)).p(px(14.)).pr(px(16.)).child(head);
        if let Some(next) = next {
            let label = format!("{} · S{:02}E{:02}", t("Next episode"), next.season, next.number);
            column = column.child(
                pill_button("vod-next-episode", Some("skip-forward"), label, Look::Accent, true, palette)
                    .w_full()
                    .justify_center()
                    .on_click(cx.listener(|app, _: &ClickEvent, _, cx| app.vod_play_next_episode(cx))),
            );
        }
        if !overview.trim().is_empty() {
            column = column.child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(4.))
                    .child(
                        div()
                            .text_size(px(13.))
                            .line_height(px(19.))
                            .text_color(palette.text_secondary)
                            .when(!more, |s| s.line_clamp(OVERVIEW_LINES))
                            .child(overview),
                    )
                    .when(long, |s| {
                        s.child(
                            div()
                                .id("vod-watching-more")
                                .text_size(px(12.))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(palette.sky)
                                .cursor_pointer()
                                .hover(|s| s.underline())
                                .child(if more { t("Less") } else { t("More") })
                                .on_click(cx.listener(|app, _: &ClickEvent, _, cx| {
                                    if let Some(w) = app.vod.watching.as_mut() {
                                        w.more = !w.more;
                                    }
                                    cx.notify();
                                })),
                        )
                    }),
            );
        }

        if watching.is_series() {
            column = column.child(self.vod_watching_episodes(&playing, seasons_scroll, palette, cx));
        }
        column.into_any_element()
    }

    fn vod_watching_episodes(&self, playing: &VodPlayable, seasons_scroll: &ScrollHandle, palette: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let Some(watching) = self.vod.watching.as_ref() else { return div().into_any_element() };
        let episodes = match (&watching.episodes, watching.failed) {
            (_, true) => return ui::empty_state("info-circle", t("The episodes could not be read."), palette).into_any_element(),
            (None, _) => {
                return ui::empty_state("sync", t("Reading the episodes..."), palette).text_color(palette.sky).into_any_element();
            }
            (Some(episodes), _) => episodes.clone(),
        };
        let seasons = watching.seasons();
        let season = if seasons.contains(&watching.season) { watching.season } else { seasons.first().copied().unwrap_or(0) };
        let mut section = div().flex().flex_col().gap(px(8.)).child(ui::section_heading(t("Episodes"), palette));
        if seasons.len() > 1 {
            let mut bar = div().flex().flex_none().gap(px(4.));
            for (index, number) in seasons.into_iter().enumerate() {
                bar = bar.child(
                    ui::tab_chip(("vod-watching-season", index), None, f("Season {0}", &[&number]), number == season, palette)
                        .on_click(cx.listener(move |app, _: &ClickEvent, _, cx| app.vod_watching_season(number, cx))),
                );
            }
            section = section.child(
                div()
                    .relative()
                    .pb(px(ui::SCROLLBAR_W))
                    .child(div().id("vod-watching-seasons").overflow_x_scroll().track_scroll(seasons_scroll).child(bar))
                    .child(ui::horizontal_scrollbar("vod-watching-seasons-bar", seasons_scroll, palette).absolute().left_0().right_0().bottom_0()),
            );
        }
        let mut list = div().flex().flex_col().gap(px(2.));
        let mut in_season: Vec<&XtreamVodEpisode> = episodes.iter().filter(|e| e.season == season).collect();
        in_season.sort_by_key(|e| e.number);
        for (index, episode) in in_season.into_iter().enumerate() {
            let on = episode.id == playing.episode_id;
            let label = f("Episode {0}", &[&episode.number]);
            let title = if episode.title.is_empty() { label } else { episode.title.clone() };
            let minutes = (episode.seconds > 0).then(|| f("{0} min", &[&((episode.seconds + 59) / 60)]));
            let pick = episode.clone();
            list = list.child(
                ui::list_row(("vod-watching-episode", index), on, palette)
                    .px(px(8.))
                    .py(px(7.))
                    .gap(px(10.))
                    .child(
                        ui::tabular(div())
                            .flex_none()
                            .w(px(24.))
                            .flex()
                            .justify_end()
                            .text_size(px(12.5))
                            .font_weight(FontWeight::EXTRA_BOLD)
                            .text_color(if on { palette.sky } else { palette.text_tertiary })
                            .child(format!("{:02}", episode.number)),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap(px(1.))
                            .child(div().truncate().text_size(px(13.)).font_weight(FontWeight::BOLD).when(on, |s| s.text_color(palette.text)).child(title))
                            .when_some(minutes, |s, m| s.child(ui::tabular(div()).text_size(px(11.)).text_color(palette.text_tertiary).child(m))),
                    )
                    .when(on, |s| s.child(ui::equaliser(palette)))
                    .when(!on, |s| {
                        s.on_click(cx.listener(move |app, _: &ClickEvent, _, cx| app.vod_watching_episode(pick.clone(), cx)))
                    }),
            );
        }
        section.child(list).into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn episode(id: &str, season: i32, number: i32) -> XtreamVodEpisode {
        XtreamVodEpisode {
            id: id.into(),
            season,
            number,
            title: String::new(),
            stream_url: String::new(),
            description: String::new(),
            seconds: 0,
        }
    }

    #[test]
    fn the_next_episode_follows_season_and_number() {
        let episodes = vec![episode("c", 2, 1), episode("b", 1, 2), episode("a", 1, 1)];
        assert_eq!(next_episode(&episodes, "a").map(|e| e.id.as_str()), Some("b"));
        assert_eq!(next_episode(&episodes, "b").map(|e| e.id.as_str()), Some("c"));
        assert_eq!(next_episode(&episodes, "c"), None);
        assert_eq!(next_episode(&episodes, "x"), None);
    }
}
