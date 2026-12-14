//! The feature tour as a window page, like the settings: one slide per feature. It opens on first run and after
//! an update (with only the update's slides); the settings reopen the full deck or the release notes.

mod page;
pub mod slides;

use std::cmp::Ordering;

use alptra_engine::iptv::store::{IptvKeys, IptvStore};
use gpui::{Context, FocusHandle, ScrollHandle};

use super::settings::release_notes::{compare, running_version};
use super::tv;
use super::AlptraApp;
pub use slides::{TourSlide, ALL, THIS_VERSION};

/// The running version, as a static string for the release notes.
pub fn running_static() -> &'static str {
    static RUNNING: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    RUNNING.get_or_init(running_version)
}

/// The full tour, opened manually or on first run: every slide except release news.
pub fn deck() -> Vec<&'static TourSlide> {
    ALL.iter().filter(|slide| !slide.news_only).collect()
}

/// Slides added since `seen`, or the whole tour when nothing has been seen.
pub fn newer_than(seen: &str) -> Vec<&'static TourSlide> {
    if seen.trim().is_empty() {
        return deck();
    }
    ALL.iter().filter(|slide| compare(slide.since, seen) == Ordering::Greater).collect()
}

/// Marked new: newer than what was seen, or from this release.
pub fn is_new(slide: &TourSlide, seen: &str) -> bool {
    (!seen.trim().is_empty() && compare(slide.since, seen) == Ordering::Greater) || slide.since == THIS_VERSION
}

/// The starting slide: the requested one, else the first.
pub fn start_index(slides: &[&TourSlide], key: Option<&str>) -> usize {
    key.and_then(|key| slides.iter().position(|slide| slide.key == key)).unwrap_or(0)
}

/// The contents of a feature release's notes.
#[derive(Debug, PartialEq, Eq)]
pub struct ArticlePlan {
    /// The slides that came with it.
    pub arrived: Vec<&'static TourSlide>,
    /// Earlier feature releases, newest first, each written out in full; the first release is left to the cards.
    pub earlier_features: Vec<&'static str>,
    /// Everything else, newest first, as cards.
    pub before: Vec<&'static TourSlide>,
}

pub fn article_plan(version: &str) -> ArticlePlan {
    let arrived = ALL.iter().filter(|slide| slide.since == version).collect();
    let mut features: Vec<&'static str> =
        ALL.iter().map(|slide| slide.since).filter(|since| compare(since, version) == Ordering::Less).collect();
    features.sort_by(|a, b| compare(a, b));
    features.dedup_by(|a, b| compare(a, b) == Ordering::Equal);
    let earlier_features: Vec<&'static str> = features.into_iter().skip(1).rev().collect();
    let before = ALL
        .iter()
        .rev()
        .filter(|slide| slide.since != version && !earlier_features.contains(&slide.since))
        .collect();
    ArticlePlan { arrived, earlier_features, before }
}

/// The page state while open.
pub struct TourPage {
    slides: Vec<&'static TourSlide>,
    seen: String,
    at: usize,
    /// Shows this version's release notes instead of the slides.
    article: Option<&'static str>,
    /// The image shown enlarged over the page.
    zoomed: Option<String>,
    focus: FocusHandle,
    focus_pending: bool,
    scroll: ScrollHandle,
}

impl AlptraApp {
    /// Shows the tour if due: everything on first run, then what each update added; nothing if this version was seen.
    pub(super) fn show_tour_if_due(&mut self, cx: &mut Context<Self>) {
        if self.quit_requested || self.setup.is_some() {
            return;
        }
        tv::work(
            cx,
            || match IptvStore::open(None).and_then(|store| store.get_text(IptvKeys::TOUR_SEEN, "")) {
                Ok(seen) => seen,
                Err(e) => {
                    log::info!("tour: what was seen is unreadable: {e}");
                    running_version()
                }
            },
            |app, seen, cx| {
                if app.quit_requested || app.setup.is_some() || compare(&seen, &running_version()) != Ordering::Less {
                    return;
                }
                let slides = newer_than(&seen);
                if slides.is_empty() {
                    // Nothing new, but the version is stored so it is not checked again.
                    app.keep_tour_seen();
                    return;
                }
                log::info!("tour: {} slides, last seen {}", slides.len(), if seen.is_empty() { "never" } else { &seen });
                app.show_tour(slides, Some(seen), None, cx);
            },
        );
    }

