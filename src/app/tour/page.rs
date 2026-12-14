//! The tour page: slides with screenshots and a navigation bar, or the release notes.

use gpui::{
    div, img, prelude::*, px, AnyElement, Context, Div, FontWeight, KeyDownEvent, ObjectFit, SharedString, Window,
};

use super::{article_plan, deck, is_new, TourPage, TourSlide, ALL};
use crate::app::settings::release_notes::{self, between, running_version, since, ReleaseNote};
use crate::app::glass;
use crate::app::ui::{self, icon, ButtonKind};
use crate::app::AlptraApp;
use crate::i18n::{f, t};
use crate::theme::Palette;

/// The screenshot for a slide in the current interface language, if one exists.
pub fn shot_path(key: &str) -> Option<String> {
    let language = match crate::i18n::language() {
        crate::i18n::ENGLISH => "en",
        crate::i18n::GERMAN => "de",
        _ => "tr",
    };
    let path = format!("tour/{key}-{language}.webp");
    crate::assets::has(&path).then_some(path)
}

/// Icon for a slide without a screenshot: its chapter's glyph, never blank.
fn glyph_of(slide: &TourSlide) -> &'static str {
    match slide.chapter {
        "Finding your way" => "home",
        "Where the channels come from" => "globe",
        "Your own order" => "list",
        "While you watch" => "videocam",
        _ => "explore",
    }
}

fn pill(text: &str, palette: &Palette) -> Div {
    ui::tinted_badge(text.to_owned(), palette.sky)
}

fn release_badge(version: &str, palette: &Palette) -> Div {
    ui::tabular(div())
        .flex_none()
        .px(px(9.))
        .py(px(2.))
        .rounded(px(ui::RADIUS_BADGE))
        .bg(glass::tint(palette))
        .border_1()
        .border_color(glass::lit_edge(palette))
        .text_color(palette.text)
        .text_size(px(12.))
        .font_weight(FontWeight::BOLD)
        .child(version.to_owned())
}

fn nav_button(
    id: &'static str,
    label: &str,
    accent: bool,
    leading: Option<&'static str>,
    enabled: bool,
    palette: &Palette,
) -> gpui::Stateful<Div> {
    let kind = if accent { ButtonKind::Primary } else { ButtonKind::Ghost };
    ui::button(id, label.to_owned(), kind, leading, palette)
        .h(px(36.))
        .px(px(18.))
        .when(!enabled, |s| s.opacity(ui::DISABLED).cursor_default())
}

/// The slide card's usage hint: glass over the gradient.
fn card_hint(slide: &TourSlide) -> Div {
    let white = gpui::white();
    div()
        .mt(px(18.))
        .p(px(14.))
        .rounded(px(12.))
        .bg(white.opacity(0.1))
        .border_1()
        .border_color(white.opacity(0.18))
        .flex()
        .gap(px(12.))
        .child(icon("sparkles", 16.).mt(px(1.)).text_color(crate::theme::c(crate::theme::SKY_300)))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_col()
                .gap(px(4.))
                .child(
                    div()
                        .text_size(px(11.))
                        .font_weight(FontWeight::BOLD)
                        .text_color(crate::theme::c(crate::theme::SKY_300))
                        .child(crate::i18n::upper(t("How to use it"))),
                )
                .child(div().text_size(px(13.)).line_height(px(20.)).text_color(white.opacity(0.85)).child(t(slide.hint))),
        )
}

fn hint(slide: &TourSlide, palette: &Palette) -> Div {
    div()
        .mt(px(16.))
        .p(px(14.))
        .rounded(px(ui::RADIUS_CARD))
        .bg(palette.sky.opacity(0.08))
        .border_1()
        .border_color(glass::lit_edge(palette))
        .flex()
        .gap(px(12.))
        .child(icon("sparkles", 16.).mt(px(1.)).text_color(palette.sky))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_col()
                .gap(px(4.))
                .child(
                    div()
                        .text_size(px(11.))
                        .font_weight(FontWeight::BOLD)
                        .text_color(palette.sky)
                        .child(crate::i18n::upper(t("How to use it"))),
                )
                .child(div().text_size(px(13.)).line_height(px(20.)).text_color(palette.text_secondary).child(t(slide.hint))),
        )
}

