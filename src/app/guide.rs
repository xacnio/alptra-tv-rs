//! The programme guide: a grid of channels against the hours of a day, with a side panel for the picked
//! programme. Rows are loaded off the UI thread as they come into view.

use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use alptra_engine::catalog::recording_plans::{PlanState, RecordingPlans};
use alptra_engine::catalog::reader::LONGEST_PROGRAMME;
use alptra_engine::catalog::{ChannelCatalog, EpgEntry};
use alptra_engine::iptv::store::IptvStore;
use alptra_engine::iptv::{catchup, google_translate, IptvChannel};
use chrono::{DateTime, Datelike, FixedOffset, NaiveDate, TimeDelta, TimeZone, Utc};
use gpui::{
    div, prelude::*, px, surface, uniform_list, AnyElement, ClickEvent, Context, FontWeight, KeyDownEvent, ObjectFit,
    ScrollHandle, ScrollStrategy, ScrollWheelEvent, SharedTexture, UniformListScrollHandle, Window,
};

use super::chrome::GUTTER;
use super::keys::Shortcut;
use super::manager::Field;
use super::rows::{self, ListSource, Lists, Row};
use super::tv::{self, Severity};
use super::ui::{self, icon, ButtonKind};
use super::{glass, AlptraApp};
use crate::i18n::{self, f, t};
use crate::theme::Palette;

/// The grid's scale: four pixels a minute, two hours in a little under a thousand.
const PX_PER_MIN: f32 = 4.;
const DAY_W: f32 = 24. * 60. * PX_PER_MIN;
/// The days the grid offers, today first.
const DAYS: usize = 7;
const ROW_H: f32 = 58.;
const RULER_H: f32 = 34.;
const CHANNEL_COL: f32 = 232.;
const CHANNEL_COL_NARROW: f32 = 176.;
const DETAIL_W: f32 = 340.;
/// Below this width the programme's panel lies over the grid instead of beside it.
const DOCK_FROM: f32 = 1080.;
const SLOT_H: f32 = 190.;
/// Channels read in one go, and the rows read ahead of those in view.
const BATCH: usize = 6;
const AHEAD: usize = 4;

static OPENED: AtomicU64 = AtomicU64::new(0);

/// One programme as the page shows it, already in local time; a day heading rides on the first of each day.
#[derive(Clone, Debug, PartialEq)]
pub struct GuideEntry {
    pub day: String,
    pub time: String,
    pub length: String,
    pub title: String,
    pub description: String,
    pub on_air: bool,
    pub progress: f32,
    pub start: DateTime<Utc>,
    pub end: DateTime<Utc>,
    pub scheduled: bool,
    pub when: String,
}

/// Of the programmes covering the moment, the one that started last: a provider that moved its schedule lists
/// both, and the later one is on air.
pub fn on_air(schedule: &[EpgEntry], now: DateTime<Utc>) -> Option<usize> {
    let mut found: Option<usize> = None;
    for (index, entry) in schedule.iter().enumerate() {
        if entry.covers(now) && found.is_none_or(|at| entry.start_utc >= schedule[at].start_utc) {
            found = Some(index);
        }
    }
    found
}

/// The page's entries; `scheduled` holds programme starts, in Unix seconds, with a recording planned.
pub fn build(
    entries: &[EpgEntry],
    offset: FixedOffset,
    now: DateTime<Utc>,
    scheduled: Option<&HashSet<i64>>,
) -> Vec<GuideEntry> {
    let current = on_air(entries, now);
    let today = now.with_timezone(&offset).date_naive();
    let mut previous: Option<NaiveDate> = None;
    let mut list = Vec::with_capacity(entries.len());
    for (index, entry) in entries.iter().enumerate() {
        let start = entry.start_utc.with_timezone(&offset);
        let end = entry.end_utc().with_timezone(&offset);
        let day = start.date_naive();
        let on_air = current == Some(index);
        let seconds = entry.duration.num_seconds();
        let progress = if on_air && seconds > 0 {
            ((now - entry.start_utc).num_seconds() as f32 / seconds as f32).clamp(0., 1.)
        } else {
            0.
        };
        list.push(GuideEntry {
            day: if previous == Some(day) { String::new() } else { day_name(day, today) },
            time: format!("{}–{}", start.format("%H:%M"), end.format("%H:%M")),
            length: length_text(entry.duration),
            title: entry.title.clone(),
            description: entry.description.clone(),
            on_air,
            progress,
            start: entry.start_utc,
            end: entry.end_utc(),
            scheduled: scheduled.is_some_and(|s| s.contains(&entry.start_utc.timestamp())),
            when: day_name(day, today),
        });
        previous = Some(day);
    }
    list
}

/// Today, Tomorrow, Yesterday, or the weekday with the date in the interface's language.
pub fn day_name(day: NaiveDate, today: NaiveDate) -> String {
    if day == today {
        return t("Today").into();
    }
    if Some(day) == today.succ_opt() {
        return t("Tomorrow").into();
    }
    if Some(day) == today.pred_opt() {
        return t("Yesterday").into();
    }
    let (days, months) = calendar_names(i18n::language());
    let weekday = days[day.weekday().num_days_from_monday() as usize];
    format!("{weekday} {} {}", day.day(), months[day.month0() as usize])
}

/// A day as its chip says it: Today, Tomorrow, else the weekday and the day of the month.
fn day_chip_name(day: NaiveDate, today: NaiveDate) -> String {
    if day == today || Some(day) == today.succ_opt() {
        return day_name(day, today);
    }
    let (days, _) = calendar_names(i18n::language());
    format!("{} {}", days[day.weekday().num_days_from_monday() as usize], day.day())
}

fn calendar_names(language: i32) -> (&'static [&'static str; 7], &'static [&'static str; 12]) {
    const EN_DAYS: [&str; 7] = ["Monday", "Tuesday", "Wednesday", "Thursday", "Friday", "Saturday", "Sunday"];
    const EN_MONTHS: [&str; 12] = [
        "January", "February", "March", "April", "May", "June", "July", "August", "September", "October",
        "November", "December",
    ];
    const TR_DAYS: [&str; 7] = ["Pazartesi", "Salı", "Çarşamba", "Perşembe", "Cuma", "Cumartesi", "Pazar"];
    const TR_MONTHS: [&str; 12] =
        ["Ocak", "Şubat", "Mart", "Nisan", "Mayıs", "Haziran", "Temmuz", "Ağustos", "Eylül", "Ekim", "Kasım", "Aralık"];
    const DE_DAYS: [&str; 7] = ["Montag", "Dienstag", "Mittwoch", "Donnerstag", "Freitag", "Samstag", "Sonntag"];
    const DE_MONTHS: [&str; 12] = [
        "Januar", "Februar", "März", "April", "Mai", "Juni", "Juli", "August", "September", "Oktober", "November",
        "Dezember",
    ];
    match language {
        i18n::ENGLISH => (&EN_DAYS, &EN_MONTHS),
        i18n::GERMAN => (&DE_DAYS, &DE_MONTHS),
        _ => (&TR_DAYS, &TR_MONTHS),
    }
}

pub fn length_text(duration: TimeDelta) -> String {
    let minutes = duration.num_minutes();
    if minutes >= 60 {
        f("{0} h {1:00} min", &[&(minutes / 60), &format!("{:02}", minutes % 60)])
    } else {
        let rounded = (duration.num_seconds() as f64 / 60.).round() as i64;
        f("{0} min", &[&rounded.max(1)])
    }
}

/// How long an archive reaches back, as the time shift writes it.
pub fn clock_text(time: TimeDelta) -> String {
    let seconds = time.num_seconds().max(0);
    if seconds >= 3600 {
        format!("{}:{:02}:{:02}", seconds / 3600, seconds / 60 % 60, seconds % 60)
    } else {
        format!("{}:{:02}", seconds / 60, seconds % 60)
    }
}

/// Midnight in the guide's clock `day` days after today's, in UTC.
fn day_start(offset: FixedOffset, now: DateTime<Utc>, day: usize) -> DateTime<Utc> {
    let date = now.with_timezone(&offset).date_naive() + TimeDelta::days(day as i64);
    let midnight = date.and_hms_opt(0, 0, 0).unwrap_or_default();
    offset.from_local_datetime(&midnight).single().map_or(now, |at| at.with_timezone(&Utc))
}

/// Where `at` lies along the grid, in pixels from `origin`.
fn x_of(at: DateTime<Utc>, origin: DateTime<Utc>) -> f32 {
    (at - origin).num_seconds() as f32 / 60. * PX_PER_MIN
}

/// The scroll that puts the present half an hour in from the grid's left edge.
fn now_scroll(offset: FixedOffset) -> f32 {
    let now = Utc::now();
    (x_of(now, day_start(offset, now, 0)) - 30. * PX_PER_MIN).max(0.)
}