    /// Opens the tour at `start`, or its first slide; `seen` is read from the store when not given.
    pub(super) fn show_tour(
        &mut self,
        slides: Vec<&'static TourSlide>,
        seen: Option<String>,
        start: Option<&str>,
        cx: &mut Context<Self>,
    ) {
        let slides = if slides.is_empty() { deck() } else { slides };
        let at = start_index(&slides, start);
        match seen {
            Some(seen) => self.open_tour(slides, seen, at, None, cx),
            None => tv::work(
                cx,
                || IptvStore::open(None).and_then(|store| store.get_text(IptvKeys::TOUR_SEEN, "")).unwrap_or_default(),
                move |app, seen, cx| app.open_tour(slides, seen, at, None, cx),
            ),
        }
    }

    /// This release's notes, on the tour page but as an article.
    pub(super) fn show_release_article(&mut self, cx: &mut Context<Self>) {
        self.open_tour(ALL.iter().collect(), String::new(), 0, Some(THIS_VERSION), cx);
    }

    fn open_tour(
        &mut self,
        slides: Vec<&'static TourSlide>,
        seen: String,
        at: usize,
        article: Option<&'static str>,
        cx: &mut Context<Self>,
    ) {
        self.close_settings(cx);
        self.set_guide_visible(false, cx);
        self.close_manager(cx);
        self.tv.menu = None;
        let focus = cx.focus_handle();
        self.tour = Some(TourPage {
            slides,
            seen,
            at,
            article,
            zoomed: None,
            focus,
            focus_pending: true,
            scroll: ScrollHandle::new(),
        });
        log::info!("tour opened");
        cx.notify();
    }

    pub(super) fn close_tour(&mut self, cx: &mut Context<Self>) {
        if self.tour.take().is_none() {
            return;
        }
        self.keep_tour_seen();
        self.tour_refocus = true;
        log::info!("tour closed");
        cx.notify();
    }

    /// Marks this version's tour as seen so it does not open by itself again.
    fn keep_tour_seen(&mut self) {
        let version = running_version();
        self.tv.write(move || IptvStore::open(None)?.set_text(IptvKeys::TOUR_SEEN, &version), "keeping the tour seen");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tour_deck_leaves_the_news_out() {
        assert_eq!(ALL.len(), 26);
        assert_eq!(deck().len(), 25);
        assert!(deck().iter().all(|slide| slide.key != "tuners"));
        let keys: std::collections::HashSet<_> = ALL.iter().map(|slide| slide.key).collect();
        assert_eq!(keys.len(), ALL.len());
    }

    #[test]
    fn tour_newer_than_what_was_seen() {
        assert_eq!(newer_than("").len(), deck().len());
        assert_eq!(newer_than("  ").len(), deck().len());
        let after_1_3: Vec<_> = newer_than("1.3.0").iter().map(|slide| slide.key).collect();
        assert_eq!(after_1_3, ["vod", "movie-channels", "tuners"]);
        assert!(newer_than("1.5.6").is_empty());
        assert!(newer_than("1.10.0").is_empty());
    }

    #[test]
    fn tour_new_marks() {
        let vod = ALL.iter().find(|slide| slide.key == "vod").unwrap();
        assert!(is_new(vod, "1.3.9"));
        assert!(!is_new(vod, "1.4.0"));
        assert!(!is_new(vod, ""));
    }

    #[test]
    fn tour_starts_at_the_slide_asked_for() {
        let slides = deck();
        assert_eq!(start_index(&slides, Some("guide")), slides.iter().position(|s| s.key == "guide").unwrap());
        assert_eq!(start_index(&slides, Some("nothing")), 0);
        assert_eq!(start_index(&slides, None), 0);
    }

    #[test]
    fn tour_article_of_a_feature_release() {
        let plan = article_plan("1.5.0");
        assert_eq!(plan.arrived.iter().map(|s| s.key).collect::<Vec<_>>(), ["tuners"]);
        assert_eq!(plan.earlier_features, ["1.4.0", "1.3.0"]);
        assert!(plan.before.iter().all(|slide| slide.since == "1.0.0"));
        assert_eq!(plan.before.first().map(|s| s.key), Some("backup"));

        let none = article_plan(THIS_VERSION);
        assert!(none.arrived.is_empty());
        assert_eq!(none.earlier_features, ["1.5.0", "1.4.0", "1.3.0"]);
    }

    #[test]
    fn tour_story_paragraphs() {
        let timeshift = ALL.iter().find(|slide| slide.key == "timeshift").unwrap();
        assert_eq!(timeshift.story.split("\n\n").count(), 4);
    }
}