impl AlptraApp {
    /// The tour over the window's page while open.
    pub(in crate::app) fn tour_page(&mut self, palette: &Palette, window: &mut Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        if std::mem::take(&mut self.tour_refocus) {
            let focus = self.tv.focus.clone();
            window.defer(cx, move |window, _| window.focus(&focus));
        }
        let page = self.tour.as_mut()?;
        if std::mem::take(&mut page.focus_pending) {
            let focus = page.focus.clone();
            window.defer(cx, move |window, _| window.focus(&focus));
        }
        let page = self.tour.as_ref()?;
        let body = match page.article {
            Some(version) => self.tour_article(page, version, palette, cx),
            None => self.tour_slides(page, palette, cx),
        };
        let zoom = page.zoomed.clone().map(|path| {
            ui::scrim("tour-zoom", palette)
                .bg(glass::scrim(&Palette::picture()))
                .cursor_pointer()
                .child(
                    div()
                        .absolute()
                        .top(px(16.))
                        .right(px(16.))
                        .child(ui::round_button("tour-zoom-close", "x", false, 36., 16., &palette.on_picture()).bg(glass::over_picture())),
                )
                .on_click(cx.listener(|app, _, _, cx| {
                    if let Some(page) = app.tour.as_mut() {
                        page.zoomed = None;
                    }
                    cx.notify();
                }))
                .child(
                    div()
                        .size_full()
                        .rounded(px(ui::RADIUS_PANEL))
                        .overflow_hidden()
                        .child(img(SharedString::from(path)).size_full().object_fit(ObjectFit::Contain)),
                )
        });
        Some(
            div()
                .id("tour-page")
                .track_focus(&page.focus)
                .on_key_down(cx.listener(|app, event: &KeyDownEvent, _, cx| app.tour_key(event, cx)))
                .relative()
                .flex_1()
                .min_h_0()
                .flex()
                .flex_col()
                .gap(px(12.))
                .px(px(24.))
                .pb(px(24.))
                .child(self.tour_header(page, palette, cx))
                .child(body)
                .children(zoom)
                .into_any_element(),
        )
    }

    fn tour_key(&mut self, event: &KeyDownEvent, cx: &mut Context<Self>) {
        let Some(page) = self.tour.as_mut() else { return };
        cx.stop_propagation();
        let key = event.keystroke.key.as_str();
        if page.zoomed.is_some() {
            if key == "escape" {
                page.zoomed = None;
                cx.notify();
            }
            return;
        }
        if page.article.is_some() {
            if key == "escape" {
                self.close_tour(cx);
            }
            return;
        }
        let last = page.slides.len().saturating_sub(1);
        match key {
            "left" => page.at = page.at.saturating_sub(1),
            "right" | "enter" if page.at >= last => return self.close_tour(cx),
            "right" | "enter" => page.at += 1,
            "home" => page.at = 0,
            "end" => page.at = last,
            "escape" => return self.close_tour(cx),
            _ => return,
        }
        cx.notify();
    }

    fn tour_step(&mut self, to: usize, cx: &mut Context<Self>) {
        if let Some(page) = self.tour.as_mut() {
            page.at = to.min(page.slides.len().saturating_sub(1));
            cx.notify();
        }
    }

