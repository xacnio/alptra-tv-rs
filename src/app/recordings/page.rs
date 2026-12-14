//! The recordings page (from the title bar, guide or tray icon): the current recording with progress and
//! destination, upcoming plans, and finished recordings. New recordings are planned here from a channel's guide
//! or as a time window.

use std::rc::Rc;

use alptra_engine::catalog::recording_plans::{PlanState, RecordingPlan};
use chrono::{DateTime, FixedOffset, NaiveDate, NaiveTime, TimeDelta, Utc};
use gpui::{
    div, prelude::*, px, relative, uniform_list, AnyElement, ClickEvent, Context, FontWeight, KeyDownEvent,
    ScrollHandle, ScrollStrategy, UniformListScrollHandle, Window,
};

use super::text;
use crate::app::guide::day_name;
use crate::app::keys::Shortcut;
use crate::app::rows::{self, Programme, Row};
use crate::app::tv::{self, Severity};
use crate::app::chrome::GUTTER;
use crate::app::ui::{self, icon, ButtonKind};
use crate::app::vod::{TextField, Typed};
use crate::app::{glass, AlptraApp};
use crate::i18n::{f, t};
use crate::theme::Palette;

pub struct Page {
    planned: Vec<RecordingPlan>,
    finished: Vec<(RecordingPlan, Option<u64>)>,
    folder: String,
    loaded: bool,
    loading: bool,
    dialog: Option<Dialog>,
    scroll: ScrollHandle,
}

enum Dialog {
    /// No channels to plan on.
    NoChannels,
    New(Box<NewRecording>),
    Delete { plan: RecordingPlan, has_file: bool },
}

/// A manually planned recording: a channel, then a guide programme or a date and time window.
struct NewRecording {
    channels: Rc<Vec<Row>>,
    channel: usize,
    channel_scroll: UniformListScrollHandle,
    programme_scroll: ScrollHandle,
    body_scroll: ScrollHandle,
    from_guide: bool,
    programmes: Vec<Programme>,
    programme: Option<usize>,
    programmes_loaded: bool,
    serial: u64,
    day: NaiveDate,
    start: NaiveTime,
    end: NaiveTime,
    title: TextField,
    problem: Option<String>,
    busy: bool,
}

impl Page {
    fn new() -> Self {
        Self {
            planned: Vec::new(),
            finished: Vec::new(),
            folder: String::new(),
            loaded: false,
            loading: false,
            dialog: None,
            scroll: ScrollHandle::new(),
        }
    }
}

fn day_of(when: DateTime<Utc>, offset: FixedOffset) -> String {
    day_name(when.with_timezone(&offset).date_naive(), Utc::now().with_timezone(&offset).date_naive())
}

fn comma() -> bool {
    super::comma()
}

impl AlptraApp {
    pub(in crate::app) fn recordings_page_open(&self) -> bool {
        self.rec.page.is_some()
    }

    pub(in crate::app) fn set_recordings_page_visible(&mut self, visible: bool, cx: &mut Context<Self>) {
        if visible == self.recordings_page_open() {
            return;
        }
        if visible {
            self.set_guide_visible(false, cx);
            self.close_manager(cx);
            if self.vod.open {
                self.vod_set_page_visible(false, true, cx);
            }
            self.close_settings(cx);
            self.close_menu(cx);
            self.rec.page = Some(Page::new());
            self.reload_recordings_page(cx);
        } else {
            self.rec.page = None;
        }
        log::info!("recordings page {}", if visible { "opened" } else { "closed" });
        self.fit_window_shape(cx);
        cx.notify();
    }

