//! Recording: the current channel by hand (satellite from the receiver's mirror, internet from its own stream)
//! and planned recordings from the guide or recordings page, run while this app holds the receiver.
//! Manual recordings join the history when they end.

mod iptv;
mod page;
pub mod text;

use std::path::PathBuf;
use std::sync::mpsc;

use alptra_engine::catalog::recording_names;
use alptra_engine::catalog::recording_plans::{PlanState, RecordingPlan, RecordingPlans};
use alptra_engine::catalog::{Channel, EpgEntry, Transponder};
use alptra_engine::daemon::recorder::{StreamRecorder, StreamRecording};
use chrono::{DateTime, Duration as TimeDelta, Local, Utc};
use gpui::Context;

use super::rows::{self, Row};
use super::tv::{self, Severity};
use super::AlptraApp;
use crate::i18n::{f, t};

pub use page::Page;

type Job = Box<dyn FnOnce(&RecordingPlans) + Send>;

/// Recording plans on a dedicated thread: requests run in order and the UI never waits on the database.
#[derive(Clone)]
struct PlansDesk {
    jobs: mpsc::Sender<Job>,
}

impl PlansDesk {
    /// Opens the plans; the reply gives how many running plans were interrupted, or why there are none.
    fn open() -> (Self, futures::channel::oneshot::Receiver<Result<usize, String>>) {
        let (jobs, queue) = mpsc::channel::<Job>();
        let (said, answer) = futures::channel::oneshot::channel();
        let started = std::thread::Builder::new().name("recording-plans".into()).spawn(move || {
            let plans = match RecordingPlans::open(None) {
                Ok(plans) => plans,
                Err(e) => {
                    let _ = said.send(Err(e.to_string()));
                    return;
                }
            };
            // A plan still marked running was interrupted and becomes failed history.
            let _ = said.send(plans.fail_running().map_err(|e| e.to_string()));
            for job in queue {
                job(&plans);
            }
        });
        if let Err(e) = started {
            log::warn!("plans: thread not started: {e}");
        }
        (Self { jobs }, answer)
    }

    fn run<T: Send + 'static>(
        &self,
        job: impl FnOnce(&RecordingPlans) -> anyhow::Result<T> + Send + 'static,
    ) -> impl std::future::Future<Output = Option<T>> {
        let (tx, rx) = futures::channel::oneshot::channel();
        let _ = self.jobs.send(Box::new(move |plans| match job(plans) {
            Ok(value) => {
                let _ = tx.send(value);
            }
            Err(e) => log::warn!("plans: {e}"),
        }));
        async move { rx.await.ok() }
    }
}

#[derive(Default)]
pub struct Recordings {
    plans: Option<PlansDesk>,
    /// The plans store opened successfully.
    available: bool,
    recorder: Option<Box<dyn StreamRecording>>,
    /// A recorder is being started off the UI thread.
    starting: bool,
    /// The plan being started and its channel, while the channel opens.
    due: Option<(RecordingPlan, Row)>,
    running_plan: Option<RecordingPlan>,
    manual_start: Option<DateTime<Utc>>,
    manual_channel: Option<Row>,
    /// The next waiting plan, for the tray tooltip and on close.
    next_plan: Option<RecordingPlan>,
    loading_due: bool,
    /// The last tray state sent, so only changes are sent.
    tray_said: Option<(String, bool)>,
    page: Option<Page>,
}

/// The current or imminent recording, shown at the top of the page.
#[derive(Clone, Debug)]
pub struct RecordingNow {
    /// A plan is due and its channel is opening; nothing is written yet.
    pub preparing: bool,
    pub channel: String,
    pub title: String,
    pub start: DateTime<Utc>,
    /// A plan's end time; none for a manual recording.
    pub end: Option<DateTime<Utc>>,
    pub file: Option<String>,
    pub bytes: u64,
}

/// The catalog channel a recording is filed under: a satellite channel's own, or one built for an internet
/// channel in the catalog's format.
fn channel_of(row: &Row) -> Channel {
    row.satellite.clone().unwrap_or_else(|| Channel {
        number: row.number,
        position: -1,
        satellite_id: -1,
        service_id: 0,
        pmt_pid: 0,
        video_pid: 0,
        audio_pid: 0,
        teletext_pid: 0,
        ca_system_id: 0,
        ca_pid: 0,
        has_video: !row.is_radio(),
        has_audio: true,
        scrambled: false,
        favourite: row.favourite,
        categories: String::new(),
        name: row.name.clone(),
        transponder: Transponder { satellite_id: -1, position: -1, frequency_mhz: 0, symbol_rate_ksps: 0, polarisation: ' ' },
    })
}