/// What a channel's programmes are read from: the dish's guide, else, in a list showing both or while it is
/// watched from it, its internet source's.
#[derive(Clone)]
struct GuideSource {
    service_id: Option<u16>,
    internet: Option<IptvChannel>,
    backup: Option<IptvChannel>,
}

impl GuideSource {
    fn of(row: &Row, combined: bool, watched_over_internet: bool) -> Self {
        Self {
            service_id: row.satellite.as_ref().map(|c| c.service_id),
            internet: row.iptv.clone(),
            backup: row.backup.clone().filter(|_| combined || watched_over_internet),
        }
    }

    fn read(&self, from: DateTime<Utc>) -> Vec<EpgEntry> {
        let mut channel = self.internet.clone();
        if let Some(service_id) = self.service_id {
            let satellite = ChannelCatalog::open(None).and_then(|c| c.schedule(service_id, from)).unwrap_or_else(|e| {
                log::warn!("guide: schedule unreadable: {e}");
                Vec::new()
            });
            if !satellite.is_empty() || self.backup.is_none() {
                return satellite;
            }
            channel = self.backup.clone();
        }
        let Some(channel) = channel.filter(|c| !c.epg_key.is_empty()) else { return Vec::new() };
        match IptvStore::open(None).and_then(|s| s.schedule(channel.source_id, &channel.epg_key, from)) {
            Ok(programmes) => programmes
                .into_iter()
                .map(|p| EpgEntry {
                    service_id: 0,
                    start_utc: p.start_utc,
                    duration: p.end_utc - p.start_utc,
                    title: p.title,
                    description: p.description,
                })
                .collect(),
            Err(e) => {
                log::warn!("guide: iptv schedule failed: {e}");
                Vec::new()
            }
        }
    }
}

/// The plans of a satellite channel, read without touching any; none for an internet channel.
fn plans_of(service_id: Option<u16>) -> Option<HashSet<i64>> {
    let service_id = service_id?;
    match RecordingPlans::open(None).and_then(|plans| plans.scheduled_events(service_id)) {
        Ok(events) => Some(events),
        Err(e) => {
            log::warn!("guide: plans unreadable: {e}");
            None
        }
    }
}

/// The programmes of a few channels over the days the grid offers. Runs off the window's thread.
fn read_schedules(jobs: Vec<(String, GuideSource)>, offset: FixedOffset) -> Vec<(String, Vec<GuideEntry>)> {
    let now = Utc::now();
    let from = day_start(offset, now, 0) - LONGEST_PROGRAMME;
    let until = day_start(offset, now, DAYS);
    jobs.into_iter()
        .map(|(key, source)| {
            let entries: Vec<EpgEntry> = source.read(from).into_iter().filter(|e| e.start_utc < until).collect();
            let plans = if source.internet.is_some() { None } else { plans_of(source.service_id) };
            (key, build(&entries, offset, now, plans.as_ref()))
        })
        .collect()
}

/// A programme opened in full, and what it can lead to.
#[derive(Clone)]
struct Programme {
    row: Row,
    entry: GuideEntry,
    plan: Option<PlanState>,
}

pub struct Guide {
    id: u64,
    /// The highlighted channel: the keyboard's row.
    channel: Option<Row>,
    /// The day shown, 0 for today.
    day: usize,
    /// How far into the day the grid is scrolled, in pixels.
    scroll_x: f32,
    /// The width of the hours in view, as last drawn.
    view_w: f32,
    /// The channels read so far, by key.
    schedules: Rc<HashMap<String, Rc<Vec<GuideEntry>>>>,
    /// Shared with the rows' drawing instead of copied into it every frame.
    pending: Rc<HashSet<String>>,
    /// Bumped when the list is read again: what was being read for the old one is dropped.
    generation: u64,
    channels: UniformListScrollHandle,
    days_scroll: ScrollHandle,
    text_scroll: ScrollHandle,
    watching_now: String,
    watching_progress: Option<f32>,
    open: Option<Programme>,
    /// The open programme's text put into the interface language, asked for by its button.
    translation: Translation,
    /// Words the programmes picked out must hold, in their title or text.
    search: Field,
}

impl Guide {
    fn new(cx: &mut gpui::App) -> Self {
        let mut search = Field::new(cx);
        search.placeholder = "Search programmes";
        Self {
            id: OPENED.fetch_add(1, Ordering::Relaxed) + 1,
            channel: None,
            day: 0,
            scroll_x: 0.,
            view_w: 800.,
            schedules: Rc::new(HashMap::new()),
            pending: Rc::new(HashSet::new()),
            generation: 0,
            channels: UniformListScrollHandle::new(),
            days_scroll: ScrollHandle::new(),
            text_scroll: ScrollHandle::new(),
            watching_now: String::new(),
            watching_progress: None,
            open: None,
            translation: Translation::default(),
            search,
        }
    }

    fn max_scroll(&self) -> f32 {
        (DAY_W - self.view_w).max(0.)
    }
}

/// What every row of the grid is drawn against.
#[derive(Clone)]
struct Frame {
    view_start: DateTime<Utc>,
    /// How far into the day the grid is scrolled, in pixels.
    scroll_x: f32,
    view_w: f32,
    channel_col: f32,
    now: DateTime<Utc>,
    /// The programme open in the panel: its channel and start.
    open: Option<(String, DateTime<Utc>)>,
    words: Rc<Vec<String>>,
    palette: Palette,
}

/// The rows of the list shown, read through the shared lists.
struct SharedRows {
    lists: Rc<Lists>,
    source: ListSource,
}

impl std::ops::Deref for SharedRows {
    type Target = [Row];

    fn deref(&self) -> &[Row] {
        self.lists.rows(self.source)
    }
}

impl AlptraApp {
    pub(super) fn guide_open(&self) -> bool {
        self.guide.is_some()
    }

    pub(super) fn toggle_guide(&mut self, cx: &mut Context<Self>) {
        let open = !self.guide_open();
        self.set_guide_visible(open, cx);
    }

    pub(super) fn set_guide_visible(&mut self, visible: bool, cx: &mut Context<Self>) {
        if visible {
            self.close_manager(cx);
        }
        if visible == self.guide_open() {
            return;
        }
        if !visible {
            self.guide = None;
            log::info!("guide closed");
            if let Some(current) = self.tv.current.clone() {
                self.select_key(&current.key, true);
            }
            self.fit_window_shape(cx);
            cx.notify();
            return;
        }
        log::info!("guide opened");
        self.fit_window_shape(cx);
        self.close_menu(cx);
        self.set_recordings_page_visible(false, cx);
        let offset = rows::offset_of(self.tv.settings.clock_offset_minutes);
        let mut guide = Guide::new(cx);
        guide.scroll_x = now_scroll(offset);
        self.guide = Some(guide);
        let start = self.selected_row().or_else(|| self.tv.all().first().cloned());
        if let Some(row) = start {
            self.highlight_guide_channel(row, true);
        }
        self.update_guide_watching(cx);
        self.guide_tick(cx);
        cx.notify();
    }

    /// The page is drawn again every half minute, so the line of the present moves along.
    fn guide_tick(&mut self, cx: &mut Context<Self>) {
        let Some(id) = self.guide.as_ref().map(|g| g.id) else { return };
        tv::after(cx, Duration::from_secs(30), move |app, cx| {
            if app.guide.as_ref().is_some_and(|g| g.id == id) {
                cx.notify();
                app.guide_tick(cx);
            }
        });
    }

    /// Keeps an open guide on the list shown after it was read again; its programmes are read afresh.
    pub(super) fn refresh_open_guide(&mut self, cx: &mut Context<Self>) {
        let Some(guide) = self.guide.as_mut() else { return };
        guide.generation += 1;
        guide.schedules = Rc::new(HashMap::new());
        Rc::make_mut(&mut guide.pending).clear();
        let key = guide.channel.as_ref().map(|r| r.key.clone());
        let all = self.tv.all();
        let found = key
            .and_then(|k| all.iter().find(|r| r.key == k))
            .or_else(|| self.tv.current.as_ref().and_then(|c| all.iter().find(|r| r.key == c.key)))
            .or_else(|| all.first())
            .cloned();
        match found {
            Some(row) => self.highlight_guide_channel(row, true),
            None => {
                if let Some(guide) = self.guide.as_mut() {
                    guide.channel = None;
                }
            }
        }
        cx.notify();
    }

    /// The keyboard's row moves to `row`; with `reveal` it is scrolled into view.
    fn highlight_guide_channel(&mut self, row: Row, reveal: bool) {
        let index = self.tv.all().iter().position(|r| r.key == row.key).filter(|_| reveal);
        let Some(guide) = self.guide.as_mut() else { return };
        if let Some(index) = index {
            guide.channels.scroll_to_item(index, ScrollStrategy::Center);
        }
        guide.channel = Some(row);
    }

