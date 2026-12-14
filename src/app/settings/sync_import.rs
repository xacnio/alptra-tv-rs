//! First sync after signing in from setup, step by step: connect, read other devices, apply their data, read
//! received playlists. Warns not to close the program, shows the result, and offers retry or skip on failure.

use std::rc::Rc;
use std::sync::atomic::AtomicBool;

use alptra_engine::sync::sync_service::{SyncImportProgress, SyncImportStage, SyncImportSummary};
use futures::StreamExt;
use gpui::{div, prelude::*, px, AnyElement, Context, Window};

use super::sync::sync_service;
use super::widgets::{self, DialogButton};
use super::{Dialog, DialogBody, SettingsView};
use crate::app::ui::{caution, critical, icon};
use crate::i18n::{f, t};
use crate::theme::Palette;

const STEPS: [(SyncImportStage, &str); 4] = [
    (SyncImportStage::Connecting, "Connecting to Google Drive"),
    (SyncImportStage::ReadingDevices, "Reading your other devices"),
    (SyncImportStage::Applying, "Applying playlists, channels, settings, continue watching and the dish list"),
    (SyncImportStage::ReadingPlaylists, "Reading the playlists"),
];

#[derive(Default)]
pub struct SyncImportState {
    open: bool,
    running: bool,
    progress: Option<SyncImportProgress>,
    /// What arrived, or why not.
    outcome: Option<Result<String, String>>,
    runs: u64,
}

enum ImportNews {
    Progress(SyncImportProgress),
    Done(Result<SyncImportSummary, String>),
}

/// What the first sync brought, as shown at the end.
pub fn summary(summary: &SyncImportSummary) -> String {
    if summary.devices == 0 {
        return t("No other device has synced with this Google account yet. What you do here now goes to the devices you sign in on later.")
            .to_owned();
    }
    let mut lines = vec![
        f("Read from {0} other device(s):", &[&summary.devices]),
        f("Playlists: {0}", &[&summary.playlists]),
        f("Favourites and channel arrangement: {0}", &[&summary.channels]),
        f("Settings: {0}", &[&summary.settings]),
        f("Continue watching: {0}", &[&summary.continue_watching]),
        if summary.dish { t("Satellite list: brought in") } else { t("Satellite list: none") }.to_owned(),
    ];
    if summary.playlists_read + summary.playlists_failed > 0 {
        lines.push(if summary.playlists_failed == 0 {
            f("{0} playlist(s) read.", &[&summary.playlists_read])
        } else {
            f(
                "{0} playlist(s) read, {1} could not be read; they are tried again when opened.",
                &[&summary.playlists_read, &summary.playlists_failed],
            )
        });
    }
    lines.join("\n")
}

/// One step's line: its text, with progress when it is the current counting step.
pub fn step_line(index: usize, progress: Option<SyncImportProgress>) -> String {
    let text = t(STEPS[index].1);
    match progress {
        Some(p) if STEPS[index].0 == p.stage && p.total > 0 => format!("{text} ({})", f("{0} of {1}", &[&p.done, &p.total])),
        _ => text.to_owned(),
    }
}

impl SettingsView {
    /// Runs the first sync after sign-in in a dialog over the page; called by the setup's Google step.
    #[allow(dead_code)]
    pub(in crate::app) fn show_sync_import(&mut self, cx: &mut Context<Self>) {
        if self.sync.import.open {
            return;
        }
        self.sync.import.open = true;
        self.run_sync_import(cx);
    }

    fn run_sync_import(&mut self, cx: &mut Context<Self>) {
        let state = &mut self.sync.import;
        state.runs += 1;
        state.running = true;
        state.outcome = None;
        state.progress = Some(SyncImportProgress { stage: SyncImportStage::Connecting, done: 0, total: 0 });
        let run = state.runs;
        let dialog = self.sync_import_dialog();
        self.open_dialog(dialog, cx);

        let (news, mut heard) = futures::channel::mpsc::unbounded::<ImportNews>();
        let spawned = std::thread::Builder::new().name("sync-import".into()).spawn(move || {
            let progress_news = news.clone();
            let result = sync_service()
                .import(
                    move |progress| {
                        let _ = progress_news.unbounded_send(ImportNews::Progress(progress));
                    },
                    &AtomicBool::new(false),
                )
                .map_err(|e| e.to_string());
            let _ = news.unbounded_send(ImportNews::Done(result));
        });
        if let Err(e) = spawned {
            log::warn!("setup: first sync not started: {e}");
            self.import_news(run, ImportNews::Done(Err(e.to_string())), cx);
            return;
        }
        cx.spawn(async move |this, cx| {
            while let Some(item) = heard.next().await {
                if this.update(cx, |view, cx| view.import_news(run, item, cx)).is_err() {
                    break;
                }
            }
        })
        .detach();
    }

    fn import_news(&mut self, run: u64, news: ImportNews, cx: &mut Context<Self>) {
        let state = &mut self.sync.import;
        if state.runs != run || !state.open {
            return;
        }
        match news {
            ImportNews::Progress(progress) => state.progress = Some(progress),
            ImportNews::Done(result) => {
                state.running = false;
                state.outcome = Some(match result {
                    Ok(done) => {
                        log::info!("setup: first sync done: {done:?}");
                        Ok(summary(&done))
                    }
                    Err(message) => {
                        log::info!("setup: first sync failed: {message}");
                        Err(format!(
                            "{}\n{}",
                            f("The sync did not get through: {0}", &[&message]),
                            t("Try again, or skip: sync tries again by itself later.")
                        ))
                    }
                });
                // The buttons change with the outcome.
                if self.dialog.is_some() {
                    let dialog = self.sync_import_dialog();
                    self.dialog = Some(dialog);
                }
            }
        }
        cx.notify();
    }