/// A guide programme in the form the plans store it.
fn programme(start: DateTime<Utc>, end: DateTime<Utc>, title: &str, service_id: u16) -> EpgEntry {
    EpgEntry { service_id, start_utc: start, duration: end - start, title: title.to_owned(), description: String::new() }
}

/// Whether the language uses a decimal comma (all but English).
fn comma() -> bool {
    crate::i18n::language() != crate::i18n::ENGLISH
}

impl AlptraApp {
    /// Opens the plans and starts the one-second tick that runs them.
    pub(super) fn start_recordings(&mut self, cx: &mut Context<Self>) {
        let (desk, answer) = PlansDesk::open();
        self.rec.plans = Some(desk);
        cx.spawn(async move |this, cx| {
            let opened = answer.await.unwrap_or_else(|_| Err("the plans thread ended".into()));
            let ok = match opened {
                Ok(cut) => {
                    if cut > 0 {
                        log::info!("plans: {cut} left running marked failed");
                    }
                    true
                }
                Err(e) => {
                    log::warn!("plans unavailable: {e}");
                    false
                }
            };
            let _ = this.update(cx, |app, _| {
                app.rec.available = ok;
                if !ok {
                    app.rec.plans = None;
                }
            });
            loop {
                cx.background_executor().timer(std::time::Duration::from_secs(1)).await;
                if this.update(cx, |app, cx| app.recording_tick(cx)).is_err() {
                    return;
                }
            }
        })
        .detach();
    }

    /// A planned recording is about to start and the receiver is being prepared.
    pub(super) fn recording_due(&self) -> bool {
        self.rec.due.is_some()
    }

    /// A recording is running, manual or planned.
    pub(super) fn recording_running(&self) -> bool {
        self.rec.recorder.as_ref().is_some_and(|r| r.is_recording()) || self.rec.running_plan.is_some()
    }

    /// The channel being recorded, by a plan or by hand.
    pub(super) fn recording_channel_name(&self) -> Option<String> {
        self.rec.running_plan.as_ref().map(|p| p.channel_name.clone()).or_else(|| self.rec.manual_channel.as_ref().map(|r| r.name.clone()))
    }

    /// The plan being prepared, else the next one waiting.
    pub(super) fn next_or_due_plan(&self) -> Option<&RecordingPlan> {
        self.rec.due.as_ref().map(|(plan, _)| plan).or(self.rec.next_plan.as_ref())
    }

    /// The status bar indicator: shown from when a recording starts until it ends.
    pub(super) fn recording_lamp(&self) -> Option<String> {
        if let Some(recorder) = &self.rec.recorder {
            if recorder.bytes() == 0 {
                return Some(t("starting").to_owned());
            }
            return Some(format!(
                "{}  ·  {} MB",
                f("recording {0}", &[&text::lamp_clock(recorder.elapsed())]),
                text::megabytes(recorder.bytes(), comma())
            ));
        }
        self.rec.starting.then(|| t("starting").to_owned())
    }

    /// The record button's icon and tooltip, following the indicator.
    pub(super) fn record_button_state(&self) -> (&'static str, &'static str, bool) {
        if self.recording_lamp().is_some() {
            ("stop", t("Stop recording (R)"), true)
        } else {
            ("record-dot", t("Record (R)"), false)
        }
    }

    pub(super) fn recording_now(&self) -> Option<RecordingNow> {
        let file = |r: &dyn StreamRecording| r.path().map(|p| p.display().to_string());
        if let (Some(plan), Some(recorder)) = (&self.rec.running_plan, &self.rec.recorder) {
            return Some(RecordingNow {
                preparing: false,
                channel: plan.channel_name.clone(),
                title: plan.title.clone(),
                start: plan.start_utc,
                end: Some(plan.end_utc),
                file: file(recorder.as_ref()),
                bytes: recorder.bytes(),
            });
        }
        if let Some(recorder) = self.rec.recorder.as_ref().filter(|r| r.is_recording()) {
            return Some(RecordingNow {
                preparing: false,
                channel: self.rec.manual_channel.as_ref().map(|r| r.name.clone()).unwrap_or_default(),
                title: t("Live recording").to_owned(),
                start: self.rec.manual_start.unwrap_or_else(Utc::now),
                end: None,
                file: file(recorder.as_ref()),
                bytes: recorder.bytes(),
            });
        }
        self.rec.due.as_ref().map(|(due, _)| RecordingNow {
            preparing: true,
            channel: due.channel_name.clone(),
            title: due.title.clone(),
            start: due.start_utc,
            end: Some(due.end_utc),
            file: None,
            bytes: 0,
        })
    }

    /// The receiver's stream is what is on screen.
    fn satellite_feed(&self) -> bool {
        self.tv.current.is_some() && !self.tv.current_is_iptv() && self.tv.daemon.as_ref().is_some_and(|d| d.is_running())
    }