    /// Reads the programmes of the rows not read yet, a few channels at a time, off the window's thread. With
    /// `force` rows already read are read again, their old programmes shown meanwhile.
    fn load_guide_rows(&mut self, rows: Vec<Row>, force: bool, cx: &mut Context<Self>) {
        let combined = self.tv.source.combined();
        let offset = rows::offset_of(self.tv.settings.clock_offset_minutes);
        let watched = self.tv.current.as_ref().filter(|_| self.tv.use_backup).map(|c| c.key.clone());
        let Some(guide) = self.guide.as_mut() else { return };
        let wanted: Vec<Row> = rows
            .into_iter()
            .filter(|r| (force || !guide.schedules.contains_key(&r.key)) && Rc::make_mut(&mut guide.pending).insert(r.key.clone()))
            .collect();
        let generation = guide.generation;
        for chunk in wanted.chunks(BATCH) {
            let jobs: Vec<(String, GuideSource)> = chunk
                .iter()
                .map(|row| (row.key.clone(), GuideSource::of(row, combined, watched.as_deref() == Some(row.key.as_str()))))
                .collect();
            tv::work(
                cx,
                move || read_schedules(jobs, offset),
                move |app, found: Vec<(String, Vec<GuideEntry>)>, cx| {
                    let Some(guide) = app.guide.as_mut().filter(|g| g.generation == generation) else { return };
                    let schedules = Rc::make_mut(&mut guide.schedules);
                    let pending = Rc::make_mut(&mut guide.pending);
                    for (key, entries) in found {
                        pending.remove(&key);
                        schedules.insert(key, Rc::new(entries));
                    }
                    cx.notify();
                },
            );
        }
    }

    /// The card over the programme's panel: what is on screen, and how far through its programme.
    pub(super) fn update_guide_watching(&mut self, cx: &mut Context<Self>) {
        let Some(current) = self.tv.current.clone() else {
            if let Some(guide) = self.guide.as_mut() {
                guide.watching_now.clear();
                guide.watching_progress = None;
            }
            return;
        };
        let source = GuideSource::of(&current, self.tv.source.combined(), self.tv.use_backup);
        let offset = rows::offset_of(self.tv.settings.clock_offset_minutes);
        let key = current.key.clone();
        tv::work(
            cx,
            move || {
                let now = Utc::now();
                let entries = source.read(now - LONGEST_PROGRAMME);
                on_air(&entries, now).map(|at| {
                    let entry = &entries[at];
                    let seconds = entry.duration.num_seconds();
                    let progress = if seconds > 0 {
                        ((now - entry.start_utc).num_seconds() as f32 / seconds as f32).clamp(0., 1.)
                    } else {
                        0.
                    };
                    (format!("{}  {}", entry.local_range(offset), entry.title), progress)
                })
            },
            move |app, found, cx| {
                if app.tv.current.as_ref().is_none_or(|c| c.key != key) {
                    return;
                }
                if let Some(guide) = app.guide.as_mut() {
                    guide.watching_now = found.as_ref().map(|(text, _)| text.clone()).unwrap_or_default();
                    guide.watching_progress = found.map(|(_, progress)| progress);
                    cx.notify();
                }
            },
        );
    }

    fn watch_guide_channel(&mut self, cx: &mut Context<Self>) {
        let Some(row) = self.guide.as_ref().and_then(|g| g.channel.clone()) else { return };
        self.open_channel(row, "guide", cx);
        self.update_guide_watching(cx);
    }

    fn step_guide_channel(&mut self, delta: i32, cx: &mut Context<Self>) {
        let all = self.tv.all();
        if all.is_empty() {
            return;
        }
        let at = self
            .guide
            .as_ref()
            .and_then(|g| g.channel.as_ref())
            .and_then(|row| all.iter().position(|r| r.key == row.key));
        let index = at.map_or(0, |i| (i as i32 + delta).clamp(0, all.len() as i32 - 1) as usize);
        let row = all[index].clone();
        self.highlight_guide_channel(row, true);
        cx.notify();
    }

    // --- moving through the hours ---

    /// Moves the hours in view by `minutes`; at a day's end a further step goes on into the next day.
    fn shift_guide_time(&mut self, minutes: f32, cx: &mut Context<Self>) {
        let Some(guide) = self.guide.as_mut() else { return };
        let max = guide.max_scroll();
        let wanted = guide.scroll_x + minutes * PX_PER_MIN;
        if wanted < 0. && guide.scroll_x <= 0.5 && guide.day > 0 {
            guide.day -= 1;
            guide.scroll_x = max;
        } else if wanted > max && guide.scroll_x >= max - 0.5 && guide.day + 1 < DAYS {
            guide.day += 1;
            guide.scroll_x = 0.;
        } else {
            guide.scroll_x = wanted.clamp(0., max);
        }
        cx.notify();
    }

    /// A wheel turned sideways, or with Shift held, moves the hours.
    fn guide_wheel(&mut self, event: &ScrollWheelEvent, window: &mut Window, cx: &mut Context<Self>) {
        let delta = event.delta.pixel_delta(window.line_height());
        let dx = f32::from(delta.x);
        if dx == 0. {
            return;
        }
        let Some(guide) = self.guide.as_mut() else { return };
        guide.scroll_x = (guide.scroll_x - dx).clamp(0., guide.max_scroll());
        cx.notify();
    }

    fn guide_day(&mut self, day: usize, cx: &mut Context<Self>) {
        let offset = rows::offset_of(self.tv.settings.clock_offset_minutes);
        let Some(guide) = self.guide.as_mut() else { return };
        if day == 0 && guide.day != 0 {
            guide.scroll_x = now_scroll(offset).min(guide.max_scroll());
        }
        guide.day = day.min(DAYS - 1);
        cx.notify();
    }

    fn guide_now(&mut self, cx: &mut Context<Self>) {
        let offset = rows::offset_of(self.tv.settings.clock_offset_minutes);
        let Some(guide) = self.guide.as_mut() else { return };
        guide.day = 0;
        guide.scroll_x = now_scroll(offset).min(guide.max_scroll());
        cx.notify();
    }