    fn sync_import_dialog(&self) -> Dialog {
        let state = &self.sync.import;
        let failed = matches!(state.outcome, Some(Err(_)));
        let content: super::DialogContent = Rc::new(|view: &mut SettingsView, palette: &Palette, _: &mut Window, _: &mut Context<SettingsView>| {
            view.sync_import_body(palette)
        });
        Dialog {
            title: t("Bringing in your other devices").to_owned(),
            body: DialogBody::Custom(content),
            primary: failed.then(|| t("Try again").to_owned()),
            secondary: None,
            close: match &state.outcome {
                None => None,
                Some(Ok(_)) => Some(t("Continue").to_owned()),
                Some(Err(_)) => Some(t("Skip").to_owned()),
            },
            default: if failed { DialogButton::Primary } else { DialogButton::Close },
            primary_enabled: true,
            width: 480.,
            answer: Rc::new(|view, button, _, cx| {
                // Cannot be closed by Esc or otherwise while running: only by its own buttons, once shown.
                if view.sync.import.running {
                    let dialog = view.sync_import_dialog();
                    view.open_dialog(dialog, cx);
                    return;
                }
                if button == DialogButton::Primary && matches!(view.sync.import.outcome, Some(Err(_))) {
                    view.run_sync_import(cx);
                    return;
                }
                view.sync.import.open = false;
            }),
        }
    }

    fn sync_import_body(&self, palette: &Palette) -> AnyElement {
        let state = &self.sync.import;
        let finished = matches!(state.outcome, Some(Ok(_)));
        let at = state.progress.and_then(|p| STEPS.iter().position(|(stage, _)| *stage == p.stage)).unwrap_or(0);
        let mut list = div().flex().flex_col().gap(px(8.));
        for index in 0..STEPS.len() {
            let glyph = if finished || index < at {
                Some("check")
            } else if index == at && state.running {
                Some("play")
            } else {
                None
            };
            let lit = finished || index <= at;
            list = list.child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .child(div().w(px(20.)).flex_none().children(glyph.map(|g| icon(g, 14.))))
                    .child(
                        div()
                            .text_size(px(14.))
                            .text_color(if lit { palette.text } else { palette.text_secondary })
                            .child(step_line(index, state.progress)),
                    ),
            );
        }
        let mut body = div().min_w(px(420.)).flex().flex_col().gap(px(12.)).child(list);
        if state.running {
            body = body
                .child(widgets::progress_bar("sync-import-bar", None, palette))
                .child(div().text_size(px(14.)).text_color(caution(palette)).child(t("Do not close Alptra TV until this is done.")));
        }
        match &state.outcome {
            Some(Ok(text)) => body = body.child(div().text_size(px(14.)).child(text.clone())),
            Some(Err(text)) => {
                body = body
                    .child(widgets::progress_bar("sync-import-bar", Some(1.0), palette))
                    .child(div().text_size(px(14.)).text_color(critical(palette)).child(text.clone()));
            }
            None => {}
        }
        body.into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nothing_from_other_devices_is_said_so() {
        let _turn = crate::i18n::TURN.lock().unwrap_or_else(|e| e.into_inner());
        let text = summary(&SyncImportSummary::default());
        assert_eq!(text, t("No other device has synced with this Google account yet. What you do here now goes to the devices you sign in on later."));
    }

    #[test]
    fn a_summary_counts_what_came() {
        let _turn = crate::i18n::TURN.lock().unwrap_or_else(|e| e.into_inner());
        let done = SyncImportSummary {
            devices: 2,
            playlists: 3,
            channels: 4,
            settings: 5,
            continue_watching: 6,
            dish: true,
            playlists_read: 3,
            playlists_failed: 0,
        };
        let lines: Vec<String> = summary(&done).lines().map(str::to_owned).collect();
        assert_eq!(lines.len(), 7);
        assert_eq!(lines[0], f("Read from {0} other device(s):", &[&2]));
        assert_eq!(lines[5], t("Satellite list: brought in"));
        assert_eq!(lines[6], f("{0} playlist(s) read.", &[&3]));

        let failed = SyncImportSummary { playlists_read: 1, playlists_failed: 2, dish: false, ..done.clone() };
        let text = summary(&failed);
        assert!(text.contains(&f("{0} playlist(s) read, {1} could not be read; they are tried again when opened.", &[&1, &2])));
        assert!(text.contains(t("Satellite list: none")));

        let none_read = SyncImportSummary { playlists_read: 0, playlists_failed: 0, ..done };
        assert_eq!(summary(&none_read).lines().count(), 6);
    }

    #[test]
    fn the_step_in_hand_shows_its_count() {
        let _turn = crate::i18n::TURN.lock().unwrap_or_else(|e| e.into_inner());
        let progress = SyncImportProgress { stage: SyncImportStage::ReadingPlaylists, done: 1, total: 4 };
        assert_eq!(step_line(3, Some(progress)), format!("{} ({})", t("Reading the playlists"), f("{0} of {1}", &[&1, &4])));
        assert_eq!(step_line(0, Some(progress)), t("Connecting to Google Drive"));
        let uncounted = SyncImportProgress { stage: SyncImportStage::Connecting, done: 0, total: 0 };
        assert_eq!(step_line(0, Some(uncounted)), t("Connecting to Google Drive"));
    }
}