    fn mirror_port(&self) -> Option<u16> {
        self.tv.daemon.as_ref().map(|d| d.options().mirror_udp_port())
    }

    /// An internet recording reads the live stream, so it is kept when the window closes.
    pub(super) fn recording_holds_live(&self) -> bool {
        self.rec.recorder.is_some() && self.rec.running_plan.is_none() && self.rec.manual_channel.as_ref().is_some_and(|row| {
            self.tv.current.as_ref().is_some_and(|c| c.key == row.key) && self.tv.current_is_iptv()
        })
    }

    /// Runs every second: a recording that ended by itself, the plans, the tray icon and the page.
    fn recording_tick(&mut self, cx: &mut Context<Self>) {
        let ended = self.rec.recorder.as_ref().is_some_and(|r| !r.is_recording()) && self.rec.running_plan.is_none();
        if ended {
            // An internet stream ended by itself; what was written is kept.
            if let Some(recorder) = self.rec.recorder.take() {
                self.finish_manual_recording(recorder, true, cx);
            }
        }
        self.plan_tick(cx);
        self.update_recording_flag();
        self.reload_recordings_page(cx);
        if self.recording_lamp().is_some() || self.timeshift_on() || self.rec.page.is_some() {
            cx.notify();
        }
    }

    /// Whether closing keeps the app running: a recording is running, due or planned.
    fn update_recording_flag(&mut self) {
        self.recording = self.recording_running() || self.rec.due.is_some() || self.rec.next_plan.is_some();
        self.update_tray();
    }

    /// The tray tooltip's recording text, if any.
    pub(super) fn recording_tip(&self) -> Option<String> {
        if self.rec.recorder.as_ref().is_some_and(|r| r.is_recording()) {
            let name = self
                .rec
                .running_plan
                .as_ref()
                .map(|p| p.channel_name.clone())
                .or_else(|| self.rec.manual_channel.as_ref().map(|r| r.name.clone()))
                .unwrap_or_default();
            return Some(f("Alptra TV — recording: {0}", &[&name]));
        }
        if let Some((due, _)) = &self.rec.due {
            return Some(f("Alptra TV — preparing: {0}", &[&due.channel_name]));
        }
        let offset = rows::offset_of(self.tv.settings.clock_offset_minutes);
        match &self.rec.next_plan {
            Some(next) if self.in_background => Some(f(
                "Alptra TV — in the background; next {0}",
                &[&next.start_utc.with_timezone(&offset).format("%H:%M")],
            )),
            _ => None,
        }
    }

    /// Updates the tray tooltip and whether its menu can stop a recording, when either changed.
    pub(super) fn tray_changed(&mut self, tip: String) -> Option<(String, bool)> {
        let now = (tip, self.recording_running());
        if self.rec.tray_said.as_ref() == Some(&now) {
            return None;
        }
        self.rec.tray_said = Some(now.clone());
        Some(now)
    }

    // --- manual recording ---

    /// R / record button: records the current channel, or stops the running recording.
    pub(super) fn toggle_recording(&mut self, cx: &mut Context<Self>) {
        if self.rec.starting {
            return;
        }
        // A planned recording stops with the same key and ends as done.
        if self.rec.running_plan.is_some() {
            self.finish_plan(true, cx);
            return;
        }
        if self.rec.recorder.as_ref().is_some_and(|r| r.is_recording()) {
            // Taken first so the tick does not see it end and finish it twice.
            if let Some(recorder) = self.rec.recorder.take() {
                self.finish_manual_recording(recorder, false, cx);
            }
            return;
        }
        let Some(row) = self.tv.current.clone() else {
            self.notify_user(t("Nothing to record yet.").into(), Severity::Informational, false, cx);
            return;
        };
        if self.tv.current_is_iptv() {
            self.start_iptv_recording(row, cx);
            return;
        }
        let Some(port) = self.mirror_port().filter(|_| self.satellite_feed()) else {
            self.notify_user(t("Nothing to record yet.").into(), Severity::Informational, false, cx);
            return;
        };
        self.start_manual_recording(row, cx, move |path| {
            let mut recorder = StreamRecorder::new(port);
            match path {
                Some(path) => recorder.start_at(&path, false)?,
                None => return Err(anyhow::anyhow!("no path")),
            }
            Ok(Box::new(recorder) as Box<dyn StreamRecording>)
        });
    }