    fn guide_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let keystroke = &event.keystroke;
        let action = self.tv.shortcuts.for_keystroke(keystroke);
        let open = self.guide.as_ref().is_some_and(|g| g.open.is_some());
        if open && (keystroke.key == "escape" || action == Some(Shortcut::Back)) {
            return self.close_programme(cx);
        }
        match keystroke.key.as_str() {
            "escape" => return self.set_guide_visible(false, cx),
            "up" | "down" if !keystroke.modifiers.control => {
                return self.step_guide_channel(if keystroke.key == "up" { -1 } else { 1 }, cx);
            }
            "left" | "right" if !keystroke.modifiers.control => {
                return self.shift_guide_time(if keystroke.key == "left" { -30. } else { 30. }, cx);
            }
            "enter" => return self.watch_guide_channel(cx),
            _ => {}
        }
        match action {
            Some(Shortcut::Back | Shortcut::Guide) => self.set_guide_visible(false, cx),
            Some(Shortcut::VolumeUp) => self.set_volume(self.tv.settings.volume + 1, cx),
            Some(Shortcut::VolumeDown) => self.set_volume(self.tv.settings.volume - 1, cx),
            Some(Shortcut::Mute) => self.toggle_mute(cx),
            Some(Shortcut::FullScreen) => self.toggle_fullscreen(window, cx),
            Some(Shortcut::ChannelManager) => self.open_manager(window, cx),
            _ => {}
        }
    }

    // --- a programme in full ---

    fn open_programme(&mut self, row: Row, entry: GuideEntry, cx: &mut Context<Self>) {
        let (key, start) = (row.key.clone(), entry.start);
        let guess = entry.scheduled.then_some(PlanState::Waiting);
        self.highlight_guide_channel(row.clone(), false);
        if let Some(guide) = self.guide.as_mut() {
            guide.translation = Translation::default();
            guide.open = Some(Programme { row: row.clone(), entry, plan: guess });
        }
        self.fetch_programme_plan(&row, key, start, cx);
        cx.notify();
    }

    /// Whether the open programme is planned, read again.
    fn fetch_programme_plan(&mut self, row: &Row, key: String, start: DateTime<Utc>, cx: &mut Context<Self>) {
        let service_id = row.satellite.as_ref().filter(|_| row.iptv.is_none()).map(|c| c.service_id);
        tv::work(
            cx,
            move || {
                let service_id = service_id?;
                RecordingPlans::open(None).and_then(|plans| plans.state_of(service_id, start)).unwrap_or_else(|e| {
                    log::warn!("plans: {e}");
                    None
                })
            },
            move |app, plan, cx| {
                let open = app.guide.as_mut().and_then(|g| g.open.as_mut());
                if let Some(open) = open.filter(|p| p.row.key == key && p.entry.start == start) {
                    open.plan = plan;
                    cx.notify();
                }
            },
        );
    }

    /// Toggles the programme's text between a machine translation into the interface language and the original.
    fn translate_programme(&mut self, cx: &mut Context<Self>) {
        let Some(guide) = self.guide.as_mut() else { return };
        let Some(original) = guide.open.as_ref().map(|p| p.entry.description.clone()) else { return };
        let translation = &mut guide.translation;
        if translation.busy {
            return;
        }
        if translation.original == original && translation.translated.is_some() {
            translation.showing = !translation.showing;
            cx.notify();
            return;
        }
        *translation = Translation { original: original.clone(), busy: true, ..Default::default() };
        cx.notify();
        let target = match i18n::language() {
            0 => "tr",
            2 => "de",
            _ => "en",
        };
        tv::work(
            cx,
            move || {
                let http = ureq::AgentBuilder::new().timeout(Duration::from_secs(8)).build();
                google_translate::translate(&http, &original, target, &std::sync::atomic::AtomicBool::new(false))
            },
            move |app, result, cx| {
                let Some(translation) = app.guide.as_mut().map(|g| &mut g.translation) else { return };
                if !translation.busy {
                    return;
                }
                translation.busy = false;
                match result {
                    // Shown even when it is the same: a text already in the reader's language is an answer too.
                    Ok(text) if !text.trim().is_empty() => {
                        translation.translated = Some(text);
                        translation.showing = true;
                    }
                    Ok(_) => translation.failed = Some("Translation unavailable"),
                    Err(e) => {
                        let throttled = e.is::<google_translate::TranslateThrottled>();
                        log::info!("epg translate failed: {e:#} (text {} chars)", translation.original.chars().count());
                        translation.failed = Some(if throttled {
                            "Too many translations at once -- try again shortly"
                        } else {
                            "Translation unavailable"
                        });
                    }
                }
                cx.notify();
            },
        );
    }

    fn close_programme(&mut self, cx: &mut Context<Self>) {
        if let Some(guide) = self.guide.as_mut() {
            guide.open = None;
            cx.notify();
        }
    }

    /// The internet channel a row is watched from: its own, or its source while it is watched from it.
    fn internet_of(&self, row: &Row) -> Option<IptvChannel> {
        row.iptv.clone().or_else(|| {
            let watched = self.tv.use_backup && self.tv.current.as_ref().is_some_and(|c| c.key == row.key);
            row.backup.clone().filter(|_| watched)
        })
    }

    fn in_archive(&self, row: &Row, entry: &GuideEntry) -> bool {
        let now = Utc::now();
        entry.end <= now
            && self
                .internet_of(row)
                .is_some_and(|channel| catchup::has(&channel) && entry.start >= now - catchup::window(&channel))
    }

    fn programme_primary(&mut self, programme: Programme, cx: &mut Context<Self>) {
        let Programme { row, entry, plan } = programme;
        if plan == Some(PlanState::Waiting) {
            self.cancel_programme_plan(row, entry.start, cx);
        } else {
            self.schedule_programme(row, entry.start, entry.end, entry.title, cx);
        }
    }

    /// The plans changed: the rows concerned are read again, and the open programme's plan with them.
    pub(super) fn refresh_guide_plans(&mut self, row: Option<Row>, _start: Option<DateTime<Utc>>, cx: &mut Context<Self>) {
        let Some(guide) = self.guide.as_ref() else { return };
        let rows: Vec<Row> = match &row {
            Some(row) => vec![row.clone()],
            None => self.tv.all().iter().filter(|r| guide.schedules.contains_key(&r.key)).cloned().collect(),
        };
        let open = guide.open.clone().filter(|p| row.as_ref().is_none_or(|r| r.key == p.row.key));
        self.load_guide_rows(rows, true, cx);
        if let Some(open) = open {
            let key = open.row.key.clone();
            self.fetch_programme_plan(&open.row, key, open.entry.start, cx);
        }
    }

    fn programme_secondary(&mut self, programme: Programme, cx: &mut Context<Self>) {
        let Programme { row, entry, .. } = programme;
        if !self.in_archive(&row, &entry) {
            self.open_channel(row, "guide", cx);
            self.update_guide_watching(cx);
            return;
        }
        let length = entry.end - entry.start;
        if self.tv.current.as_ref().is_some_and(|c| c.key == row.key) && self.tv.player.is_some() {
            self.play_programme_from_catchup(&row, entry.start, length, cx);
            return;
        }
        // The channel first, so everything about it is on screen, then the programme out of the archive.
        self.open_channel(row.clone(), "guide", cx);
        let generation = self.tv.generation();
        cx.spawn(async move |this, cx| {
            for _ in 0..200 {
                cx.background_executor().timer(Duration::from_millis(100)).await;
                let Ok((ready, overtaken)) =
                    this.update(cx, |app, _| (app.tv.picture_ready, app.tv.generation() != generation))
                else {
                    return;
                };
                if overtaken {
                    return;
                }
                if ready {
                    break;
                }
            }
            let _ = this.update(cx, |app, cx| {
                if app.tv.generation() == generation {
                    app.play_programme_from_catchup(&row, entry.start, length, cx);
                }
            });
        })
        .detach();
    }

    /// A programme played from its own beginning out of the provider's archive.
    fn play_programme_from_catchup(&mut self, row: &Row, start: DateTime<Utc>, length: TimeDelta, cx: &mut Context<Self>) {
        let Some(channel) = self.internet_of(row).filter(catchup::has) else { return };
        let window = catchup::window(&channel);
        if start < Utc::now() - window {
            self.notify_user(f("{0} keeps {1} of this channel.", &[&row.name, &clock_text(window)]), Severity::Informational, false, cx);
            return;
        }
        self.play_catchup(start, Some(length), cx);
    }

    // --- drawing ---

    /// The picture inside a page's slot: the player's surface, or black with the channel's name.
    pub(super) fn picture_slot(&mut self, height: f32, window: &mut Window) -> AnyElement {
        let surface_info = self.tv.player.as_ref().and_then(|p| p.player.surface());
        let has_picture = surface_info.is_some() && (self.tv.picture_ready || self.tv.paused || self.tv.still_frame);
        if has_picture && !self.tv.paused {
            window.request_animation_frame();
        }
        let mut slot = div()
            .w_full()
            .h(px(height))
            .flex_none()
            .rounded(px(ui::RADIUS_PANEL))
            .overflow_hidden()
            .bg(glass::picture_ground())
            .border_1()
            .border_color(glass::picture_edge())
            .shadow_md()
            .relative();
        match surface_info.filter(|_| has_picture) {
            Some(info) if super::copyright::on() => {
                slot = slot.child(self.blurred_picture(&info, ObjectFit::Contain, ui::RADIUS_PANEL - 1.));
            }
            Some(info) => {
                let texture = SharedTexture { handle: info.handle, id: info.id, width: info.width, height: info.height };
                slot = slot.child(surface(texture).size_full().object_fit(ObjectFit::Contain).rounded(px(ui::RADIUS_PANEL - 1.)));
            }
            None => {
                let text = self.tv.current.as_ref().map(|r| r.name.clone()).unwrap_or_default();
                slot = slot.child(
                    div()
                        .size_full()
                        .flex()
                        .flex_col()
                        .items_center()
                        .justify_center()
                        .gap(px(8.))
                        .text_size(px(13.))
                        .text_color(glass::ink(0.7))
                        .child(icon("tv", 22.).text_color(glass::ink(0.35)))
                        .child(text),
                );
            }
        }
        slot.into_any_element()
    }

    /// Keys typed into the guide's search; arrows and Enter still go to the grid.
    fn guide_search_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let Some(guide) = self.guide.as_mut() else { return };
        let changed = match event.keystroke.key.as_str() {
            "escape" => {
                cx.stop_propagation();
                if guide.search.text.is_empty() {
                    window.focus(&self.tv.focus);
                    false
                } else {
                    guide.search.text.clear();
                    guide.search.selected = false;
                    true
                }
            }
            "up" | "down" | "left" | "right" | "enter" | "tab" => false,
            _ => {
                let changed = guide.search.key(event, cx);
                if changed {
                    cx.stop_propagation();
                }
                changed
            }
        };
        if changed {
            cx.notify();
        }
    }

    pub(super) fn guide_page(&mut self, palette: &Palette, window: &mut Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        self.guide.as_ref()?;
        let bare = window.is_fullscreen() || self.shape.bare();
        let viewport = window.viewport_size();
        let width = f32::from(viewport.width);
        let docked = width >= DOCK_FROM;
        let channel_col = if width < 900. { CHANNEL_COL_NARROW } else { CHANNEL_COL };
        let detail_w = if docked { DETAIL_W + GUTTER } else { 0. };
        // The panel's edges take two pixels.
        let view_w = (width - 2. * GUTTER - detail_w - channel_col - 2.).max(120.);
        if let Some(guide) = self.guide.as_mut() {
            guide.view_w = view_w;
            guide.scroll_x = guide.scroll_x.clamp(0., guide.max_scroll());
        }
        let toolbar = self.guide_toolbar(palette, window, cx);
        let grid = self.guide_grid(channel_col, view_w, palette, cx);
        let mut body = div().flex_1().min_h_0().flex().gap(px(GUTTER)).relative().child(grid);
        if docked {
            let detail = self.guide_detail(true, palette, window, cx);
            body = body.child(detail);
        } else if self.guide.as_ref().is_some_and(|g| g.open.is_some()) {
            let detail = self.guide_detail(false, palette, window, cx);
            body = body.child(div().absolute().top_0().right_0().bottom_0().w(px(DETAIL_W.min(width - 2. * GUTTER))).child(detail));
        }
        let root = div()
            .id("guide-page")
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            .relative()
            .px(px(GUTTER))
            .pb(px(GUTTER))
            .when(!bare, |s| s.pt(px(GUTTER / 2.)))
            .track_focus(&self.tv.focus)
            .on_key_down(cx.listener(Self::guide_key))
            .child(toolbar)
            .child(body);
        Some(root.into_any_element())
    }

    /// The page's top bar: back, title, days, time stepping, search and recordings.
    fn guide_toolbar(&mut self, palette: &Palette, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let weak = cx.entity().downgrade();
        let offset = rows::offset_of(self.tv.settings.clock_offset_minutes);
        let Some(guide) = self.guide.as_ref() else { return div().into_any_element() };
        let today = Utc::now().with_timezone(&offset).date_naive();
        let days_scroll = guide.days_scroll.clone();
        let mut days = div().id("guide-days").size_full().flex().items_center().gap(px(4.)).overflow_x_scroll().track_scroll(&days_scroll);
        for day in 0..DAYS {
            let date = today + TimeDelta::days(day as i64);
            let weak = weak.clone();
            days = days.child(
                ui::tab_chip(("guide-day", day), (day == 0).then_some("calendar"), day_chip_name(date, today), guide.day == day, palette)
                    .on_click(move |_, _, cx| {
                        let _ = weak.update(cx, |app, cx| app.guide_day(day, cx));
                    }),
            );
        }
        let step = |id: &'static str, name: &'static str, tooltip: &str, minutes: f32| {
            let weak = weak.clone();
            ui::bar_button(id, name, 15., false, palette).size(px(30.)).tooltip(ui::tip(tooltip.to_owned(), *palette)).on_click(
                move |_, _, cx| {
                    let _ = weak.update(cx, |app, cx| app.shift_guide_time(minutes, cx));
                },
            )
        };
        let now_button = ui::button("guide-now", t("Now"), ButtonKind::Secondary, Some("clock"), palette).h(px(30.)).px(px(11.)).on_click({
            let weak = weak.clone();
            move |_, _, cx| {
                let _ = weak.update(cx, |app, cx| app.guide_now(cx));
            }
        });
        let focused = guide.search.focus.is_focused(window);
        let search_focus = guide.search.focus.clone();
        let has_text = !guide.search.text.is_empty();
        let search = ui::search_field("guide-search", &guide.search.text, t(guide.search.placeholder), focused, palette)
            .w(px(220.))
            .flex_none()
            .track_focus(&guide.search.focus)
            .on_click(move |_, window, _| window.focus(&search_focus))
            .on_key_down(cx.listener(Self::guide_search_key))
            .when(has_text, |s| {
                let weak = weak.clone();
                s.child(ui::icon_button("guide-search-clear", "x", 12., 22., 22., None, palette, move |_, _, cx| {
                    cx.stop_propagation();
                    let _ = weak.update(cx, |app, cx| {
                        if let Some(guide) = app.guide.as_mut() {
                            guide.search.text.clear();
                            guide.search.selected = false;
                        }
                        cx.notify();
                    });
                }))
            });
        div()
            .flex_none()
            .h(px(ui::TOOLBAR_H))
            .flex()
            .items_center()
            .gap(px(10.))
            .child(
                ui::back_button("guide-back", palette)
                    .on_click({
                        let weak = weak.clone();
                        move |_, _, cx| {
                            let _ = weak.update(cx, |app, cx| app.set_guide_visible(false, cx));
                        }
                    }),
            )
            .child(ui::page_title(t("Guide"), None, palette).mr(px(6.)))
            // The days scroll sideways when the window is narrow; their bar lies under them.
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .relative()
                    .child(days)
                    .child(ui::horizontal_scrollbar("guide-days-bar", &days_scroll, palette).absolute().left_0().right_0().bottom(px(2.))),
            )
            .child(ui::vertical_rule(20., palette))
            .child(step("guide-earlier", "chevron-left", t("Two hours earlier"), -120.))
            .child(now_button)
            .child(step("guide-later", "chevron-right", t("Two hours later"), 120.))
            .child(ui::vertical_rule(20., palette))
            .child(search)
            .child(
                ui::bar_button("guide-recordings", "record-dot", 15., false, palette)
                    .tooltip(ui::tip(t("Recordings"), *palette))
                    .on_click(move |_, _, cx| {
                        let _ = weak.update(cx, |app, cx| app.set_recordings_page_visible(true, cx));
                    }),
            )
            .into_any_element()
    }

    /// The grid: hours along the top, channels down the side, programmes between, and the current-time line.
    fn guide_grid(&mut self, channel_col: f32, view_w: f32, palette: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let offset = rows::offset_of(self.tv.settings.clock_offset_minutes);
        let now = Utc::now();
        // The lists are shared, not copied: the grid is drawn on every scroll.
        let rows = Rc::new(SharedRows { lists: self.tv.lists.clone(), source: self.tv.source });
        let current = self.tv.current.as_ref().map(|r| r.key.clone());
        let Some(guide) = self.guide.as_ref() else { return div().into_any_element() };
        let origin = day_start(offset, now, guide.day);
        let view_start = origin + TimeDelta::milliseconds((guide.scroll_x / PX_PER_MIN * 60_000.) as i64);
        let words: Vec<String> = guide.search.text.split_whitespace().map(str::to_lowercase).collect();
        let frame = Frame {
            view_start,
            scroll_x: guide.scroll_x,
            view_w,
            channel_col,
            now,
            open: guide.open.as_ref().map(|p| (p.row.key.clone(), p.entry.start)),
            words: Rc::new(words),
            palette: *palette,
        };
        let today = now.with_timezone(&offset).date_naive();
        let day_title = day_name(today + TimeDelta::days(guide.day as i64), today);
        let now_x = x_of(now, view_start);
        let now_in_view = (0. ..=view_w).contains(&now_x);

        // The ruler: a label each half hour, the hours brighter, and the present in red.
        let mut marks = div().relative().flex_1().h_full().overflow_hidden();
        let first = (guide.scroll_x / (30. * PX_PER_MIN)).floor() as i32;
        let last = ((guide.scroll_x + view_w) / (30. * PX_PER_MIN)).ceil() as i32;
        for slot in first..=last.min(48) {
            let x = slot as f32 * 30. * PX_PER_MIN - guide.scroll_x;
            let hour = slot % 2 == 0;
            let minutes = slot * 30;
            marks = marks
                .child(div().absolute().left(px(x)).bottom_0().w(px(1.)).h(px(if hour { 9. } else { 5. })).bg(glass::hairline(palette)))
                .when(slot < 48, |s| {
                    s.child(
                        ui::tabular(div())
                            .absolute()
                            .left(px(x + 6.))
                            .top(px(8.))
                            .text_size(px(11.5))
                            .font_weight(if hour { FontWeight::BOLD } else { FontWeight::MEDIUM })
                            .text_color(if hour { palette.text_secondary } else { palette.text_tertiary })
                            .child(format!("{:02}:{:02}", minutes / 60, minutes % 60)),
                    )
                });
        }
        if now_in_view && guide.day == 0 {
            marks = marks.child(
                ui::tabular(div())
                    .absolute()
                    .left(px(now_x - 22.))
                    .top(px(6.))
                    .w(px(44.))
                    .h(px(18.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(px(ui::RADIUS_BADGE))
                    .bg(palette.live)
                    .shadow(glass::glow(palette.live.opacity(0.6), 10.))
                    .text_size(px(10.5))
                    .font_weight(FontWeight::EXTRA_BOLD)
                    .text_color(palette.on_accent)
                    .child(now.with_timezone(&offset).format("%H:%M").to_string()),
            );
        }
        let ruler = div()
            .id("guide-ruler")
            .flex_none()
            .h(px(RULER_H))
            .flex()
            .border_b_1()
            .border_color(glass::hairline(palette))
            .on_scroll_wheel(cx.listener(Self::guide_wheel))
            .child(
                div()
                    .w(px(channel_col))
                    .flex_none()
                    .h_full()
                    .px(px(14.))
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .border_r_1()
                    .border_color(glass::hairline(palette))
                    .child(ui::section_heading(&day_title, palette).flex_1().min_w_0().truncate())
                    .child(
                        ui::tabular(div())
                            .flex_none()
                            .text_size(px(11.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(palette.text_tertiary)
                            .child(rows.len().to_string()),
                    ),
            )
            .child(marks);

        let body = if rows.is_empty() {
            div().flex_1().flex().items_center().justify_center().child(ui::empty_state("calendar", t("No channels"), palette)).into_any_element()
        } else {
            let schedules = guide.schedules.clone();
            let pending = guide.pending.clone();
            let chosen = guide.channel.as_ref().map(|r| r.key.clone());
            let weak = cx.entity().downgrade();
            let list_frame = frame.clone();
            let count = rows.len();
            let mut list = uniform_list("guide-rows", count, move |range, _, cx| {
                // The rows in view and a few round them are read if they have not been.
                let ahead = range.start.saturating_sub(AHEAD)..(range.end + AHEAD).min(rows.len());
                let missing: Vec<Row> = rows[ahead]
                    .iter()
                    .filter(|r| !schedules.contains_key(&r.key) && !pending.contains(&r.key))
                    .cloned()
                    .collect();
                if !missing.is_empty() {
                    let weak = weak.clone();
                    cx.defer(move |cx| {
                        let _ = weak.update(cx, |app, cx| app.load_guide_rows(missing, false, cx));
                    });
                }
                range
                    .filter_map(|index| {
                        let row = rows.get(index)?;
                        let url = row.iptv.as_ref().or(row.backup.as_ref()).map(|c| c.logo_url.as_str()).filter(|u| !u.is_empty());
                        let logo = weak.update(cx, |app, _| app.tv.logos.get(&row.key, &row.name, url)).ok().flatten();
                        let on = chosen.as_deref() == Some(row.key.as_str());
                        let playing = current.as_deref() == Some(row.key.as_str());
                        Some(grid_row(index, row, logo, schedules.get(&row.key), on, playing, &list_frame, &weak))
                    })
                    .collect()
            })
            .track_scroll(guide.channels.clone())
            .size_full();
            // Sideways turns of the wheel move the hours, not the rows.
            list.style().restrict_scroll_to_axis = Some(true);
            let line = (now_in_view && guide.day == 0).then(|| {
                div()
                    .absolute()
                    .top_0()
                    .bottom_0()
                    .left(px(channel_col + now_x - 1.))
                    .w(px(2.))
                    .bg(palette.live)
                    .shadow(glass::glow(palette.live.opacity(0.7), 8.))
            });
            div()
                .id("guide-grid-body")
                .flex_1()
                .min_h_0()
                .relative()
                .on_scroll_wheel(cx.listener(Self::guide_wheel))
                .child(list)
                .children(line)
                // Over the rows' right edge, so the hours keep the width of the hours above them.
                .child(ui::list_scrollbar("guide-rows-bar", &guide.channels, palette).absolute().top_0().bottom_0().right_0())
                .into_any_element()
        };
        ui::panel(palette)
            .flex_1()
            .min_w_0()
            .h_full()
            .overflow_hidden()
            .flex()
            .flex_col()
            .child(ruler)
            .child(body)
            .into_any_element()
    }

    /// The panel at the side: the picture, then the programme picked, or what is on screen.
    fn guide_detail(&mut self, docked: bool, palette: &Palette, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let slot = docked.then(|| self.picture_slot(SLOT_H, window));
        let content = match self.guide.as_ref().and_then(|g| g.open.clone()) {
            Some(programme) => self.programme_panel(programme, palette, cx),
            None => self.watching_panel(palette, cx),
        };
        let panel = if docked {
            ui::panel(palette)
        } else {
            div()
                .rounded(px(ui::RADIUS_PANEL))
                .bg(glass::sheet(palette))
                .border_1()
                .border_color(glass::edge_strong(palette))
                .shadow_xl()
        };
        div()
            .id("guide-detail")
            .w(px(DETAIL_W))
            .max_w_full()
            .flex_none()
            .h_full()
            .flex()
            .flex_col()
            .gap(px(GUTTER))
            .occlude()
            .children(slot)
            .child(panel.flex_1().min_h_0().overflow_hidden().flex().flex_col().child(content))
            .into_any_element()
    }

    /// With nothing picked: what is on screen, the highlighted channel to watch, and how to pick a programme.
    fn watching_panel(&mut self, palette: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let current = self.tv.current.clone();
        let logo = current.as_ref().and_then(|row| {
            let url = row.iptv.as_ref().or(row.backup.as_ref()).map(|c| c.logo_url.as_str()).filter(|u| !u.is_empty());
            self.tv.logos.get(&row.key, &row.name, url)
        });
        let guide = self.guide.as_ref();
        let (now, progress) = (guide.map(|g| g.watching_now.clone()).unwrap_or_default(), guide.and_then(|g| g.watching_progress));
        let highlighted = guide.and_then(|g| g.channel.clone()).filter(|row| current.as_ref().is_none_or(|c| c.key != row.key));
        let weak = cx.entity().downgrade();
        let watching = div()
            .flex()
            .items_center()
            .gap(px(12.))
            .children(current.as_ref().map(|row| ui::logo_plate(logo, row.initials(), 48., 36., palette)))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap(px(3.))
                    .child(ui::section_heading(t("Watching"), palette))
                    .child(
                        div()
                            .truncate()
                            .text_size(px(14.))
                            .font_weight(FontWeight::BOLD)
                            .child(current.as_ref().map_or_else(|| t("Nothing playing").to_owned(), |r| format!("{}  {}", r.number, r.name))),
                    )
                    .when(!now.is_empty(), |s| s.child(ui::tabular(div()).truncate().text_size(px(12.)).text_color(palette.text_secondary).child(now)))
                    .children(progress.map(|p| ui::row_progress(Some(p), palette).mt(px(4.)))),
            );
        div()
            .size_full()
            .p(px(16.))
            .flex()
            .flex_col()
            .gap(px(14.))
            .child(watching)
            .child(ui::separator(palette))
            .child(div().flex_1().flex().items_center().justify_center().child(ui::empty_state("calendar", t("Pick a programme to see it here."), palette)))
            .children(highlighted.map(|row| {
                ui::button("guide-watch", f("Watch {0}", &[&row.name]), ButtonKind::Primary, Some("play"), palette).w_full().on_click(
                    move |_, _, cx| {
                        let _ = weak.update(cx, |app, cx| app.watch_guide_channel(cx));
                    },
                )
            }))
            .into_any_element()
    }

    /// The programme picked: its channel, title, times and marks, its text, and what can be done with it.
    fn programme_panel(&mut self, programme: Programme, palette: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let text_scroll = self.guide.as_ref().map(|g| g.text_scroll.clone()).unwrap_or_default();
        let translation = self.guide.as_ref().map(|g| &g.translation).filter(|t| t.original == programme.entry.description);
        let shown_text = translation
            .and_then(|t| t.translated.clone().filter(|_| t.showing))
            .unwrap_or_else(|| programme.entry.description.clone());
        let translate_label = match translation {
            Some(t) if t.busy => crate::i18n::t("Translating..."),
            Some(t) if t.showing => crate::i18n::t("Show original"),
            Some(Translation { failed: Some(failed), .. }) => crate::i18n::t(failed),
            _ => crate::i18n::t("Translate"),
        };
        let row = programme.row.clone();
        let url = row.iptv.as_ref().or(row.backup.as_ref()).map(|c| c.logo_url.as_str()).filter(|u| !u.is_empty());
        let logo = self.tv.logos.get(&row.key, &row.name, url);
        let entry = &programme.entry;
        let now = Utc::now();
        let live = entry.start <= now && now < entry.end;
        let satellite = row.iptv.is_none();
        // The label, whether it can be pressed, and how it looks.
        let primary: Option<(&str, bool, ButtonKind, &'static str)> = match programme.plan {
            Some(PlanState::Running) => Some((t("Recording now"), false, ButtonKind::Secondary, "record-dot")),
            Some(PlanState::Waiting) => Some((t("Remove plan"), true, ButtonKind::Danger, "trash")),
            _ if entry.end > now && satellite => Some((t("Record"), true, ButtonKind::Secondary, "record-dot")),
            _ => None,
        };
        let archive = !live && self.in_archive(&row, entry);
        let secondary = if live && self.tv.current.as_ref().is_none_or(|c| c.key != row.key) {
            Some((t("Watch"), "play"))
        } else if archive {
            Some((t("Watch from the start"), "rotate-ccw"))
        } else {
            None
        };
        let mut facts = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(px(6.))
            .child(ui::tabular(ui::chip(entry.time.clone(), palette)))
            .child(ui::tabular(ui::chip(entry.length.clone(), palette)));
        if live {
            facts = facts.child(ui::live_chip(t("LIVE"), palette));
        }
        if let Some(plan) = programme.plan.filter(|p| matches!(p, PlanState::Waiting | PlanState::Running)) {
            let text = if plan == PlanState::Running { t("Recording now") } else { t("Planned for recording") };
            facts = facts.child(ui::icon_badge("record-dot", text, ui::critical(palette)));
        }
        let weak = cx.entity().downgrade();
        let head = div()
            .flex()
            .items_center()
            .gap(px(8.))
            .child(ui::section_heading(&entry.when, palette).flex_1().min_w_0().truncate())
            .child(ui::icon_button("programme-close", "x", 13., 26., 26., Some(t("Close").to_owned()), palette, {
                let weak = weak.clone();
                move |_, _, cx| {
                    let _ = weak.update(cx, |app, cx| app.close_programme(cx));
                }
            }));
        let channel = div()
            .flex()
            .items_center()
            .gap(px(10.))
            .child(ui::logo_plate(logo, row.initials(), 40., 30., palette))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .child(ui::tabular(div()).flex_none().text_size(px(12.)).font_weight(FontWeight::EXTRA_BOLD).text_color(palette.text_tertiary).child(row.number.to_string()))
                    .child(div().flex_1().min_w_0().truncate().text_size(px(13.)).font_weight(FontWeight::SEMIBOLD).text_color(palette.text_secondary).child(row.name.clone())),
            );
        let mut panel = div()
            .size_full()
            .p(px(16.))
            .flex()
            .flex_col()
            .gap(px(12.))
            .child(head)
            .child(div().text_size(px(19.)).line_height(px(25.)).font_weight(FontWeight::EXTRA_BOLD).child(entry.title.clone()))
            .child(channel)
            .child(facts);
        if live {
            let share = ((now - entry.start).num_seconds() as f32 / (entry.end - entry.start).num_seconds().max(1) as f32).clamp(0., 1.);
            panel = panel.child(ui::progress_bar(Some(share), 4., palette));
        }
        panel = panel.child(
            ui::scroll_row(
                ui::scroll_column("programme-text", &text_scroll)
                    .pb(px(8.))
                    .text_size(px(13.5))
                    .line_height(px(20.))
                    .text_color(palette.text_secondary)
                    .child(shown_text),
                ui::scrollbar("programme-text-bar", &text_scroll, palette),
            )
            .flex_1()
            .mr(px(-10.)),
        );
        if !entry.description.trim().is_empty() {
            let weak = weak.clone();
            let accent = palette.accent;
            panel = panel.child(
                div()
                    .id("programme-translate")
                    .flex_none()
                    .text_size(px(12.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(accent)
                    .cursor_pointer()
                    .hover(|s| s.opacity(0.8))
                    .child(translate_label)
                    .on_click(move |_, _, cx| {
                        let _ = weak.update(cx, |app, cx| app.translate_programme(cx));
                    }),
            );
        }
        let mut buttons = div().flex_none().flex().flex_col().gap(px(8.));
        if let Some((label, name)) = secondary {
            let weak = weak.clone();
            let chosen = programme.clone();
            buttons = buttons.child(ui::button("programme-secondary", label, ButtonKind::Primary, Some(name), palette).w_full().on_click(
                move |_, _, cx| {
                    let chosen = chosen.clone();
                    let _ = weak.update(cx, |app, cx| app.programme_secondary(chosen, cx));
                },
            ));
        }
        if let Some((label, enabled, kind, name)) = primary {
            let weak = weak.clone();
            let chosen = programme.clone();
            buttons = buttons.child(
                ui::button("programme-primary", label, kind, Some(name), palette)
                    .w_full()
                    .when(kind == ButtonKind::Secondary && enabled, |s| s.text_color(palette.live))
                    .when(!enabled, |s| s.opacity(ui::DISABLED).cursor_default())
                    .when(enabled, |s| {
                        s.on_click(move |_, _, cx| {
                            let chosen = chosen.clone();
                            let _ = weak.update(cx, |app, cx| app.programme_primary(chosen, cx));
                        })
                    }),
            );
        }
        panel.child(buttons).into_any_element()
    }
}

#[derive(Default)]
struct Translation {
    /// The text it is of; another programme's is not shown.
    original: String,
    translated: Option<String>,
    showing: bool,
    busy: bool,
    failed: Option<&'static str>,
}

/// The search's words, every one in the title or the text.
fn matches(entry: &GuideEntry, words: &[String]) -> bool {
    if words.is_empty() {
        return true;
    }
    let (title, text) = (entry.title.to_lowercase(), entry.description.to_lowercase());
    words.iter().all(|word| title.contains(word) || text.contains(word))
}

/// The schedule's entries the search lets through, as indexes into it.
#[cfg(test)]
fn shown_programmes(schedule: &[GuideEntry], search: &str) -> Vec<usize> {
    let words: Vec<String> = search.split_whitespace().map(str::to_lowercase).collect();
    schedule.iter().enumerate().filter(|(_, entry)| matches(entry, &words)).map(|(index, _)| index).collect()
}

/// One channel's row: its number, logo and name in the side column, its programmes along the hours.
#[allow(clippy::too_many_arguments)]
fn grid_row(
    index: usize,
    row: &Row,
    logo: Option<std::sync::Arc<gpui::Image>>,
    schedule: Option<&Rc<Vec<GuideEntry>>>,
    chosen: bool,
    playing: bool,
    frame: &Frame,
    weak: &gpui::WeakEntity<AlptraApp>,
) -> AnyElement {
    let palette = &frame.palette;
    let hover = palette.caption_hover;
    let pick = row.clone();
    let open = weak.clone();
    let side = div()
        .id(("guide-channel", index))
        .relative()
        .w(px(frame.channel_col))
        .flex_none()
        .h_full()
        .pl(px(10.))
        .pr(px(10.))
        .flex()
        .items_center()
        .gap(px(9.))
        .border_r_1()
        .border_color(glass::hairline(palette))
        .cursor_pointer()
        .when(chosen, |s| s.bg(glass::lit(palette)))
        .when(!chosen, |s| s.hover(move |s| s.bg(hover)))
        .on_click(move |event: &ClickEvent, _, cx| {
            let row = pick.clone();
            let twice = event.click_count() == 2;
            let _ = open.update(cx, |app, cx| {
                app.highlight_guide_channel(row.clone(), false);
                if twice {
                    app.open_channel(row, "guide", cx);
                    app.update_guide_watching(cx);
                }
                cx.notify();
            });
        })
        .child(
            ui::tabular(div())
                .w(px(26.))
                .flex_none()
                .flex()
                .justify_end()
                .text_size(px(12.))
                .font_weight(FontWeight::EXTRA_BOLD)
                .text_color(if chosen || playing { palette.text } else { palette.text_tertiary })
                .child(row.number.to_string()),
        )
        .child(ui::logo_plate(logo, row.initials(), 40., 30., palette))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .text_size(px(13.))
                .font_weight(FontWeight::BOLD)
                .when(playing, |s| s.text_color(palette.focus))
                .child(row.name.clone()),
        )
        .when(playing, |s| s.child(ui::equaliser(palette)));

    // Blocks are absolutely positioned, so the hours need an explicit width or the row collapses.
    let mut hours = div().relative().flex_none().w(px(frame.view_w)).h_full().overflow_hidden();
    // The hours as faint upright rules behind the blocks.
    let hour_w = 60. * PX_PER_MIN;
    let mut hour = (frame.scroll_x / hour_w).ceil();
    while hour * hour_w - frame.scroll_x <= frame.view_w {
        let x = hour * hour_w - frame.scroll_x;
        hours = hours.child(div().absolute().top_0().bottom_0().left(px(x)).w(px(1.)).bg(palette.separator.opacity(0.6)));
        hour += 1.;
    }
    let view_end = frame.view_start + TimeDelta::milliseconds((frame.view_w / PX_PER_MIN * 60_000.) as i64);
    match schedule {
        None => {
            hours = hours.child(
                div()
                    .absolute()
                    .top(px(6.))
                    .bottom(px(6.))
                    .left(px(2.))
                    .right(px(2.))
                    .rounded(px(ui::RADIUS_ROW))
                    .bg(palette.layer)
                    .px(px(12.))
                    .flex()
                    .items_center()
                    .text_size(px(12.))
                    .text_color(palette.text_tertiary)
                    .child(t("Loading...")),
            );
        }
        Some(list) if list.is_empty() => {
            hours = hours.child(
                div()
                    .absolute()
                    .top_0()
                    .bottom_0()
                    .left(px(12.))
                    .flex()
                    .items_center()
                    .text_size(px(12.))
                    .text_color(palette.text_tertiary)
                    .child(t("Nothing recorded for this channel yet")),
            );
        }
        Some(list) => {
            for (number, entry) in list.iter().enumerate() {
                if entry.end <= frame.view_start || entry.start >= view_end {
                    continue;
                }
                hours = hours.child(programme_block(number, row, entry, frame, weak));
            }
        }
    }
    div()
        .id(("guide-row", index))
        .w_full()
        .h(px(ROW_H))
        .flex()
        .border_b_1()
        .border_color(glass::hairline(palette))
        .child(side)
        .child(hours)
        .into_any_element()
}

/// One programme block: the one on air highlighted with its progress, the past dimmed, REC when planned.
fn programme_block(number: usize, row: &Row, entry: &GuideEntry, frame: &Frame, weak: &gpui::WeakEntity<AlptraApp>) -> AnyElement {
    let palette = &frame.palette;
    let x = x_of(entry.start, frame.view_start);
    let w = x_of(entry.end, entry.start).max(4.);
    let live = entry.start <= frame.now && frame.now < entry.end;
    let past = entry.end <= frame.now;
    let selected = frame.open.as_ref().is_some_and(|(key, start)| *key == row.key && *start == entry.start);
    let found = !frame.words.is_empty() && matches(entry, &frame.words);
    let faded = !frame.words.is_empty() && !found;
    // A block reaching back past the left edge keeps its words in view.
    let inset = (-x).max(0.);
    let hover = glass::pane_hover(palette);
    let (pick_row, pick_entry, open) = (row.clone(), entry.clone(), weak.clone());
    let roomy = w - inset > 34.;
    let mut words = div().flex_1().min_w_0().flex().flex_col().gap(px(2.)).overflow_hidden();
    if roomy {
        let mut title = div().flex().items_center().gap(px(5.)).min_w_0();
        if entry.scheduled {
            title = title.child(div().flex_none().size(px(6.)).rounded_full().bg(palette.live).shadow(glass::glow(palette.live.opacity(0.7), 6.)));
        }
        title = title.child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .text_size(px(12.5))
                .font_weight(if live { FontWeight::BOLD } else { FontWeight::SEMIBOLD })
                .child(entry.title.clone()),
        );
        if entry.scheduled && w - inset > 150. {
            title = title.child(ui::tinted_badge("REC", palette.live).h(px(15.)).px(px(4.)).text_size(px(9.)));
        }
        words = words.child(title).child(
            ui::tabular(div())
                .truncate()
                .text_size(px(11.))
                .text_color(if live { palette.text_secondary } else { palette.text_tertiary })
                .child(entry.time.clone()),
        );
    }
    let share = live.then(|| ((frame.now - entry.start).num_seconds() as f32 / (entry.end - entry.start).num_seconds().max(1) as f32).clamp(0., 1.));
    div()
        .id(("guide-programme", number))
        .absolute()
        .top(px(5.))
        .bottom(px(5.))
        .left(px(x + 1.))
        .w(px((w - 3.).max(2.)))
        .rounded(px(ui::RADIUS_ROW))
        .overflow_hidden()
        .border_1()
        .cursor_pointer()
        .map(|s| {
            if live {
                s.bg(glass::lit(palette)).border_color(glass::lit_edge(palette))
            } else {
                s.bg(glass::pane(palette)).border_color(glass::edge(palette)).hover(move |s| s.bg(hover))
            }
        })
        .when(found, |s| s.border_color(glass::focus_edge(palette)))
        .when(selected, |s| s.border_color(palette.focus).shadow(glass::glow(palette.accent.opacity(0.5), 10.)))
        .when(past && !selected && !found, |s| s.opacity(0.5))
        .when(faded && !selected, |s| s.opacity(0.25))
        .on_click(move |_, _, cx| {
            let (row, entry) = (pick_row.clone(), pick_entry.clone());
            let _ = open.update(cx, |app, cx| app.open_programme(row, entry, cx));
        })
        .child(
            div()
                .size_full()
                .pl(px(inset + 9.))
                .pr(px(7.))
                // The words sit above the progress line, not on it.
                .when(share.is_some(), |s| s.pb(px(8.)))
                .flex()
                .items_center()
                .child(words),
        )
        .children(share.map(|share| div().absolute().left(px(inset + 9.)).right(px(8.)).bottom(px(4.)).child(ui::row_progress(Some(share), palette))))
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    fn programme(start: DateTime<Utc>, minutes: i64, title: &str) -> EpgEntry {
        EpgEntry {
            service_id: 1,
            start_utc: start,
            duration: TimeDelta::minutes(minutes),
            title: title.into(),
            description: String::new(),
        }
    }

    #[test]
    fn the_later_of_overlapping_programmes_is_on_air() {
        let base = Utc.with_ymd_and_hms(2026, 12, 10, 1, 40, 0).unwrap();
        let schedule = vec![programme(base, 100, "a"), programme(base + TimeDelta::minutes(5), 90, "b")];
        assert_eq!(on_air(&schedule, base + TimeDelta::minutes(30)), Some(1));
        assert_eq!(on_air(&schedule, base + TimeDelta::minutes(2)), Some(0));
        assert_eq!(on_air(&schedule, base + TimeDelta::minutes(200)), None);
    }

    #[test]
    fn days_head_their_first_programme_in_local_time() {
        let _turn = i18n::TURN.lock().unwrap_or_else(|e| e.into_inner());
        i18n::set_language(i18n::ENGLISH);
        let offset = FixedOffset::east_opt(3 * 3600).unwrap();
        let now = Utc.with_ymd_and_hms(2026, 12, 10, 18, 0, 0).unwrap();
        let schedule = vec![
            programme(now - TimeDelta::minutes(30), 60, "news"),
            programme(now + TimeDelta::minutes(30), 90, "film"),
            // 21:00 UTC is midnight here: tomorrow.
            programme(now + TimeDelta::hours(3), 45, "late"),
            programme(now + TimeDelta::hours(52), 45, "later"),
        ];
        let scheduled: HashSet<i64> = [schedule[1].start_utc.timestamp()].into();
        let entries = build(&schedule, offset, now, Some(&scheduled));
        assert_eq!(entries[0].day, "Today");
        assert!(entries[0].on_air && (entries[0].progress - 0.5).abs() < 0.01);
        assert_eq!(entries[0].time, "20:30–21:30");
        assert_eq!(entries[1].day, "");
        assert!(entries[1].scheduled && !entries[1].on_air);
        assert_eq!(entries[1].length, "1 h 30 min");
        assert_eq!(entries[2].day, "Tomorrow");
        assert_eq!(entries[2].length, "45 min");
        // 22:00 UTC on the 12th is past midnight here.
        assert_eq!(entries[3].day, "Sunday 13 December");
        assert_eq!(entries[3].when, "Sunday 13 December");
    }

    #[test]
    fn day_names_follow_the_language() {
        let _turn = i18n::TURN.lock().unwrap_or_else(|e| e.into_inner());
        let today = NaiveDate::from_ymd_opt(2026, 12, 10).unwrap();
        i18n::set_language(i18n::TURKISH);
        assert_eq!(day_name(NaiveDate::from_ymd_opt(2026, 12, 14).unwrap(), today), "Pazartesi 14 Aralık");
        assert_eq!(day_name(NaiveDate::from_ymd_opt(2026, 12, 9).unwrap(), today), t("Yesterday"));
        assert_eq!(day_chip_name(NaiveDate::from_ymd_opt(2026, 12, 14).unwrap(), today), "Pazartesi 14");
        i18n::set_language(i18n::GERMAN);
        assert_eq!(day_name(NaiveDate::from_ymd_opt(2027, 3, 1).unwrap(), today), "Montag 1 März");
        i18n::set_language(i18n::ENGLISH);
        assert_eq!(day_chip_name(NaiveDate::from_ymd_opt(2026, 12, 11).unwrap(), today), "Tomorrow");
    }

    #[test]
    fn the_search_keeps_programmes_holding_every_word() {
        let now = Utc.with_ymd_and_hms(2026, 12, 10, 18, 0, 0).unwrap();
        let mut news = programme(now, 30, "Evening News");
        news.description = "Weather and sport".into();
        let schedule = vec![news, programme(now + TimeDelta::minutes(30), 90, "Film")];
        let entries = build(&schedule, FixedOffset::east_opt(0).unwrap(), now, None);
        assert_eq!(shown_programmes(&entries, ""), vec![0, 1]);
        assert_eq!(shown_programmes(&entries, "news SPORT"), vec![0]);
        assert_eq!(shown_programmes(&entries, "film news"), Vec::<usize>::new());
    }

    #[test]
    fn the_grid_starts_at_local_midnight() {
        let offset = FixedOffset::east_opt(3 * 3600).unwrap();
        // 22:30 UTC is 01:30 the next day here.
        let now = Utc.with_ymd_and_hms(2026, 12, 10, 22, 30, 0).unwrap();
        assert_eq!(day_start(offset, now, 0), Utc.with_ymd_and_hms(2026, 12, 10, 21, 0, 0).unwrap());
        assert_eq!(day_start(offset, now, 2), Utc.with_ymd_and_hms(2026, 12, 12, 21, 0, 0).unwrap());
        assert_eq!(x_of(now, day_start(offset, now, 0)), 90. * PX_PER_MIN);
    }

    #[test]
    fn archive_clock() {
        let _turn = i18n::TURN.lock().unwrap_or_else(|e| e.into_inner());
        i18n::set_language(i18n::ENGLISH);
        assert_eq!(clock_text(TimeDelta::minutes(5)), "5:00");
        assert_eq!(clock_text(TimeDelta::days(3)), "72:00:00");
        assert_eq!(length_text(TimeDelta::seconds(20)), "1 min");
    }
}