    fn tour_header(&self, page: &TourPage, palette: &Palette, cx: &mut Context<Self>) -> Div {
        let progress = (page.article.is_none() && !page.slides.is_empty())
            .then(|| (page.at + 1) as f32 / page.slides.len() as f32);
        let weak = cx.entity().downgrade();
        div()
            .flex_none()
            .h(px(52.))
            .flex()
            .items_center()
            .gap(px(20.))
            .child(
                div()
                    .flex_none()
                    .flex()
                    .items_center()
                    .gap(px(10.))
                    .child(ui::orbit_mark(self.logo.clone(), 34., palette))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(1.))
                            .child(ui::section_heading("Alptra TV", palette))
                            .child(div().text_size(px(15.)).font_weight(FontWeight::EXTRA_BOLD).child(if page.article.is_some() {
                                t("What's new")
                            } else {
                                t("The tour")
                            })),
                    ),
            )
            .child(div().flex_1().min_w_0().children(progress.map(|part| {
                div()
                    .relative()
                    .h(px(3.))
                    .rounded_full()
                    .bg(palette.track)
                    .child(
                        div()
                            .absolute()
                            .left_0()
                            .top_0()
                            .bottom_0()
                            .w(gpui::relative(part.clamp(0., 1.)))
                            .rounded_full()
                            .bg(glass::angled(90., palette.accent, palette.violet))
                            .shadow(glass::glow(palette.accent.opacity(0.6), 8.)),
                    )
            })))
            .child(
                ui::round_button("tour-close", "x", false, 34., 14., palette)
                    .tooltip(ui::tip(t("Close"), *palette))
                    .on_click(move |_, _, cx| {
                        let _ = weak.update(cx, |app, cx| app.close_tour(cx));
                    }),
            )
    }

    /// A slide's screenshot, enlarged on click.
    fn tour_picture(&self, slide: &TourSlide, wide: bool, palette: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let frame = div()
            .w_full()
            .when(wide, |s| s.h(px(360.)))
            .when(!wide, |s| s.h_full())
            .rounded(px(16.))
            .overflow_hidden()
            .bg(glass::picture_ground())
            .border_1()
            .border_color(glass::lit_edge(palette))
            .shadow(glass::glow(palette.accent.opacity(0.18), 24.));
        match shot_path(slide.key) {
            Some(path) => {
                let open = path.clone();
                frame
                    .id(SharedString::from(format!("tour-shot-{}", slide.key)))
                    .relative()
                    .cursor_pointer()
                    .on_click(cx.listener(move |app, _, _, cx| {
                        if let Some(page) = app.tour.as_mut() {
                            page.zoomed = Some(open.clone());
                        }
                        cx.notify();
                    }))
                    .child(img(SharedString::from(path)).size_full().object_fit(ObjectFit::Contain))
                    .child(
                        ui::floating_glass()
                            .absolute()
                            .right(px(12.))
                            .bottom(px(12.))
                            .px(px(10.))
                            .py(px(5.))
                            .rounded_full()
                            .flex()
                            .items_center()
                            .gap(px(6.))
                            .text_size(px(11.))
                            .child(icon("maximize", 12.))
                            .child(t("View larger")),
                    )
                    .into_any_element()
            }
            None => frame
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap(px(14.))
                .bg(glass::lit(palette))
                .text_color(palette.text_secondary)
                .child(
                    div()
                        .size(px(140.))
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded_full()
                        .border_1()
                        .border_color(palette.sky.opacity(0.3))
                        .child(
                            div()
                                .size(px(92.))
                                .flex()
                                .items_center()
                                .justify_center()
                                .rounded_full()
                                .bg(glass::accent_fill(palette))
                                .shadow(glass::accent_glow(palette))
                                .text_color(palette.on_accent)
                                .child(icon(glyph_of(slide), 40.)),
                        ),
                )
                .child(div().text_size(px(13.)).child(t(slide.chapter)))
                .into_any_element(),
        }
    }

    fn tour_slides(&self, page: &TourPage, palette: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let Some(slide) = page.slides.get(page.at).copied() else { return div().into_any_element() };
        let last = page.at + 1 >= page.slides.len();
        let white = gpui::white();
        let copy = ui::hero_card(palette)
            .w(px(400.))
            .h_full()
            .flex_none()
            .p(px(30.))
            .flex()
            .flex_col()
            .justify_center()
            .gap(px(10.))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(10.))
                    .child(
                        div()
                            .size(px(40.))
                            .flex_none()
                            .flex()
                            .items_center()
                            .justify_center()
                            .rounded(px(12.))
                            .bg(white.opacity(0.12))
                            .border_1()
                            .border_color(white.opacity(0.2))
                            .text_color(white)
                            .child(icon(glyph_of(slide), 19.)),
                    )
                    .child(
                        div()
                            .text_size(px(11.))
                            .font_weight(FontWeight::BOLD)
                            .text_color(crate::theme::c(crate::theme::SKY_300))
                            .child(crate::i18n::upper(t(slide.chapter))),
                    )
                    .when(is_new(slide, &page.seen), |s| s.child(pill(t("New"), palette))),
            )
            .child(
                div()
                    .mt(px(6.))
                    .text_size(px(28.))
                    .font_weight(FontWeight::EXTRA_BOLD)
                    .line_height(px(34.))
                    .text_color(white)
                    .child(t(slide.title)),
            )
            .child(div().text_size(px(14.)).line_height(px(22.)).text_color(white.opacity(0.82)).child(t(slide.body)))
            .child(card_hint(slide));
        let main = div()
            .flex_1()
            .min_h_0()
            .p(px(24.))
            .flex()
            .gap(px(24.))
            .child(div().flex_1().min_w_0().child(self.tour_picture(slide, false, palette, cx)))
            .child(copy);
        let (quiet, over) = (palette.track_strong, palette.text_tertiary);
        let dots = div().flex().flex_none().items_center().gap(px(6.)).children(page.slides.iter().enumerate().map(|(i, slide)| {
            let on = i == page.at;
            div()
                .id(SharedString::from(format!("tour-dot-{}", slide.key)))
                .h(px(6.))
                .w(px(if on { 22. } else { 6. }))
                .rounded_full()
                .cursor_pointer()
                .when(on, |s| s.bg(glass::angled(90., palette.accent, palette.violet)).shadow(glass::glow(palette.accent.opacity(0.6), 8.)))
                .when(!on, |s| s.bg(quiet).hover(move |s| s.bg(over)))
                .tooltip(ui::tip(t(slide.title), *palette))
                .on_click(cx.listener(move |app, _, _, cx| app.tour_step(i, cx)))
        }));
        let at = page.at;
        let footer = div()
            .flex_none()
            .h(px(68.))
            .px(px(28.))
            .flex()
            .items_center()
            .justify_between()
            .border_t_1()
            .border_color(glass::hairline(palette))
            .child(
                nav_button("tour-back", t("Back"), false, Some("arrow-left"), at > 0, palette)
                    .on_click(cx.listener(move |app, _, _, cx| app.tour_step(at.saturating_sub(1), cx))),
            )
            .child(dots)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(12.))
                    .child(
                        ui::tabular(div())
                            .text_size(px(12.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(palette.text_tertiary)
                            .child(format!("{} / {}", at + 1, page.slides.len())),
                    )
                    .child(nav_button("tour-next", if last { t("Done") } else { t("Next") }, true, None, true, palette)
                        .child(icon(if last { "check" } else { "chevron-right" }, 14.))
                        .on_click(
                        cx.listener(move |app, _, _, cx| if last { app.close_tour(cx) } else { app.tour_step(at + 1, cx) }),
                    )),
            );
        ui::panel(palette)
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            .overflow_hidden()
            .child(main)
            .child(footer)
            .into_any_element()
    }

    fn tour_section(&self, slide: &TourSlide, fresh: bool, palette: &Palette, cx: &mut Context<Self>) -> Div {
        let story = if slide.story.is_empty() { t(slide.body) } else { t(slide.story) };
        div()
            .mt(px(16.))
            .p(px(24.))
            .rounded(px(ui::RADIUS_PANEL))
            .bg(glass::panel_fill(palette))
            .border_1()
            .border_color(glass::edge(palette))
            .shadow(glass::panel_depth(palette))
            .flex()
            .flex_col()
            .gap(px(10.))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .text_size(px(11.))
                    .font_weight(FontWeight::BOLD)
                    .text_color(palette.sky)
                    .child(crate::i18n::upper(t(slide.chapter)))
                    .when(fresh, |s| s.child(pill(t("New"), palette))),
            )
            .child(div().text_size(px(22.)).font_weight(FontWeight::EXTRA_BOLD).child(t(slide.title)))
            .child(self.tour_picture(slide, true, palette, cx))
            .children(story.split("\n\n").filter(|p| !p.trim().is_empty()).map(|paragraph| {
                div().text_size(px(14.)).line_height(px(22.)).text_color(palette.text_secondary).child(paragraph.trim().to_owned())
            }))
            .child(hint(slide, palette))
    }

    fn tour_article(&self, page: &TourPage, version: &'static str, palette: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let plan = article_plan(version);
        let running = running_version();
        let patches = |notes: Vec<ReleaseNote>| -> Option<Div> {
            (!notes.is_empty()).then(|| {
                div()
                    .mt(px(16.))
                    .p(px(18.))
                    .rounded(px(ui::RADIUS_PANEL))
                    .bg(glass::panel_fill(palette))
                    .border_1()
                    .border_color(glass::edge(palette))
                    .flex()
                    .flex_col()
                    .gap(px(12.))
                    .children(notes.into_iter().map(|note| {
                    let changes: Vec<&'static str> =
                        if note.changes.is_empty() { vec![release_notes::GENERIC] } else { note.changes.to_vec() };
                    div()
                        .flex()
                        .items_start()
                        .gap(px(12.))
                        .child(div().w(px(64.)).flex_none().flex().child(release_badge(note.version, palette)))
                        .child(div().flex_1().min_w_0().flex().flex_col().gap(px(4.)).children(changes.into_iter().map(|change| {
                            div()
                                .flex()
                                .gap(px(8.))
                                .text_size(px(13.))
                                .line_height(px(20.))
                                .text_color(palette.text_secondary)
                                .child(div().mt(px(8.)).size(px(4.)).flex_none().rounded_full().bg(palette.sky))
                                .child(div().flex_1().min_w_0().child(t(change)))
                        })))
                }))
            })
        };
        let feature_heading = |feature: &str| {
            div()
                .pt(px(28.))
                .flex()
                .items_center()
                .gap(px(10.))
                .child(release_badge(feature, palette))
                .child(div().text_size(px(20.)).font_weight(FontWeight::BOLD).child(f("What {0} brought", &[&feature])))
        };

        // Width in pixels from the last frame: a relative width not yet resolved measured the text wider than drawn,
        // cutting the article short.
        let view_width = f32::from(page.scroll.bounds().size.width) - 64.;
        let column_width = if view_width > 0. { view_width.min(760.) } else { 760. };
        let mut column = div().w(px(column_width)).flex_none().flex().flex_col().pb(px(64.)).child(
            div()
                .pt(px(32.))
                .flex()
                .flex_col()
                .gap(px(8.))
                .child(div().flex().child(release_badge(&running, palette)))
                .child(div().text_size(px(34.)).font_weight(FontWeight::EXTRA_BOLD).child(t("What's new")))
                .child(
                    div()
                        .text_size(px(14.))
                        .text_color(palette.text_secondary)
                        .child(t("What this release brought, what it costs and where its edges are.")),
                ),
        );
        let newer_ones = since(version, super::running_static());
        if !newer_ones.is_empty() {
            column = column.children(patches(newer_ones)).child(feature_heading(version));
        }
        if plan.arrived.is_empty() {
            column = column.child(
                div().pt(px(16.)).text_size(px(14.)).text_color(palette.text_secondary).child(t("Nothing new in this release.")),
            );
        }
        for slide in &plan.arrived {
            column = column.child(self.tour_section(slide, true, palette, cx));
        }

        // Every earlier release, newest first: the minor ones, then the feature release they followed.
        let mut history = div().flex().flex_col();
        let mut any = false;
        let mut newer: &str = version;
        for feature in &plan.earlier_features {
            if let Some(block) = patches(between(feature, newer)) {
                history = history.child(block);
            }
            history = history.child(feature_heading(feature));
            for slide in ALL.iter().filter(|slide| slide.since == *feature) {
                history = history.child(self.tour_section(slide, false, palette, cx));
            }
            any = true;
            newer = feature;
        }
        if let Some(block) = patches(between("", newer)) {
            history = history.child(block);
            any = true;
        }
        if any {
            column = column
                .child(div().pt(px(40.)).text_size(px(24.)).font_weight(FontWeight::BOLD).child(t("Earlier releases")))
                .child(history);
        }

        if !plan.before.is_empty() {
            let cards = div().pt(px(12.)).flex().flex_wrap().gap(px(10.)).children(plan.before.iter().map(|slide| {
                let key = slide.key;
                let hover = glass::card_hover(palette);
                div()
                    .id(SharedString::from(format!("tour-card-{key}")))
                    .w(px(240.))
                    .p(px(14.))
                    .rounded(px(ui::RADIUS_CARD))
                    .bg(glass::panel_fill(palette))
                    .border_1()
                    .border_color(glass::edge(palette))
                    .cursor_pointer()
                    .hover(move |s| s.bg(hover))
                    .flex()
                    .items_center()
                    .gap(px(12.))
                    .on_click(cx.listener(move |app, _, _, cx| app.show_tour(deck(), None, Some(key), cx)))
                    .child(
                        div()
                            .size(px(34.))
                            .flex_none()
                            .flex()
                            .items_center()
                            .justify_center()
                            .rounded_full()
                            .bg(glass::lit(palette))
                            .border_1()
                            .border_color(glass::lit_edge(palette))
                            .text_color(palette.sky)
                            .child(icon(glyph_of(slide), 16.)),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap(px(2.))
                            .child(div().text_size(px(13.)).font_weight(FontWeight::SEMIBOLD).child(t(slide.title)))
                            .child(div().text_size(px(12.)).text_color(palette.text_secondary).child(t(slide.chapter))),
                    )
            }));
            column = column
                .child(
                    div().pt(px(40.)).text_size(px(24.)).font_weight(FontWeight::BOLD).child(t("Everything else the program does")),
                )
                .child(cards);
        }
        column = column.child(
            div()
                .pt(px(40.))
                .flex()
                .flex_col()
                .items_center()
                .gap(px(12.))
                .child(div().text_size(px(14.)).text_color(palette.text_secondary).child(t("Want the whole tour instead?")))
                .child(
                    nav_button("tour-whole", t("Discover Alptra TV"), true, Some("explore"), true, palette)
                        .on_click(cx.listener(|app, _, _, cx| app.show_tour(deck(), None, None, cx))),
                ),
        );
        ui::panel(palette)
            .relative()
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            .child(
                div()
                    .id("tour-article")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .track_scroll(&page.scroll)
                    .px(px(32.))
                    .flex()
                    .justify_center()
                    .child(column),
            )
            // Placed in the article's side padding so the text keeps its width.
            .child(ui::scrollbar("tour-article-bar", &page.scroll, palette).absolute().top(px(8.)).bottom(px(8.)).right(px(6.)))
            .into_any_element()
    }
}