    /// Records an internet channel like a satellite one: same naming, folder, indicator and history.
    fn start_iptv_recording(&mut self, row: Row, cx: &mut Context<Self>) {
        if self.tv.opening || !self.tv.playing() {
            self.notify_user(t("Nothing to record yet.").into(), Severity::Informational, false, cx);
            return;
        }
        let live = self.tv.live.clone().filter(|l| l.is_alive());
        if let Some((live, edge)) = live.and_then(|l| l.find_edge(0.0).map(|e| (l, e))) {
            log::info!("iptv recording: {} as a stream copy", row.name);
            self.start_manual_recording(row, cx, move |path| {
                let path = path.ok_or_else(|| anyhow::anyhow!("no path"))?;
                Ok(Box::new(iptv::LiveStreamRecorder::start(&live, edge.keyframe, &path)?) as Box<dyn StreamRecording>)
            });
            return;
        }
        // Other URL-opened streams (HLS etc.) are written by the player.
        let Some(recorder) = self.tv.player.as_ref().map(|p| p.player.recorder()) else {
            self.notify_user(t("Recording could not be started.").into(), Severity::Warning, false, cx);
            return;
        };
        log::info!("iptv recording: {} by the player", row.name);
        self.start_manual_recording(row, cx, move |path| {
            let path = path.ok_or_else(|| anyhow::anyhow!("no path"))?;
            Ok(Box::new(iptv::PlayerRecorder::start(&recorder, &path)) as Box<dyn StreamRecording>)
        });
    }

    /// Named and filed per the settings like a planned recording, titled with the current programme when the guide
    /// knows it. The recorder is created off the UI thread.
    fn start_manual_recording(
        &mut self,
        row: Row,
        cx: &mut Context<Self>,
        make: impl FnOnce(Option<PathBuf>) -> anyhow::Result<Box<dyn StreamRecording>> + Send + 'static,
    ) {
        self.rec.starting = true;
        cx.notify();
        let plans = self.rec.plans.clone().filter(|_| self.rec.available);
        let source = self.tv.source;
        let channel = row.clone();
        cx.spawn(async move |this, cx| {
            let now = Utc::now();
            let looked = channel.clone();
            let on_air = tv::blocking(move || {
                let programmes = rows::schedule_of(&looked, source, now - alptra_engine::catalog::reader::LONGEST_PROGRAMME);
                text::on_air_title(programmes.iter().map(|p| (p.start, p.end, p.title.as_str())), now)
            })
            .await
            .unwrap_or_default();
            let local = Local::now().naive_local();
            let (name, number) = (channel.name.clone(), channel.number);
            let path = match plans {
                Some(plans) => plans
                    .run(move |p| Ok(recording_names::unique(&p.path_for(&name, number, &on_air, local))))
                    .await,
                None => Some(StreamRecorder::default_directory().join(format!(
                    "{} {}.ts",
                    alptra_engine::daemon::recorder::sanitise(&channel.name),
                    local.format("%Y-%m-%d %H-%M-%S")
                ))),
            };
            let made = tv::blocking(move || make(path)).await;
            let _ = this.update(cx, |app, cx| {
                app.rec.starting = false;
                match made {
                    Some(Ok(recorder)) => {
                        log::info!(
                            "recording {} to {}",
                            channel.name,
                            recorder.path().map(|p| p.display().to_string()).unwrap_or_default()
                        );
                        app.rec.recorder = Some(recorder);
                        app.rec.manual_start = Some(Utc::now());
                        app.rec.manual_channel = Some(channel);
                    }
                    Some(Err(e)) => {
                        log::warn!("recording failed: {e:#}");
                        app.notify_user(t("Recording could not be started.").into(), Severity::Error, false, cx);
                    }
                    None => {}
                }
                app.update_recording_flag();
                cx.notify();
            });
        })
        .detach();
    }

    /// Finishes a manual recording, stopped or ended by its stream: closes the file, adds it to history, notifies.
    fn finish_manual_recording(&mut self, mut recorder: Box<dyn StreamRecording>, ended: bool, cx: &mut Context<Self>) {
        let channel = self.rec.manual_channel.take();
        let start = self.rec.manual_start.take().unwrap_or_else(Utc::now);
        let plans = self.rec.plans.clone().filter(|_| self.rec.available);
        cx.notify();
        cx.spawn(async move |this, cx| {
            let path = tv::blocking(move || recorder.stop()).await.flatten();
            let Some(path) = path else { return };
            let file = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            let _ = this.update(cx, |app, cx| {
                if ended {
                    app.notify_user(
                        f("The stream ended, so the recording did too. Saved {0}", &[&file]),
                        Severity::Warning,
                        false,
                        cx,
                    );
                } else {
                    app.notify_user(f("Saved {0}", &[&file]), Severity::Informational, false, cx);
                }
            });
            // Joins the history when it ends.
            let (Some(plans), Some(channel)) = (plans, channel) else { return };
            let channel = channel_of(&channel);
            let title = t("Live recording").to_owned();
            let path = path.display().to_string();
            plans.run(move |p| p.add_history(&channel, start, Utc::now(), &title, PlanState::Done, &path)).await;
            let _ = this.update(cx, |app, cx| app.after_plans_changed(None, None, cx));
        })
        .detach();
    }

