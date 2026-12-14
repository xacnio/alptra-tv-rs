//! Films and series: progress of the persistent TMDB/OMDb cache over the VOD keys.

use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

use gpui::{div, prelude::*, px, AnyElement, Context, Window};

use super::widgets;
use super::{schema, SettingsEvent, SettingsView};
use crate::app::vod::metadata;
use crate::i18n::{f, t, t_owned};
use crate::theme::Palette;

/// Metadata cache progress, as reported by its worker.
#[derive(Clone, Debug, PartialEq)]
struct VodMetadataProgress {
    state: String,
    running: bool,
    total: usize,
    completed: usize,
    matched: usize,
    failed: usize,
    waiting: usize,
    percent: f32,
}

impl Default for VodMetadataProgress {
    fn default() -> Self {
        Self { state: "Idle".to_owned(), running: false, total: 0, completed: 0, matched: 0, failed: 0, waiting: 0, percent: 0. }
    }
}

impl VodMetadataProgress {
    /// The current pass.
    fn now() -> Self {
        let p = metadata::progress();
        let percent = if p.total == 0 { 0. } else { (p.completed as f32 * 100. / p.total as f32).clamp(0., 100.) };
        Self {
            state: p.state.to_owned(),
            running: p.running,
            total: p.total,
            completed: p.completed,
            matched: p.matched,
            failed: p.failed,
            waiting: p.waiting,
            percent,
        }
    }
}

/// Bumped on each visit to the page, so only the latest one keeps drawing the progress.
static VISIT: AtomicU32 = AtomicU32::new(0);

/// The line under the cache title.
fn progress_text(progress: &VodMetadataProgress) -> String {
    let mut text = if progress.total == 0 {
        t_owned(&progress.state)
    } else {
        f(
            "{0}/{1} titles cached · {2} matched · {3} failed",
            &[&progress.completed, &progress.total, &progress.matched, &progress.failed],
        )
    };
    if progress.waiting > 0 {
        text.push_str(" · ");
        text.push_str(&f("{0} waiting for OMDb's daily limit", &[&progress.waiting]));
    }
    text
}

impl SettingsView {
    /// Progress redraws while the page is open.
    pub(super) fn enter_vod(&mut self, cx: &mut Context<Self>) {
        let visit = VISIT.fetch_add(1, Ordering::Relaxed) + 1;
        cx.spawn(async move |this, cx| {
            let mut last = VodMetadataProgress::now();
            loop {
                cx.background_executor().timer(Duration::from_millis(500)).await;
                if VISIT.load(Ordering::Relaxed) != visit {
                    return;
                }
                let now = VodMetadataProgress::now();
                let open = this.update(cx, |view, cx| {
                    if view.group != schema::VOD {
                        return false;
                    }
                    if now != last {
                        cx.notify();
                    }
                    true
                });
                if !matches!(open, Ok(true)) {
                    return;
                }
                last = now;
            }
        })
        .detach();
    }

    pub(super) fn render_vod(&mut self, palette: &Palette, window: &mut Window, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let mut out = vec![widgets::note(
            t("Metadata is cached for every film and series in the background. You can close the catalogue; completed matches stay on disk for 30 days."),
            palette,
        )
        .into_any_element()];

        let progress = VodMetadataProgress::now();
        let indeterminate = progress.running && progress.total == 0;
        let control = if progress.running {
            widgets::button("vod-cache-stop", t("Stop"), true, palette, cx, |_, _, cx| {
                metadata::stop();
                cx.notify();
            })
        } else {
            widgets::button("vod-cache-start", t("Start cache"), true, palette, cx, |_, _, cx| {
                cx.emit(SettingsEvent::VodMetadataStartRequested)
            })
        };
        let side = div()
            .w(px(220.))
            .flex()
            .flex_col()
            .items_end()
            .gap(px(8.))
            .child(widgets::progress_bar(
                "vod-cache-progress",
                if indeterminate { None } else { Some(progress.percent / 100.) },
                palette,
            ))
            .child(control);
        let label = div()
            .flex()
            .flex_col()
            .gap(px(4.))
            .child(div().text_size(px(14.)).child(t("TMDB / OMDb cache")))
            .child(crate::app::ui::tabular(widgets::line(progress_text(&progress), palette)));
        out.push(widgets::group(None, None, vec![widgets::item(label, side).into_any_element()], palette));

        out.extend(self.render_generic(schema::VOD, palette, window, cx));
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn progress_counts_and_waits_are_said() {
        let _turn = crate::i18n::TURN.lock().unwrap_or_else(|e| e.into_inner());
        let idle = VodMetadataProgress::default();
        assert_eq!(progress_text(&idle), t("Idle"));
        let busy = VodMetadataProgress { total: 10, completed: 4, matched: 3, failed: 1, waiting: 2, ..idle };
        let text = progress_text(&busy);
        assert!(text.starts_with(&f("{0}/{1} titles cached · {2} matched · {3} failed", &[&4, &10, &3, &1])));
        assert!(text.ends_with(&f("{0} waiting for OMDb's daily limit", &[&2])));
    }
}