    /// Reloads the lists; the page redraws every second while open.
    pub(super) fn reload_recordings_page(&mut self, cx: &mut Context<Self>) {
        let Some(page) = self.rec.page.as_mut() else { return };
        if page.loading {
            return;
        }
        let Some(plans) = self.rec.plans.clone().filter(|_| self.rec.available) else {
            page.loaded = true;
            return;
        };
        page.loading = true;
        cx.spawn(async move |this, cx| {
            let read = plans
                .run(|p| {
                    let planned = p.plans()?;
                    let finished = p.history(30)?.into_iter().map(|plan| {
                        let bytes = plan.file_bytes();
                        (plan, bytes)
                    });
                    Ok((planned, finished.collect::<Vec<_>>(), p.directory().display().to_string()))
                })
                .await;
            let _ = this.update(cx, |app, cx| {
                let Some(page) = app.rec.page.as_mut() else { return };
                page.loading = false;
                page.loaded = true;
                if let Some((planned, finished, folder)) = read {
                    page.planned = planned;
                    page.finished = finished;
                    page.folder = folder;
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn recordings_key(&mut self, event: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        let keystroke = &event.keystroke;
        let back = keystroke.key == "escape" || self.tv.shortcuts.for_keystroke(keystroke) == Some(Shortcut::Back);
        if !back {
            return;
        }
        match self.rec.page.as_mut() {
            Some(page) if page.dialog.is_some() => {
                page.dialog = None;
                cx.notify();
            }
            Some(_) => self.set_recordings_page_visible(false, cx),
            None => {}
        }
    }

    fn close_recordings_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(page) = self.rec.page.as_mut() {
            page.dialog = None;
        }
        window.focus(&self.tv.focus);
        cx.notify();
    }

    fn open_recording_file(&mut self, path: String, channel: String, title: String, cx: &mut Context<Self>) {
        if !std::path::Path::new(&path).is_file() {
            self.notify_user(t("File not found").into(), Severity::Warning, false, cx);
            return;
        }
        self.vod_play_recording(path, channel, title, cx);
    }

    fn reveal_recording_file(&mut self, path: String) {
        crate::app::settings::show_in_folder(std::path::Path::new(&path), false);
    }

    fn remove_plan(&mut self, plan: RecordingPlan, cx: &mut Context<Self>) {
        self.cancel_plan_id(plan, cx);
    }

    // --- new recording ---

    fn new_recording(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let channels: Rc<Vec<Row>> = Rc::new(self.tv.lists.satellite.clone());
        let offset = rows::offset_of(self.tv.settings.clock_offset_minutes);
        let current = self.tv.current.as_ref().map(|r| r.key.clone());
        let Some(page) = self.rec.page.as_mut() else { return };
        if channels.is_empty() {
            page.dialog = Some(Dialog::NoChannels);
            cx.notify();
            return;
        }
        let channel = current.and_then(|key| channels.iter().position(|r| r.key == key)).unwrap_or(0);
        let now_local = Utc::now().with_timezone(&offset).naive_local();
        let (start, end) = text::suggested_window(now_local);
        let scroll = UniformListScrollHandle::new();
        scroll.scroll_to_item(channel, ScrollStrategy::Center);
        page.dialog = Some(Dialog::New(Box::new(NewRecording {
            channels,
            channel,
            channel_scroll: scroll,
            programme_scroll: ScrollHandle::new(),
            body_scroll: ScrollHandle::new(),
            from_guide: true,
            programmes: Vec::new(),
            programme: None,
            programmes_loaded: false,
            serial: 0,
            day: start.date(),
            start: start.time(),
            end: end.time(),
            title: TextField::new("", cx),
            problem: None,
            busy: false,
        })));
        window.focus(&self.tv.focus);
        self.load_programmes(cx);
        cx.notify();
    }

    fn new_dialog(&mut self) -> Option<&mut NewRecording> {
        match self.rec.page.as_mut()?.dialog.as_mut()? {
            Dialog::New(new) => Some(new),
            _ => None,
        }
    }

    /// Loads the chosen channel's remaining guide programmes, soonest first.
    fn load_programmes(&mut self, cx: &mut Context<Self>) {
        let source = self.tv.source;
        let Some(new) = self.new_dialog() else { return };
        new.serial += 1;
        new.programmes_loaded = false;
        let serial = new.serial;
        let Some(row) = new.channels.get(new.channel).cloned() else { return };
        tv::work(
            cx,
            move || {
                let now = Utc::now();
                let mut list: Vec<Programme> =
                    rows::schedule_of(&row, source, now - alptra_engine::catalog::reader::LONGEST_PROGRAMME)
                        .into_iter()
                        .filter(|p| p.end > now)
                        .collect();
                list.sort_by_key(|p| p.start);
                list
            },
            move |app, list, cx| {
                let Some(new) = app.new_dialog().filter(|n| n.serial == serial) else { return };
                new.programme = (!list.is_empty()).then_some(0);
                new.programmes = list;
                new.programme_scroll = ScrollHandle::new();
                new.programmes_loaded = true;
                cx.notify();
            },
        );
    }

    fn choose_new_channel(&mut self, index: usize, cx: &mut Context<Self>) {
        let Some(new) = self.new_dialog() else { return };
        if new.channel == index {
            return;
        }
        new.channel = index;
        new.problem = None;
        new.programmes.clear();
        new.programme = None;
        self.load_programmes(cx);
        cx.notify();
    }

    fn plan_new_recording(&mut self, cx: &mut Context<Self>) {
        let offset = rows::offset_of(self.tv.settings.clock_offset_minutes);
        let Some(new) = self.new_dialog() else { return };
        if new.busy {
            return;
        }
        let Some(row) = new.channels.get(new.channel).cloned() else {
            new.problem = Some(t("Choose a channel.").into());
            cx.notify();
            return;
        };
        let (chosen, window) = if new.from_guide {
            let Some(programme) = new.programme.and_then(|i| new.programmes.get(i)).cloned() else {
                new.problem = Some(t("Choose a programme.").into());
                cx.notify();
                return;
            };
            (Some(programme), None)
        } else {
            let (from, to) = text::window_utc(new.day, new.start, new.end, offset);
            (None, Some((from, to, new.title.text.trim().to_owned())))
        };
        new.busy = true;
        let refused: std::pin::Pin<Box<dyn std::future::Future<Output = (Option<String>, DateTime<Utc>)>>> =
            match (chosen, window) {
                (Some(programme), _) => {
                    let start = programme.start;
                    let planned = self.plan_programme(row.clone(), programme.start, programme.end, programme.title);
                    Box::pin(async move { (planned.await.0, start) })
                }
                (_, Some((from, to, title))) => {
                    let planned = self.plan_window(row.clone(), from, to, title);
                    Box::pin(async move { (planned.await, from) })
                }
                _ => return,
            };
        cx.spawn(async move |this, cx| {
            let (refused, start) = refused.await;
            let _ = this.update(cx, |app, cx| {
                match refused {
                    Some(refused) => {
                        if let Some(new) = app.new_dialog() {
                            new.busy = false;
                            new.problem = Some(refused);
                        }
                    }
                    None => {
                        if let Some(page) = app.rec.page.as_mut() {
                            page.dialog = None;
                        }
                    }
                }
                app.after_plans_changed(Some(row), Some(start), cx);
            });
        })
        .detach();
    }

    fn new_title_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let Some(new) = self.new_dialog() else { return };
        match new.title.key(event) {
            Typed::Escape => {
                window.focus(&self.tv.focus);
            }
            Typed::Enter => {
                cx.stop_propagation();
                self.plan_new_recording(cx);
                return;
            }
            Typed::Passed => return,
            _ => {}
        }
        cx.stop_propagation();
        cx.notify();
    }

    // --- deleting recordings ---

    fn ask_delete_recording(&mut self, plan: RecordingPlan, has_file: bool, cx: &mut Context<Self>) {
        if let Some(page) = self.rec.page.as_mut() {
            page.dialog = Some(Dialog::Delete { plan, has_file });
            cx.notify();
        }
    }

    /// Deletes a finished recording and its file; if the file is already gone the row is just removed. A file that
    /// cannot be deleted keeps its row so it can still be found.
    fn delete_recording(&mut self, cx: &mut Context<Self>) {
        let Some(page) = self.rec.page.as_mut() else { return };
        let Some(Dialog::Delete { plan, has_file }) = page.dialog.take() else { return };
        let Some(plans) = self.rec.plans.clone() else { return };
        cx.spawn(async move |this, cx| {
            let (id, path) = (plan.id, plan.file_path.clone());
            let removed = tv::blocking(move || if has_file { std::fs::remove_file(&path) } else { Ok(()) }).await;
            let deleted = match removed {
                Some(Ok(())) => plans.run(move |p| p.delete(id)).await.is_some(),
                Some(Err(e)) => {
                    log::warn!("recording {id} could not be deleted: {e}");
                    false
                }
                None => false,
            };
            let _ = this.update(cx, |app, cx| {
                if deleted {
                    log::info!("recording {id} deleted{}", if has_file { format!(" with {}", plan.file_path) } else { String::new() });
                    app.notify_user(t("Recording deleted").into(), Severity::Informational, false, cx);
                } else {
                    app.notify_user(t("The file could not be deleted.").into(), Severity::Error, false, cx);
                }
                app.after_plans_changed(None, None, cx);
            });
        })
        .detach();
    }

    // --- drawing ---

    pub(in crate::app) fn recordings_page(
        &mut self,
        palette: &Palette,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        self.rec.page.as_ref()?;
        let weak = cx.entity().downgrade();
        let bare = window.is_fullscreen() || self.shape.bare();
        let header = div()
            .flex_none()
            .h(px(ui::TOOLBAR_H))
            .flex()
            .items_center()
            .gap(px(12.))
            .child(
                ui::back_button("recordings-back", palette)
                    .on_click(move |_, _, cx| {
                        let _ = weak.update(cx, |app, cx| app.set_recordings_page_visible(false, cx));
                    }),
            )
            .child(ui::page_title(t("Recordings"), None, palette))
            .child(div().flex_1())
            .child(
                ui::button("recordings-new", t("New recording..."), ButtonKind::Primary, Some("plus"), palette)
                    .on_click(cx.listener(|app, _: &ClickEvent, window, cx| app.new_recording(window, cx))),
            );

        let now_card = self.now_card(palette, cx);
        let page = self.rec.page.as_ref()?;
        let offset = rows::offset_of(self.tv.settings.clock_offset_minutes);
        let mut planned = ui::panel(palette).overflow_hidden().flex().flex_col();
        if page.loaded && page.planned.is_empty() {
            planned = planned.child(ui::empty_state("calendar", t("No recordings planned"), palette));
        }
        for (index, plan) in page.planned.iter().enumerate() {
            planned = planned.child(self.plan_row(index, plan, None, false, offset, palette, cx));
        }
        let mut finished = ui::panel(palette).overflow_hidden().flex().flex_col();
        if page.loaded && page.finished.is_empty() {
            finished = finished.child(ui::empty_state("film", t("Nothing recorded yet"), palette));
        }
        for (index, (plan, bytes)) in page.finished.iter().enumerate() {
            finished = finished.child(self.plan_row(index, plan, Some(*bytes), true, offset, palette, cx));
        }
        let count = |n: usize| page.loaded.then(|| n.to_string());
        let body = div()
            .w_full()
            .max_w(px(980.))
            .flex()
            .flex_col()
            .gap(px(10.))
            .child(now_card)
            .child(ui::section_rule(t("Planned"), count(page.planned.len()), palette).mt(px(16.)))
            .child(planned)
            .child(ui::section_rule(t("Finished"), count(page.finished.len()), palette).mt(px(16.)))
            .child(finished);
        let scroll = page.scroll.clone();
        let dialog = self.recordings_dialog(palette, window, cx);
        Some(
            div()
                .id("recordings-page")
                .flex_1()
                .min_h_0()
                .flex()
                .flex_col()
                .relative()
                .px(px(GUTTER))
                .when(!bare, |s| s.pt(px(GUTTER / 2.)))
                .track_focus(&self.tv.focus)
                .on_key_down(cx.listener(Self::recordings_key))
                .child(header)
                .child(
                    ui::scroll_row(
                        div()
                            .id("recordings-scroll")
                            .flex_1()
                            .min_w_0()
                            .overflow_y_scroll()
                            .track_scroll(&scroll)
                            .pt(px(4.))
                            .pb(px(40.))
                            .flex()
                            .justify_center()
                            .child(body),
                        ui::scrollbar("recordings-scroll-bar", &scroll, palette),
                    )
                    .flex_1()
                    .mr(px(-ui::SCROLLBAR_W)),
                )
                .children(dialog)
                .into_any_element(),
        )
    }

    /// The top panel: the current recording with its clock, progress and size, or when idle, the next plan and its
    /// destination.
    fn now_card(&mut self, palette: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let offset = rows::offset_of(self.tv.settings.clock_offset_minutes);
        let utc_now = Utc::now();
        let Some(now) = self.recording_now() else {
            let page = self.rec.page.as_ref();
            let next = page.and_then(|p| p.planned.iter().find(|p| p.state == PlanState::Waiting));
            let next_text = match next {
                None => t("No recordings planned").to_owned(),
                Some(next) => {
                    let mut line = format!(
                        "{} {}  ·  {}",
                        day_of(next.start_utc, offset),
                        next.start_utc.with_timezone(&offset).format("%H:%M"),
                        next.channel_name
                    );
                    if !next.title.is_empty() {
                        line.push_str(&format!("  ·  {}", next.title));
                    }
                    line
                }
            };
            let folder = page.map(|p| p.folder.clone()).unwrap_or_default();
            let ring = div()
                .relative()
                .flex_none()
                .size(px(64.))
                .child(ui::signal_ring(None, 64., 3., palette.sky, palette.track_strong))
                .child(div().absolute().inset_0().flex().items_center().justify_center().text_color(palette.text_tertiary).child(icon("record-dot", 24.)));
            return ui::panel(palette)
                .p(px(20.))
                .flex()
                .items_center()
                .gap(px(20.))
                .child(ring)
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .gap(px(10.))
                        .child(div().flex().child(ui::chip(t("Idle"), palette)))
                        .child(stat(t("Next recording"), next_text, palette))
                        .child(stat(t("Folder"), folder, palette)),
                )
                .into_any_element();
        };
        let start = now.start.with_timezone(&offset);
        let time = match now.end {
            Some(end) => format!("{}–{}", start.format("%H:%M"), end.with_timezone(&offset).format("%H:%M")),
            None => start.format("%H:%M").to_string(),
        };
        let elapsed = (utc_now - now.start).num_seconds();
        let top = div()
            .flex()
            .items_center()
            .gap(px(8.))
            .child(if now.preparing { ui::icon_badge("loader", t("Preparing"), palette.focus) } else { ui::live_chip("REC", palette) })
            .child(div().flex_1())
            .child(ui::tabular(ui::chip(time, palette)));
        let titles = div()
            .flex_1()
            .min_w_0()
            .flex()
            .flex_col()
            .gap(px(3.))
            .child(
                div()
                    .text_size(px(22.))
                    .line_height(px(28.))
                    .font_weight(FontWeight::EXTRA_BOLD)
                    .child(if now.title.is_empty() { now.channel.clone() } else { now.title.clone() }),
            )
            .when(!now.title.is_empty(), |s| s.child(secondary(&now.channel, palette).text_size(px(13.))));
        let clock = (!now.preparing).then(|| {
            div()
                .flex_none()
                .flex()
                .flex_col()
                .items_end()
                .gap(px(4.))
                .child(ui::big_number(text::span(elapsed), 40., palette))
                .child(ui::section_heading(t("Elapsed"), palette))
        });
        let mut body = ui::panel(palette)
            .p(px(20.))
            .flex()
            .flex_col()
            .gap(px(14.))
            .border_color(palette.live.opacity(0.35))
            .shadow(glass::glow(palette.live.opacity(0.18), 22.))
            .child(top)
            .child(div().flex().items_end().gap(px(20.)).child(titles).children(clock));
        if !now.preparing {
            if let Some(end) = now.end.filter(|end| *end > now.start) {
                let length = (end - now.start).num_seconds().max(1) as f32;
                let share = (elapsed as f32 / length).clamp(0., 1.);
                body = body.child(
                    div()
                        .w_full()
                        .h(px(5.))
                        .rounded_full()
                        .bg(palette.track)
                        .child(
                            div()
                                .h_full()
                                .rounded_full()
                                .w(relative(share))
                                .bg(glass::live_fill(palette))
                                .shadow(glass::glow(palette.live.opacity(0.6), 8.)),
                        ),
                );
            }
            let mut stats = div().flex().flex_wrap().gap_x(px(32.)).gap_y(px(8.));
            if let Some(end) = now.end {
                stats = stats.child(stat(t("Remaining"), text::span((end - utc_now).num_seconds()), palette));
            }
            if now.file.as_ref().is_some_and(|f| !f.is_empty()) {
                stats = stats.child(stat(t("Size"), text::size(now.bytes, comma()), palette));
            }
            body = body.child(stats);
        }
        if let Some(file) = now.file.as_ref().filter(|f| !f.is_empty()) {
            body = body.child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .text_size(px(12.))
                    .text_color(palette.text_tertiary)
                    .child(icon("file", 12.))
                    .child(div().flex_1().min_w_0().truncate().child(file.clone())),
            );
        }
        let mut buttons = div().flex().items_center().gap(px(8.)).pt(px(14.)).border_t_1().border_color(glass::hairline(palette)).child(
            ui::button(
                "recordings-stop",
                if now.preparing { t("Cancel") } else { t("Stop recording") },
                ButtonKind::Danger,
                Some("stop"),
                palette,
            )
            .on_click(cx.listener(|app, _: &ClickEvent, _, cx| app.stop_recording_from_desk(cx))),
        );
        if let Some(file) = now.file.filter(|f| !f.is_empty()) {
            buttons = buttons.child(
                ui::button("recordings-reveal-now", t("Show in folder"), ButtonKind::Secondary, Some("folder"), palette)
                    .on_click(cx.listener(move |app, _: &ClickEvent, _, _| app.reveal_recording_file(file.clone()))),
            );
        }
        body.child(buttons).into_any_element()
    }

    #[allow(clippy::too_many_arguments)]
    fn plan_row(
        &self,
        index: usize,
        plan: &RecordingPlan,
        bytes: Option<Option<u64>>,
        finished: bool,
        offset: FixedOffset,
        palette: &Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let start = plan.start_utc.with_timezone(&offset);
        let end = plan.end_utc.with_timezone(&offset);
        let file_bytes = bytes.flatten();
        let words = |text: &'static str| t(text).to_owned();
        let running = !finished && plan.state == PlanState::Running;
        // Day and times as their own block, in tabular figures aligned down the list.
        let when = div()
            .w(px(124.))
            .flex_none()
            .px(px(10.))
            .py(px(6.))
            .rounded(px(ui::RADIUS_ROW))
            .bg(palette.well)
            .border_1()
            .border_color(if running { palette.live.opacity(0.5) } else { glass::hairline(palette) })
            .flex()
            .flex_col()
            .gap(px(1.))
            .child(div().truncate().text_size(px(10.5)).font_weight(FontWeight::BOLD).text_color(palette.text_tertiary).child(crate::i18n::upper(&day_of(plan.start_utc, offset))))
            .child(
                ui::tabular(div())
                    .text_size(px(14.))
                    .font_weight(FontWeight::EXTRA_BOLD)
                    .child(format!("{}–{}", start.format("%H:%M"), end.format("%H:%M"))),
            );
        let info = div()
            .flex_1()
            .min_w_0()
            .flex()
            .flex_col()
            .gap(px(2.))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_size(px(13.5))
                            .font_weight(FontWeight::BOLD)
                            .child(if plan.title.is_empty() { plan.channel_name.clone() } else { plan.title.clone() }),
                    )
                    .when(running, |s| s.child(ui::live_chip("REC", palette))),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .text_size(px(12.))
                    .text_color(palette.text_secondary)
                    .child(ui::tabular(div()).flex_none().font_weight(FontWeight::BOLD).text_color(palette.text_tertiary).child(format!("{:03}", plan.channel_number)))
                    .child(div().truncate().child(plan.channel_name.clone())),
            )
            .child(ui::tabular(secondary(&text::state_line(plan, file_bytes, &words, comma()), palette)).text_color(palette.text_tertiary));
        let action = |id: (&'static str, usize), name: &'static str, tooltip: &str| {
            ui::bar_button(id, name, 15., false, palette).size(px(32.)).tooltip(ui::tip(tooltip.to_owned(), *palette))
        };
        let mut actions = div().flex_none().flex().items_center().gap(px(2.));
        if !finished && plan.state == PlanState::Waiting {
            let chosen = plan.clone();
            actions = actions.child(
                action(("recordings-remove", index), "x", t("Remove plan"))
                    .on_click(cx.listener(move |app, _: &ClickEvent, _, cx| app.remove_plan(chosen.clone(), cx))),
            );
        } else if finished {
            if file_bytes.is_some() {
                let (open, reveal) = (plan.file_path.clone(), plan.file_path.clone());
                let (channel, title) = (plan.channel_name.clone(), plan.title.clone());
                actions = actions
                    .child(
                        action(("recordings-open", index), "play", t("Open"))
                            .on_click(cx.listener(move |app, _: &ClickEvent, _, cx| app.open_recording_file(open.clone(), channel.clone(), title.clone(), cx))),
                    )
                    .child(
                        action(("recordings-reveal", index), "folder", t("Show in folder"))
                            .on_click(cx.listener(move |app, _: &ClickEvent, _, _| app.reveal_recording_file(reveal.clone()))),
                    );
            }
            let chosen = plan.clone();
            let has_file = file_bytes.is_some();
            actions = actions.child(ui::vertical_rule(18., palette).mx(px(4.))).child(
                action(("recordings-delete", index), "trash", t("Delete")).on_click(
                    cx.listener(move |app, _: &ClickEvent, _, cx| app.ask_delete_recording(chosen.clone(), has_file, cx)),
                ),
            );
        }
        let hover = palette.caption_hover;
        div()
            .id((if finished { "recordings-finished-row" } else { "recordings-planned-row" }, index))
            .relative()
            .px(px(14.))
            .py(px(10.))
            .when(index > 0, |s| s.border_t_1().border_color(glass::hairline(palette)))
            .when(running, |s| s.bg(palette.live.opacity(0.06)))
            .hover(move |s| s.bg(hover))
            .flex()
            .items_center()
            .gap(px(16.))
            .child(when)
            .child(info)
            .child(actions)
            .into_any_element()
    }

    fn recordings_dialog(&mut self, palette: &Palette, window: &mut Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        enum Kind {
            NoChannels,
            Delete(String, bool),
            New(bool),
        }
        let kind = match self.rec.page.as_ref()?.dialog.as_ref()? {
            Dialog::NoChannels => Kind::NoChannels,
            Dialog::Delete { plan, has_file } => Kind::Delete(
                if plan.title.is_empty() { plan.channel_name.clone() } else { plan.title.clone() },
                *has_file,
            ),
            Dialog::New(new) => Kind::New(new.busy),
        };
        let (title, body, primary): (String, AnyElement, Option<(&str, bool, ButtonKind)>) = match kind {
            Kind::NoChannels => (
                t("New recording").into(),
                div()
                    .text_size(px(14.))
                    .text_color(palette.text_secondary)
                    .child(t("There are no satellite channels to record yet."))
                    .into_any_element(),
                None,
            ),
            Kind::Delete(name, has_file) => (
                f("Delete {0}?", &[&name]),
                div()
                    .text_size(px(14.))
                    .text_color(palette.text_secondary)
                    .children(has_file.then(|| t("The file is deleted from the disk too.")))
                    .into_any_element(),
                Some((t("Delete"), true, ButtonKind::Danger)),
            ),
            Kind::New(busy) => (
                t("New recording").into(),
                self.new_recording_body(palette, window, cx),
                Some((t("Plan"), !busy, ButtonKind::Primary)),
            ),
        };
        let mut buttons = div().flex().justify_end().gap(px(8.)).mt(px(4.));
        buttons = buttons.child(
            ui::button(
                "recordings-dialog-close",
                if primary.is_some() { t("Cancel") } else { t("Close") },
                ButtonKind::Ghost,
                None,
                palette,
            )
            .min_w(px(96.))
            .on_click(cx.listener(|app, _: &ClickEvent, window, cx| app.close_recordings_dialog(window, cx))),
        );
        if let Some((label, enabled, kind)) = primary {
            buttons = buttons.child(
                ui::button("recordings-dialog-primary", label, kind, None, palette)
                    .min_w(px(110.))
                    .when(!enabled, |s| s.opacity(ui::DISABLED).cursor_default())
                    .when(enabled, |s| {
                        s.on_click(cx.listener(|app, _: &ClickEvent, _, cx| {
                            match app.rec.page.as_ref().and_then(|p| p.dialog.as_ref()) {
                                Some(Dialog::Delete { .. }) => app.delete_recording(cx),
                                Some(Dialog::New(_)) => app.plan_new_recording(cx),
                                _ => {}
                            }
                        }))
                    }),
            );
        }
        let card = ui::modal_frame("recordings-dialog", 560., None, palette)
            .gap(px(14.))
            .child(div().text_size(px(18.)).font_weight(FontWeight::BOLD).child(title))
            .child(body)
            .child(buttons);
        Some(ui::scrim("recordings-dialog-shade", palette).child(card).into_any_element())
    }

    fn new_recording_body(&mut self, palette: &Palette, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let offset = rows::offset_of(self.tv.settings.clock_offset_minutes);
        let today = Utc::now().with_timezone(&offset).date_naive();
        let Some(Some(Dialog::New(new))) = self.rec.page.as_ref().map(|p| p.dialog.as_ref()) else {
            return div().into_any_element();
        };
        let palette_copy = *palette;
        let weak = cx.entity().downgrade();

        // Channel picker from the list's satellite channels.
        let channels = new.channels.clone();
        let chosen = new.channel;
        let channel_list = uniform_list("recordings-channels", channels.len(), {
            let weak = weak.clone();
            move |range, _, _| {
                range
                    .filter_map(|index| {
                        let row = channels.get(index)?;
                        let weak = weak.clone();
                        Some(
                            choice_row(("recordings-channel", index), format!("{}  {}", row.number, row.name), index == chosen, &palette_copy)
                                .on_click(move |_, _, cx| {
                                    let _ = weak.update(cx, |app, cx| app.choose_new_channel(index, cx));
                                })
                                .into_any_element(),
                        )
                    })
                    .collect()
            }
        })
        .track_scroll(new.channel_scroll.clone())
        .flex_1()
        .min_w_0()
        .p(px(4.));
        let channel_list = ui::scroll_row(channel_list, ui::list_scrollbar("recordings-channels-bar", &new.channel_scroll, palette)).h(px(150.));
        let programme_scroll = new.programme_scroll.clone();
        let body_scroll = new.body_scroll.clone();

        let kind = ui::segmented(palette)
            .child(
                ui::segment("recordings-kind-guide", Some("calendar"), Some(t("From the guide").into()), new.from_guide, palette)
                    .on_click(cx.listener(|app, _: &ClickEvent, _, cx| {
                        if let Some(new) = app.new_dialog() {
                            new.from_guide = true;
                            new.problem = None;
                        }
                        cx.notify();
                    })),
            )
            .child(
                ui::segment("recordings-kind-time", Some("clock"), Some(t("A time I choose").into()), !new.from_guide, palette)
                    .on_click(cx.listener(|app, _: &ClickEvent, _, cx| {
                        if let Some(new) = app.new_dialog() {
                            new.from_guide = false;
                            new.problem = None;
                        }
                        cx.notify();
                    })),
            );

        let mut body = ui::scroll_column("recordings-new-body", &body_scroll)
            .pr(px(6.))
            .gap(px(12.))
            .child(label(t("Channel"), palette))
            .child(list_frame(palette).child(channel_list))
            .child(div().flex().child(kind));

        if new.from_guide {
            if new.programmes_loaded && new.programmes.is_empty() {
                body = body.child(secondary(
                    t("The guide has nothing for this channel yet. Watch it for a while, or choose a time."),
                    palette,
                ));
            } else {
                let mut list = ui::scroll_column("recordings-programmes", &programme_scroll).p(px(4.));
                for (index, programme) in new.programmes.iter().enumerate() {
                    let line = format!(
                        "{}  {}-{}   {}",
                        day_of(programme.start, offset),
                        programme.start.with_timezone(&offset).format("%H:%M"),
                        programme.end.with_timezone(&offset).format("%H:%M"),
                        programme.title
                    );
                    list = list.child(
                        choice_row(("recordings-programme", index), line, new.programme == Some(index), palette).on_click(
                            cx.listener(move |app, _: &ClickEvent, _, cx| {
                                if let Some(new) = app.new_dialog() {
                                    new.programme = Some(index);
                                    new.problem = None;
                                }
                                cx.notify();
                            }),
                        ),
                    );
                }
                body = body.child(
                    list_frame(palette).child(ui::scroll_row(list, ui::scrollbar("recordings-programmes-bar", &programme_scroll, palette)).h(px(280.))),
                );
            }
        } else {
            let date_text = format!("{}  {}", day_name(new.day, today), new.day.format("%d.%m.%Y"));
            body = body
                .child(stepper_line("recordings-date", t("Date"), date_text, palette, cx, |new, step| {
                    new.day = new.day + TimeDelta::days(step);
                }))
                .child(stepper_line("recordings-start", t("Starts at"), new.start.format("%H:%M").to_string(), palette, cx, |new, step| {
                    new.start = text::step_time(new.start, step * 5);
                }))
                .child(stepper_line("recordings-end", t("Ends at"), new.end.format("%H:%M").to_string(), palette, cx, |new, step| {
                    new.end = text::step_time(new.end, step * 5);
                }))
                .child(label(t("Title (optional)"), palette))
                .child(
                    new.title
                        .view("", None, palette, window)
                        .id("recordings-title")
                        .on_key_down(cx.listener(Self::new_title_key))
                        .on_click(cx.listener(|app, _: &ClickEvent, window, _| {
                            if let Some(new) = app.new_dialog() {
                                window.focus(&new.title.focus);
                            }
                        })),
                )
                .child(secondary(
                    t("An end earlier than the start is the next day. Recorded exactly as given, with nothing added either side."),
                    palette,
                ));
        }
        if let Some(problem) = &new.problem {
            body = body.child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .text_size(px(13.))
                    .text_color(ui::critical(palette))
                    .child(icon("circle-alert", 14.))
                    .child(problem.clone()),
            );
        }
        ui::scroll_row(body, ui::scrollbar("recordings-new-bar", &body_scroll, palette)).max_h(px(560.)).into_any_element()
    }
}