    /// Stops the running recording as the button would: a plan as done, a manual one into the history.
    pub(super) fn stop_any_recording(&mut self, cx: &mut Context<Self>) {
        if self.rec.running_plan.is_some() {
            self.finish_plan(true, cx);
        } else if self.rec.recorder.as_ref().is_some_and(|r| r.is_recording()) {
            self.toggle_recording(cx);
        }
    }

    /// Stop from the tray icon or the page: cancels a plan being prepared, or stops a running recording.
    pub(super) fn stop_recording_from_desk(&mut self, cx: &mut Context<Self>) {
        let preparing = self.rec.due.as_ref().map(|(due, _)| due.clone());
        if let Some(due) = preparing.filter(|_| self.rec.running_plan.is_none() && !self.recording_running()) {
            self.cancel_plan_id(due, cx);
            return;
        }
        self.stop_any_recording(cx);
    }

    /// One tuner, one stream: a recording holds the channel until stopped.
    pub(super) fn recording_blocks(&mut self, row: &Row, source: &str, cx: &mut Context<Self>) -> bool {
        if source == "recording" || !self.rec.recorder.as_ref().is_some_and(|r| r.is_recording()) {
            return false;
        }
        if self.tv.current.as_ref().is_some_and(|c| c.key == row.key) {
            return false;
        }
        self.notify_user(
            t("This recording has started; press R while watching to stop it").into(),
            Severity::Warning,
            false,
            cx,
        );
        true
    }

    // --- planned recordings ---

    /// A plan is picked up 30 seconds before its padded start so the receiver is ready; the channel opens and the
    /// stream is written from the start once the picture is up, until the padded end. A plan whose window closed
    /// while the tuner was busy is marked failed and reported.
    fn plan_tick(&mut self, cx: &mut Context<Self>) {
        let Some(plans) = self.rec.plans.clone().filter(|_| self.rec.available) else { return };
        let now = Utc::now();
        if let Some(running) = &self.rec.running_plan {
            if now >= running.end_utc {
                self.finish_plan(true, cx);
            } else if !self.rec.recorder.as_ref().is_some_and(|r| r.is_recording()) && !self.rec.starting {
                self.finish_plan(false, cx);
            }
            return;
        }
        if self.rec.starting {
            return;
        }
        // A manual recording holds the only tuner; a plan waits behind it and is missed if its window
        // closes meanwhile.
        if self.rec.recorder.as_ref().is_some_and(|r| r.is_recording()) {
            self.load_next_plan(plans, now, cx);
            return;
        }
        if let Some((due, row)) = self.rec.due.clone() {
            if now >= due.end_utc {
                self.miss_plan(due, cx);
                return;
            }
            if now < due.start_utc {
                return;
            }
            let on_channel = self.tv.current.as_ref().is_some_and(|c| c.key == row.key) && self.satellite_feed();
            if !on_channel && !self.tv.opening {
                self.open_channel(row, "recording", cx);
            } else if on_channel
                && (!self.tv.opening || self.in_background || now >= due.start_utc + TimeDelta::seconds(20))
            {
                // Ready once the picture is up; a channel that never shows one is taken after a grace period,
                // and in the background there is no picture to wait for.
                self.start_plan(due, cx);
            }
            return;
        }
        if self.rec.loading_due {
            return;
        }
        self.rec.loading_due = true;
        let soon = now + TimeDelta::seconds(30);
        cx.spawn(async move |this, cx| {
            let found = plans.run(move |p| Ok((p.load_due(soon)?, next_waiting(p, now)?))).await;
            let _ = this.update(cx, |app, cx| {
                app.rec.loading_due = false;
                if let Some((due, next)) = found {
                    app.rec.next_plan = next;
                    if let Some(due) = due {
                        app.plan_due(due, cx);
                    }
                }
            });
        })
        .detach();
    }

    /// Reloads the next waiting plan while a manual recording runs.
    fn load_next_plan(&mut self, plans: PlansDesk, now: DateTime<Utc>, cx: &mut Context<Self>) {
        if self.rec.loading_due {
            return;
        }
        self.rec.loading_due = true;
        cx.spawn(async move |this, cx| {
            let next = plans.run(move |p| next_waiting(p, now)).await;
            let _ = this.update(cx, |app, _| {
                app.rec.loading_due = false;
                if let Some(next) = next {
                    app.rec.next_plan = next;
                }
            });
        })
        .detach();
    }

    fn plan_due(&mut self, next: RecordingPlan, cx: &mut Context<Self>) {
        if self.rec.due.is_some() || self.rec.running_plan.is_some() || self.rec.recorder.is_some() || self.rec.starting {
            return;
        }
        if next.end_utc <= Utc::now() {
            self.miss_plan(next, cx);
            return;
        }
        let row = self
            .tv
            .lists
            .satellite
            .iter()
            .find(|r| r.satellite.as_ref().is_some_and(|c| c.service_id == next.service_id && c.satellite_id == next.satellite_id))
            .cloned();
        let Some(row) = row else {
            self.write_plan_state(next.id, PlanState::Failed);
            log::info!("plan {}: channel {} not in the list", next.id, next.service_id);
            self.notify_user(t("The channel for this recording is not in the list.").into(), Severity::Error, false, cx);
            self.after_plans_changed(None, None, cx);
            return;
        };
        log::info!(
            "plan {} due: {} \"{}\" {}-{} UTC",
            next.id,
            next.channel_name,
            next.title,
            next.start_utc.format("%H:%M"),
            next.end_utc.format("%H:%M")
        );
        self.notify_user(t("Opening the channel for a planned recording...").into(), Severity::Informational, false, cx);
        let on_it = self.tv.current.as_ref().is_some_and(|c| c.key == row.key) && self.satellite_feed();
        self.rec.due = Some((next, row.clone()));
        if !on_it {
            self.open_channel(row, "recording", cx);
        }
    }

    fn write_plan_state(&self, id: i64, state: PlanState) {
        if let Some(plans) = &self.rec.plans {
            let _ = plans.run(move |p| p.set_state(id, state));
        }
    }

    fn miss_plan(&mut self, plan: RecordingPlan, cx: &mut Context<Self>) {
        self.write_plan_state(plan.id, PlanState::Failed);
        if self.rec.due.as_ref().is_some_and(|(due, _)| due.id == plan.id) {
            self.rec.due = None;
        }
        log::info!("plan {} missed", plan.id);
        self.notify_user(t("Recording missed: the receiver was on another one.").into(), Severity::Warning, false, cx);
        self.after_plans_changed(None, None, cx);
    }

    fn start_plan(&mut self, plan: RecordingPlan, cx: &mut Context<Self>) {
        self.rec.due = None;
        let (Some(plans), Some(port)) = (self.rec.plans.clone(), self.mirror_port()) else { return };
        self.rec.starting = true;
        cx.spawn(async move |this, cx| {
            let local = Local::now().naive_local();
            let looked = plan.clone();
            let path = plans.run(move |p| Ok(p.file_path(&looked, local))).await;
            let made = match path {
                Some(path) => tv::blocking(move || -> anyhow::Result<Box<dyn StreamRecording>> {
                    let mut recorder = StreamRecorder::new(port);
                    recorder.start_at(&path, true)?;
                    Ok(Box::new(recorder))
                })
                .await
                .unwrap_or_else(|| Err(anyhow::anyhow!("the recorder was not started"))),
                None => Err(anyhow::anyhow!("no file for the plan")),
            };
            let id = plan.id;
            match &made {
                Ok(recorder) => {
                    let path = recorder.path().map(|p| p.display().to_string()).unwrap_or_default();
                    log::info!("plan {id} recording to {path}");
                    plans
                        .run(move |p| {
                            p.set_file(id, &path)?;
                            p.set_state(id, PlanState::Running)
                        })
                        .await;
                }
                Err(e) => {
                    log::warn!("plan {id} could not start: {e:#}");
                    plans.run(move |p| p.set_state(id, PlanState::Failed)).await;
                }
            }
            let _ = this.update(cx, |app, cx| {
                app.rec.starting = false;
                match made {
                    Ok(recorder) => {
                        app.rec.recorder = Some(recorder);
                        app.rec.running_plan = Some(plan);
                        app.notify_user(t("Recording started.").into(), Severity::Informational, false, cx);
                    }
                    Err(_) => app.notify_user(t("Recording failed.").into(), Severity::Error, false, cx),
                }
                app.update_recording_flag();
                app.after_plans_changed(None, None, cx);
            });
        })
        .detach();
    }

    fn finish_plan(&mut self, completed: bool, cx: &mut Context<Self>) {
        let Some(plan) = self.rec.running_plan.take() else { return };
        // Taken before waiting, or the tick would treat it as a manual recording that ended.
        let recorder = self.rec.recorder.take();
        let plans = self.rec.plans.clone();
        cx.notify();
        cx.spawn(async move |this, cx| {
            if let Some(mut recorder) = recorder {
                tv::blocking(move || recorder.stop()).await;
            }
            let id = plan.id;
            let state = if completed { PlanState::Done } else { PlanState::Failed };
            if let Some(plans) = plans {
                plans.run(move |p| p.set_state(id, state)).await;
            }
            log::info!("plan {id} {}", if completed { "done" } else { "failed" });
            let _ = this.update(cx, |app, cx| {
                if completed {
                    app.notify_user(t("Recording finished.").into(), Severity::Informational, false, cx);
                } else {
                    app.notify_user(t("Recording failed.").into(), Severity::Error, false, cx);
                }
                app.update_recording_flag();
                app.after_plans_changed(None, None, cx);
            });
        })
        .detach();
    }