/// A value under its small label, in tabular figures.
fn stat(name: &str, value: String, palette: &Palette) -> gpui::Div {
    div()
        .min_w_0()
        .flex()
        .flex_col()
        .gap(px(3.))
        .child(ui::section_heading(name, palette))
        .child(ui::tabular(div()).truncate().text_size(px(14.)).font_weight(FontWeight::SEMIBOLD).child(value))
}

/// The frame around a selection list.
fn list_frame(palette: &Palette) -> gpui::Div {
    div().rounded(px(ui::RADIUS_CONTROL)).bg(palette.well).border_1().border_color(glass::hairline(palette)).overflow_hidden()
}

fn label(text: &str, palette: &Palette) -> gpui::Div {
    ui::section_heading(text, palette)
}

fn secondary(text: &str, palette: &Palette) -> gpui::Div {
    div().text_size(px(12.)).text_color(palette.text_secondary).child(text.to_owned())
}

fn choice_row(id: impl Into<gpui::ElementId>, line: String, chosen: bool, palette: &Palette) -> gpui::Stateful<gpui::Div> {
    ui::list_row(id, chosen, palette)
        .h(px(30.))
        .px(px(10.))
        .text_size(px(13.))
        .child(ui::tabular(div()).truncate().child(line))
}

/// A stepper: a date by days, a time by five minutes.
fn stepper_line(
    id: &'static str,
    name: &str,
    value: String,
    palette: &Palette,
    cx: &mut Context<AlptraApp>,
    step: fn(&mut NewRecording, i64),
) -> AnyElement {
    let button = |suffix: &'static str, glyph: &'static str, by: i64, cx: &mut Context<AlptraApp>| {
        ui::round_button((id, if suffix == "less" { 0usize } else { 1 }), glyph, false, 30., 14., palette).on_click(cx.listener(
            move |app, _: &ClickEvent, _, cx| {
                if let Some(new) = app.new_dialog() {
                    step(new, by);
                    new.problem = None;
                }
                cx.notify();
            },
        ))
    };
    div()
        .flex()
        .items_center()
        .gap(px(8.))
        .child(div().w(px(120.)).flex_none().text_size(px(13.)).text_color(palette.text_secondary).child(name.to_owned()))
        .child(
            ui::pill_group(palette)
                .child(button("less", "chevron-left", -1, cx))
                .child(ui::tabular(div()).min_w(px(170.)).flex().justify_center().text_size(px(13.)).font_weight(FontWeight::SEMIBOLD).child(value))
                .child(button("more", "chevron-right", 1, cx)),
        )
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn days_are_named_in_the_guides_clock() {
        let _turn = crate::i18n::TURN.lock().unwrap_or_else(|e| e.into_inner());
        crate::i18n::set_language(crate::i18n::ENGLISH);
        let offset = FixedOffset::east_opt(0).unwrap();
        assert_eq!(day_of(Utc::now(), offset), "Today");
        assert_eq!(day_of(Utc::now() + TimeDelta::days(1), offset), "Tomorrow");
    }
}