    /// A plan or the history changed: refreshes the guide's marks and the page.
    fn after_plans_changed(&mut self, row: Option<Row>, start: Option<DateTime<Utc>>, cx: &mut Context<Self>) {
        self.refresh_guide_plans(row, start, cx);
        self.reload_recordings_page(cx);
        cx.notify();
    }

    // --- planning ---

    /// The guide's Record: plans a programme, padded per the settings.
    pub(super) fn schedule_programme(&mut self, row: Row, start: DateTime<Utc>, end: DateTime<Utc>, title: String, cx: &mut Context<Self>) {
        let planned = self.plan_programme(row.clone(), start, end, title);
        cx.spawn(async move |this, cx| {
            let (refused, pre, post) = planned.await;
            let _ = this.update(cx, |app, cx| {
                match refused {
                    Some(refused) => app.notify_user(refused, Severity::Warning, false, cx),
                    None => app.notify_user(
                        f("Recording planned (−{0} / +{1} minutes)", &[&pre, &post]),
                        Severity::Informational,
                        false,
                        cx,
                    ),
                }
                app.after_plans_changed(Some(row), Some(start), cx);
            });
        })
        .detach();
    }

    /// Plans a programme padded per the settings: None on success, else the reason; plus the padding.
    fn plan_programme(
        &self,
        row: Row,
        start: DateTime<Utc>,
        end: DateTime<Utc>,
        title: String,
    ) -> impl std::future::Future<Output = (Option<String>, i32, i32)> {
        let plans = self.rec.plans.clone().filter(|_| self.rec.available);
        async move {
            let Some(plans) = plans else { return (Some(t("Recording plan could not be created").into()), 0, 0) };
            let channel = channel_of(&row);
            let answer = plans
                .run(move |p| {
                    let (pre, post) = (p.pre_minutes(), p.post_minutes());
                    if end <= Utc::now() {
                        return Ok((Some(t("That programme is already over.").to_owned()), pre, post));
                    }
                    let padded = (start - TimeDelta::minutes(pre.into()), end + TimeDelta::minutes(post.into()));
                    let tried = p.conflict(padded.0, padded.1, channel.service_id, start).and_then(|clash| match clash {
                        Some(clash) => Ok(Some(f("Another recording already holds that time: {0}", &[&clash]))),
                        None => {
                            let id = p.schedule(&channel, &programme(start, end, &title, channel.service_id), pre, post)?;
                            log::info!(
                                "plan {id} added: {} \"{title}\" {} -{pre}/+{post} min",
                                channel.name,
                                start.format("%Y-%m-%d %H:%M:%SZ")
                            );
                            Ok(None)
                        }
                    });
                    Ok(match tried {
                        Ok(refused) => (refused, pre, post),
                        Err(e) => {
                            log::warn!("plan could not be added: {e:#}");
                            (Some(t("Recording plan could not be created").to_owned()), pre, post)
                        }
                    })
                })
                .await;
            answer.unwrap_or_else(|| (Some(t("Recording plan could not be created").into()), 0, 0))
        }
    }

    /// Plans a manual time window exactly as given: None on success, else the reason.
    fn plan_window(
        &self,
        row: Row,
        start: DateTime<Utc>,
        end: DateTime<Utc>,
        title: String,
    ) -> impl std::future::Future<Output = Option<String>> {
        let plans = self.rec.plans.clone().filter(|_| self.rec.available);
        async move {
            let Some(plans) = plans else { return Some(t("Recording plan could not be created").into()) };
            if end <= start {
                return Some(t("The end has to be after the start.").into());
            }
            if end <= Utc::now() {
                return Some(t("That time is already over.").into());
            }
            let channel = channel_of(&row);
            plans
                .run(move |p| {
                    let tried = p.conflict(start, end, channel.service_id, start).and_then(|clash| match clash {
                        Some(clash) => Ok(Some(f("Another recording already holds that time: {0}", &[&clash]))),
                        None => {
                            let id = p.schedule_window(&channel, start, end, &title)?;
                            log::info!("plan {id} added by hand: {} \"{title}\" {start} to {end}", channel.name);
                            Ok(None)
                        }
                    });
                    Ok(tried.unwrap_or_else(|e| {
                        log::warn!("plan could not be added: {e:#}");
                        Some(t("Recording plan could not be created").to_owned())
                    }))
                })
                .await
                .unwrap_or_else(|| Some(t("Recording plan could not be created").into()))
        }
    }

    /// The guide's Remove plan: cancels a programme's waiting plan.
    pub(super) fn cancel_programme_plan(&mut self, row: Row, start: DateTime<Utc>, cx: &mut Context<Self>) {
        let Some(plans) = self.rec.plans.clone().filter(|_| self.rec.available) else { return };
        let Some(service_id) = row.satellite.as_ref().map(|c| c.service_id) else { return };
        cx.spawn(async move |this, cx| {
            let cancelled = plans.run(move |p| p.cancel(service_id, start)).await.unwrap_or(false);
            let _ = this.update(cx, |app, cx| {
                if cancelled {
                    if app.rec.due.as_ref().is_some_and(|(due, _)| due.service_id == service_id && due.event_start_utc == start) {
                        app.rec.due = None;
                    }
                    log::info!("plan cancelled: {service_id} {start}");
                    app.notify_user(t("Recording plan cancelled").into(), Severity::Informational, false, cx);
                }
                app.after_plans_changed(Some(row), Some(start), cx);
            });
        })
        .detach();
    }

    fn cancel_plan_id(&mut self, plan: RecordingPlan, cx: &mut Context<Self>) {
        let Some(plans) = self.rec.plans.clone() else { return };
        cx.spawn(async move |this, cx| {
            let id = plan.id;
            let cancelled = plans.run(move |p| p.cancel_id(id)).await.unwrap_or(false);
            let _ = this.update(cx, |app, cx| {
                if cancelled {
                    if app.rec.due.as_ref().is_some_and(|(due, _)| due.id == id) {
                        app.rec.due = None;
                    }
                    log::info!("plan {id} cancelled");
                    app.notify_user(t("Recording plan cancelled").into(), Severity::Informational, false, cx);
                }
                app.update_recording_flag();
                app.after_plans_changed(None, Some(plan.event_start_utc), cx);
            });
        })
        .detach();
    }

    // --- app shutdown ---

    /// Shutdown job: closes the recording file and marks an interrupted plan failed.
    pub(super) fn recording_quit_job(&mut self) -> impl FnOnce() + Send + 'static {
        let recorder = self.rec.recorder.take();
        let cut = self.rec.running_plan.take().map(|p| p.id);
        self.rec.plans = None;
        move || {
            // A half-written recording is still kept; the file is closed before its stream goes away.
            if let Some(mut recorder) = recorder {
                recorder.stop();
            }
            if let Some(id) = cut {
                if let Err(e) = RecordingPlans::open(None).and_then(|p| p.set_state(id, PlanState::Failed)) {
                    log::warn!("plan {id} could not be marked failed: {e}");
                }
            }
        }
    }
}

/// The first waiting plan whose window has not closed.
fn next_waiting(plans: &RecordingPlans, now: DateTime<Utc>) -> anyhow::Result<Option<RecordingPlan>> {
    Ok(plans.plans()?.into_iter().find(|p| p.state == PlanState::Waiting && p.end_utc > now))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_internet_channel_is_filed_as_the_native_list_would_hold_it() {
        let iptv = alptra_engine::iptv::IptvChannel { name: "News".into(), ..Default::default() };
        let row = Row::from_iptv(iptv, 7);
        let channel = channel_of(&row);
        assert_eq!((channel.number, channel.position, channel.satellite_id, channel.service_id), (7, -1, -1, 0));
        assert_eq!(channel.transponder.position, -1);
        assert_eq!(channel.name, row.name);
    }

    #[test]
    fn plans_run_in_order_on_their_thread() {
        let dir = std::env::temp_dir().join(format!("alptra-plans-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let database = dir.join("channels.db");
        let _ = std::fs::remove_file(&database);
        drop(rusqlite::Connection::open(&database).unwrap());
        let (jobs, queue) = mpsc::channel::<Job>();
        let opened = RecordingPlans::open(Some(&database)).unwrap();
        let worker = std::thread::spawn(move || {
            for job in queue {
                job(&opened);
            }
        });
        let desk = PlansDesk { jobs };
        let start = Utc::now() + TimeDelta::hours(1);
        let row = Row::from_iptv(alptra_engine::iptv::IptvChannel { name: "A".into(), ..Default::default() }, 1);
        let channel = channel_of(&row);
        let added = desk.run(move |p| p.schedule_window(&channel, start, start + TimeDelta::hours(1), "T"));
        let listed = desk.run(|p| p.plans());
        let (id, plans) = futures::executor::block_on(async { (added.await, listed.await) });
        assert_eq!(plans.unwrap().iter().map(|p| p.id).collect::<Vec<_>>(), vec![id.unwrap()]);
        drop(desk);
        worker.join().unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }
}
