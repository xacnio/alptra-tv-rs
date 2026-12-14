//! Settings page over the main window: page list in sections on the left, current page on the right. Stored
//! preferences render from the schema; pages needing more than a row per key have their own modules.

mod about;
pub(in crate::app) mod app_lock;
mod donate;
mod general;
mod generic;
mod host;
pub(in crate::app) mod iptv;
mod licences;
mod list_refresh;
mod maintenance;
mod manual_iptv;
mod pot_provider;
mod receiver;
pub(in crate::app) use receiver::{install_driver, DRIVER_MISSING, INSTALL_NOTE};
pub(in crate::app) mod release_notes;
mod sat_ip;
mod satellite_picker;
mod satellites;
mod search;
mod search_host;
pub(in crate::app) mod sharing;
pub(in crate::app) mod shortcuts;
mod support;
mod sync;
mod sync_import;
mod tkgs;
mod tkgs_update;
pub(in crate::app) mod updates;
mod vod;
mod walk;
mod whats_new;
mod widgets;
mod youtube;
mod yt_dlp;

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::mpsc;

use alptra_engine::catalog::settings_schema::{self as schema, SettingDefinition, SettingValue};
use alptra_engine::catalog::writer::CatalogWriter;
use alptra_engine::iptv::store::{IptvKeys, IptvStore};
use gpui::{
    anchored, deferred, div, prelude::*, px, AnyElement, App, Context, Corner, Entity, EventEmitter, FocusHandle,
    Bounds, FontWeight, KeyDownEvent, Pixels, Point, ScrollHandle, SharedString, Subscription, WeakEntity, Window,
};

use super::glass;
use super::text_input::{TextInput, TextInputEvent};
use super::tv;
use super::ui::{self, icon};
use super::AlptraApp;
use crate::i18n::{t, t_owned};
use crate::settings::ThemeMode;
use crate::theme::{self, Palette};
pub use host::SettingsHost;
pub(in crate::app) use sync::sync_service;
pub(in crate::app) use sync_import::summary as sync_summary;
pub(in crate::app) use yt_dlp::round_trip_now;
pub use widgets::{ComboItem, DialogButton};
pub(in crate::app) use widgets::{open_url, show_in_folder};

pub const PROGRAM_SECTION: &str = "Program";
pub const APPLICATION_SECTION: &str = "Application";
pub const INSTALLATION_SECTION: &str = "Installation";
pub const INTERNET_SECTION: &str = "Internet channels";
pub const WATCHING_SECTION: &str = "Watching and recording";
pub const DEVICE_SECTION: &str = "The device";

pub const SYNC_GROUP: &str = "Sync";
pub const SUPPORT_GROUP: &str = "Support Alptra TV";
pub const RECEIVER_GROUP: &str = "Receiver";
pub const SHARING_GROUP: &str = "Receiver sharing";
pub const NETWORK_RECEIVERS_GROUP: &str = "Network receivers";
pub const SHORTCUTS_GROUP: &str = "Shortcuts";
pub const SATELLITE_GROUP: &str = "Satellite";
pub const SEARCH_GROUP: &str = "Channel search";
pub const TKGS_GROUP: &str = "TKGS";
pub const IPTV_GROUP: &str = "IPTV playlists";
pub const MANUAL_IPTV_GROUP: &str = "Manual channels";
pub const IPTV_GROUPS_GROUP: &str = "IPTV groups";
pub const IPTV_HIDDEN_GROUP: &str = "Hidden IPTV channels";
pub const YOUTUBE_GROUP: &str = "YouTube";
pub const WHATS_NEW_GROUP: &str = "What's new";
pub const UPDATES_GROUP: &str = "Updates";
pub const BACKUP_GROUP: &str = "Backup and restore";
pub const RESET_GROUP: &str = "Reset";
pub const ABOUT_GROUP: &str = "About";

/// Signals raised through `SettingsEvent::Changed` that are not stored keys.
pub const IPTV_CHANGED_KEY: &str = "iptv";
pub const PROFILE_CHANGED_KEY: &str = "active_profile";
pub const RECEIVER_READY_KEY: &str = "receiver_ready";
pub const SATELLITE_CHANGED_KEY: &str = "selected_satellite";

/// Shown by the search and operator list pages when no satellite is set up.
pub const NO_SATELLITE_YET: &str = "No satellite has been added yet. Add one on the Satellite page.";

/// Width of the page list column.
const NAV_WIDTH: f32 = ui::SIDE_PANEL_W;

/// Signal of the on-screen satellite channel: percentages, and SNR in dB while locked.
#[derive(Clone, Copy, Debug)]
pub struct Reception {
    pub signal: Option<f32>,
    pub quality: Option<f32>,
    pub snr: Option<f64>,
}

/// App usage as stored in iptv.db: bit 1 satellite, bit 2 internet.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct Usage(pub i32);

impl Usage {
    pub const SATELLITE: Usage = Usage(1);
    pub const INTERNET: Usage = Usage(2);
    pub const BOTH: Usage = Usage(3);

    pub fn satellite(self) -> bool {
        self.0 == 0 || self.0 & 1 != 0
    }

    pub fn internet(self) -> bool {
        self.0 == 0 || self.0 & 2 != 0
    }
}

/// Events from the page to the window.
#[derive(Clone, Debug, PartialEq)]
pub enum SettingsEvent {
    /// The user is done.
    Closed,
    /// A key was saved, or one of the signals above was raised.
    Changed(&'static str),
    /// A slider's value before it is saved.
    Preview(&'static str, i32),
    /// The page cleared itself to show the window behind it, or restored itself.
    Peek(bool),
    UsageChanged(Usage),
    SetupRequested,
    WhatsNewRequested,
    TourRequested,
    RestartRequested,
    VodMetadataStartRequested,
    YoutubeSignInRequested,
}

/// One line of the left list: a page or a section heading.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GroupItem {
    pub key: &'static str,
    pub heading: bool,
}

/// A page by its English name, or the first whose name starts with it.
pub(in crate::app) fn group_named(name: &str) -> Option<&'static str> {
    let pages: Vec<&'static str> = sections(Usage::BOTH).into_iter().filter(|item| !item.heading).map(|item| item.key).collect();
    let lower = name.to_lowercase();
    pages.iter().find(|key| key.eq_ignore_ascii_case(name)).or_else(|| pages.iter().find(|key| key.to_lowercase().starts_with(&lower))).copied()
}

/// Pages in their sections; pages unused for `usage` are left out.
pub fn sections(usage: Usage) -> Vec<GroupItem> {
    let page = |key| GroupItem { key, heading: false };
    let heading = |key| GroupItem { key, heading: true };
    let mut items = vec![
        heading(APPLICATION_SECTION),
        page(schema::GENERAL),
        page(schema::DISCORD),
        page(schema::APPEARANCE),
        page(SYNC_GROUP),
        page(SUPPORT_GROUP),
        heading(WATCHING_SECTION),
        page(schema::PICTURE),
        page(schema::PLAYBACK),
        page(schema::SUBTITLES),
        page(schema::RECORDING),
        heading(DEVICE_SECTION),
    ];
    if usage.satellite() {
        items.extend([page(RECEIVER_GROUP), page(SHARING_GROUP)]);
    }
    items.extend([page(NETWORK_RECEIVERS_GROUP), page(SHORTCUTS_GROUP)]);
    if usage.satellite() {
        items.extend([heading(INSTALLATION_SECTION), page(SATELLITE_GROUP), page(SEARCH_GROUP), page(TKGS_GROUP)]);
    }
    if usage.internet() {
        items.extend([
            heading(INTERNET_SECTION),
            page(IPTV_GROUP),
            page(MANUAL_IPTV_GROUP),
            page(IPTV_GROUPS_GROUP),
            page(IPTV_HIDDEN_GROUP),
            page(YOUTUBE_GROUP),
            page(schema::VOD),
        ]);
    }
    items.extend([
        heading(PROGRAM_SECTION),
        page(WHATS_NEW_GROUP),
        page(UPDATES_GROUP),
        page(BACKUP_GROUP),
        page(RESET_GROUP),
        page(ABOUT_GROUP),
    ]);
    items
}

/// A page's icon and subtitle.
pub fn page_info(key: &str) -> (&'static str, &'static str) {
    match key {
        schema::GENERAL => ("gear", "Language, clock, what opens at start, the lock and what is watched."),
        schema::DISCORD => ("message-circle", "What your Discord profile shows while you watch."),
        schema::APPEARANCE => ("palette", "Theme, size, panels, the ambient light and channel change effects."),
        SYNC_GROUP => ("sync", "Your lists and settings kept the same on your other computers."),
        SUPPORT_GROUP => ("heart", "Ways to help Alptra TV go on."),
        schema::PICTURE => ("image", "The picture's shape, the window round it and how it is decoded."),
        schema::PLAYBACK => ("play", "Volume, pausing live television and the audio languages."),
        schema::SUBTITLES => ("captions", "Subtitle languages and how subtitles look."),
        schema::RECORDING => ("record-dot", "Where recordings go, what they are called and when they start."),
        RECEIVER_GROUP => ("hard-drive", "The USB satellite receiver, its driver and its card."),
        SHARING_GROUP => ("share", "The receiver shared with other devices on your network."),
        NETWORK_RECEIVERS_GROUP => ("radio-tower", "Receivers shared by other computers, and SAT>IP servers."),
        SHORTCUTS_GROUP => ("keyboard", "The keys for what you do most."),
        SATELLITE_GROUP => ("satellite-dish", "The satellites your dish is pointed at, and the dish's switch."),
        SEARCH_GROUP => ("search", "Channels found by scanning the satellite."),
        TKGS_GROUP => ("list-ordered", "The operator's own channel list, read from the satellite."),
        IPTV_GROUP => ("list", "M3U playlists and Xtream Codes accounts."),
        MANUAL_IPTV_GROUP => ("list-plus", "Internet channels added one by one."),
        IPTV_GROUPS_GROUP => ("layers", "Which playlist groups are shown."),
        IPTV_HIDDEN_GROUP => ("eye-off", "Internet channels you have hidden."),
        YOUTUBE_GROUP => ("youtube", "Your account, playback quality and YouTube's own helpers."),
        schema::VOD => ("film", "Ratings and pictures for the film and series catalogue."),
        WHATS_NEW_GROUP => ("sparkles", "What changed in each version."),
        UPDATES_GROUP => ("download", "New versions of Alptra TV and its helpers."),
        BACKUP_GROUP => ("save", "Your lists and settings saved to a file, and brought back."),
        RESET_GROUP => ("rotate-ccw", "Parts of Alptra TV put back as they were."),
        ABOUT_GROUP => ("info", "The version, where data is kept, and the parts Alptra TV is made of."),
        _ => ("gear", ""),
    }
}

/// Whether a page matches a search: its name, subtitle or setting names.
pub fn page_matches(key: &str, query: &str) -> bool {
    let query = query.trim().to_lowercase();
    if query.is_empty() {
        return true;
    }
    let found = |text: &str| text.to_lowercase().contains(&query) || t_owned(text).to_lowercase().contains(&query);
    found(key)
        || found(page_info(key).1)
        || schema::ALL
            .iter()
            .filter(|setting| setting.group == key)
            .any(|setting| found(setting.label) || setting.description.is_some_and(found))
}

/// The list filtered to matching pages; headings are kept while a page under them matches.
pub fn filtered(items: &[GroupItem], query: &str) -> Vec<GroupItem> {
    let mut out: Vec<GroupItem> = Vec::new();
    let mut heading = None;
    for item in items {
        if item.heading {
            heading = Some(*item);
        } else if page_matches(item.key, query) {
            if let Some(heading) = heading.take() {
                out.push(heading);
            }
            out.push(*item);
        }
    }
    out
}

/// Next page up or down, skipping headings; None past either end.
pub fn step_group(items: &[GroupItem], current: &str, delta: i32) -> Option<&'static str> {
    let at = items.iter().position(|item| !item.heading && item.key == current)? as i32;
    let mut index = at + delta;
    while index >= 0 && (index as usize) < items.len() {
        let item = items[index as usize];
        if !item.heading {
            return Some(item.key);
        }
        index += delta.signum();
    }
    None
}

/// A text field on the page, with handlers for input, blur and submit.
type InputHandler = Rc<dyn Fn(&mut SettingsView, &Entity<TextInput>, &TextInputEvent, &mut Window, &mut Context<SettingsView>)>;

struct PageInput {
    entity: Entity<TextInput>,
    handler: InputHandler,
    _subscription: Subscription,
}

/// What a drop-down does with the chosen entry.
pub type ChooseHandler = Rc<dyn Fn(&mut SettingsView, usize, &mut Window, &mut Context<SettingsView>)>;

/// What a dialog does with the pressed button.
pub type AnswerHandler = Rc<dyn Fn(&mut SettingsView, DialogButton, &mut Window, &mut Context<SettingsView>)>;

/// The open drop-down of a choice.
pub struct Popup {
    pub id: SharedString,
    pub at: Point<Pixels>,
    pub width: f32,
    pub items: Vec<ComboItem>,
    pub selected: Option<usize>,
    pub choose: ChooseHandler,
    pub scroll: ScrollHandle,
}

/// A page's own content inside a dialog.
pub type DialogContent = Rc<dyn Fn(&mut SettingsView, &Palette, &mut Window, &mut Context<SettingsView>) -> AnyElement>;

pub enum DialogBody {
    Text(String),
    Custom(DialogContent),
}

/// A modal dialog over the page.
pub struct Dialog {
    pub title: String,
    pub body: DialogBody,
    pub primary: Option<String>,
    pub secondary: Option<String>,
    pub close: Option<String>,
    pub default: DialogButton,
    pub primary_enabled: bool,
    pub width: f32,
    pub answer: AnswerHandler,
}

impl Dialog {
    /// A question answered with one button or dismissed.
    pub fn ask(
        title: impl Into<String>,
        text: impl Into<String>,
        primary: impl Into<String>,
        answer: impl Fn(&mut SettingsView, DialogButton, &mut Window, &mut Context<SettingsView>) + 'static,
    ) -> Self {
        Self {
            title: title.into(),
            body: DialogBody::Text(text.into()),
            primary: Some(primary.into()),
            secondary: None,
            close: Some(t("Cancel").to_owned()),
            default: DialogButton::Close,
            primary_enabled: true,
            width: 440.,
            answer: Rc::new(answer),
        }
    }

    /// A message, closed with Close.
    pub fn tell(title: impl Into<String>, text: impl Into<String>) -> Self {
        Self {
            title: title.into(),
            body: DialogBody::Text(text.into()),
            primary: None,
            secondary: None,
            close: Some(t("Close").to_owned()),
            default: DialogButton::Close,
            primary_enabled: true,
            width: 440.,
            answer: Rc::new(|_, _, _, _| {}),
        }
    }
}

pub struct SettingsView {
    host: WeakEntity<AlptraApp>,
    writes: mpsc::Sender<Box<dyn FnOnce() + Send>>,
    focus: FocusHandle,
    nav_focus: FocusHandle,
    theme_mode: ThemeMode,
    loaded: bool,
    failed: bool,
    values: HashMap<&'static str, SettingValue>,
    pub usage: Usage,
    group: &'static str,
    only: Option<&'static str>,
    /// A page that cannot be left: the receiver driver is being installed.
    pub busy: bool,
    pub scroll: ScrollHandle,
    nav_scroll: ScrollHandle,
    pub popup: Option<Popup>,
    pub dialog: Option<Dialog>,
    /// Number keypad, while a number is entered with the arrows.
    keypad: Option<walk::Keypad>,
    /// Key of the slider the view is cleared for while dragging.
    pub peek: Option<&'static str>,
    inputs: HashMap<SharedString, PageInput>,
    /// The page-list filter field and its text.
    nav_search: Option<(Entity<TextInput>, Subscription)>,
    nav_query: String,
    /// Open expanders, by id.
    pub expanded: std::collections::HashSet<SharedString>,
    /// Where drop-downs and sliders were last drawn, by id.
    pub bounds: Rc<RefCell<HashMap<SharedString, Bounds<Pixels>>>>,
    pub generic: generic::GenericState,
    pub general: general::GeneralState,
    pub about: about::AboutState,
    pub iptv: iptv::IptvState,
    pub maintenance: maintenance::MaintenanceState,
    pub manual_iptv: manual_iptv::ManualIptvState,
    pub receiver: receiver::ReceiverState,
    pub satellites: satellites::SatellitesState,
    pub search: search::SearchState,
    pub sharing: sharing::SharingState,
    pub shortcuts: shortcuts::ShortcutsState,
    pub support: support::SupportState,
    pub sync: sync::SyncState,
    pub tkgs: tkgs::TkgsState,
    pub updates: updates::UpdatesState,
    pub youtube: youtube::YoutubeState,
}

impl EventEmitter<SettingsEvent> for SettingsView {}

impl SettingsView {
    pub fn new(
        host: WeakEntity<AlptraApp>,
        writes: mpsc::Sender<Box<dyn FnOnce() + Send>>,
        theme_mode: ThemeMode,
        cx: &mut Context<Self>,
    ) -> Self {
        Self {
            host,
            writes,
            focus: cx.focus_handle(),
            nav_focus: cx.focus_handle(),
            theme_mode,
            loaded: false,
            failed: false,
            values: HashMap::new(),
            usage: Usage::BOTH,
            group: schema::GENERAL,
            only: None,
            busy: false,
            scroll: ScrollHandle::new(),
            nav_scroll: ScrollHandle::new(),
            popup: None,
            dialog: None,
            keypad: None,
            peek: None,
            inputs: HashMap::new(),
            nav_search: None,
            nav_query: String::new(),
            expanded: Default::default(),
            bounds: Default::default(),
            generic: Default::default(),
            general: Default::default(),
            about: Default::default(),
            iptv: Default::default(),
            maintenance: Default::default(),
            manual_iptv: Default::default(),
            receiver: Default::default(),
            satellites: Default::default(),
            search: Default::default(),
            sharing: Default::default(),
            shortcuts: Default::default(),
            support: Default::default(),
            sync: Default::default(),
            tkgs: Default::default(),
            updates: Default::default(),
            youtube: Default::default(),
        }
    }

    pub fn group(&self) -> &'static str {
        self.group
    }

    pub fn palette(&self, window: &Window) -> Palette {
        Palette::new(theme::is_dark(self.theme_mode, window.appearance()))
    }

    pub fn set_theme(&mut self, mode: ThemeMode, cx: &mut Context<Self>) {
        self.theme_mode = mode;
        cx.notify();
    }

    /// Settings on open: the top page, unless only one page is drawn.
    pub fn open(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.only.is_none() {
            self.switch_to(schema::GENERAL, window, cx);
        }
        self.load(window, cx);
        window.focus(&self.nav_focus);
    }

    /// Draws one page alone, without list and header, as a setup step does.
    #[allow(dead_code)] // for the setup wizard
    pub fn show_only(&mut self, group: &'static str, window: &mut Window, cx: &mut Context<Self>) {
        self.only = Some(group);
        self.switch_to(group, window, cx);
        self.load(window, cx);
    }

    /// Opens one page by its English name.
    pub fn show_group(&mut self, key: &str, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(item) =
            sections(self.usage).into_iter().find(|item| !item.heading && item.key.eq_ignore_ascii_case(key))
        {
            self.switch_to(item.key, window, cx);
        }
    }

    /// Loads stored values off the UI thread, then draws.
    pub fn load(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let read = tv::blocking(|| {
            let catalog = CatalogWriter::open(None).ok()?;
            let values: HashMap<&'static str, SettingValue> =
                schema::ALL.iter().map(|setting| (setting.key, catalog.read(setting))).collect();
            let usage = IptvStore::open(None).ok().and_then(|store| store.get_int(IptvKeys::USAGE, 0).ok()).unwrap_or(0);
            Some((values, usage))
        });
        cx.spawn_in(window, async move |this, cx| {
            let read = read.await.flatten();
            let _ = this.update_in(cx, |view, window, cx| {
                match read {
                    Some((values, usage)) => {
                        view.values = values;
                        view.usage = Usage(usage);
                        view.loaded = true;
                        view.failed = false;
                        // A page not listed for this usage falls back to the first.
                        if view.only.is_none()
                            && !sections(view.usage).iter().any(|item| !item.heading && item.key == view.group)
                        {
                            view.switch_to(schema::GENERAL, window, cx);
                        } else {
                            view.enter_page(window, cx);
                        }
                    }
                    None => {
                        log::warn!("settings store failed to open");
                        view.failed = true;
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn switch_to(&mut self, group: &'static str, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        self.leave_page(window, cx);
        self.group = group;
        self.scroll = ScrollHandle::new();
        if self.loaded {
            self.enter_page(window, cx);
        }
        cx.notify();
    }

    /// Leaving the current page: commits its fields as blur would and stops its work.
    fn leave_page(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.flush_inputs(window, cx);
        self.inputs.clear();
        self.popup = None;
        self.expanded.clear();
        if self.peek.is_some() {
            self.peek = None;
            cx.emit(SettingsEvent::Peek(false));
        }
        match self.group {
            SHORTCUTS_GROUP => self.leave_shortcuts(cx),
            SEARCH_GROUP => self.leave_search(cx),
            RECEIVER_GROUP => self.leave_receiver(cx),
            SHARING_GROUP | NETWORK_RECEIVERS_GROUP => self.leave_sharing(cx),
            SYNC_GROUP => self.leave_sync(cx),
            TKGS_GROUP => self.leave_tkgs(cx),
            _ => {}
        }
    }

    /// Showing a page: its data is loaded off the UI thread.
    fn enter_page(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match self.group {
            schema::GENERAL => self.enter_general(cx),
            schema::RECORDING => self.enter_generic(cx),
            SUPPORT_GROUP => self.enter_support(cx),
            ABOUT_GROUP => self.enter_about(cx),
            WHATS_NEW_GROUP => self.enter_whats_new(cx),
            UPDATES_GROUP => self.enter_updates(cx),
            BACKUP_GROUP | RESET_GROUP => self.enter_maintenance(cx),
            SYNC_GROUP => self.enter_sync(window, cx),
            RECEIVER_GROUP => self.enter_receiver(window, cx),
            SHARING_GROUP | NETWORK_RECEIVERS_GROUP => self.enter_sharing(window, cx),
            SHORTCUTS_GROUP => self.enter_shortcuts(window, cx),
            SATELLITE_GROUP => self.enter_satellites(window, cx),
            SEARCH_GROUP => self.enter_search(window, cx),
            TKGS_GROUP => self.enter_tkgs(window, cx),
            IPTV_GROUP | IPTV_GROUPS_GROUP | IPTV_HIDDEN_GROUP => self.enter_iptv(window, cx),
            MANUAL_IPTV_GROUP => self.enter_manual_iptv(window, cx),
            YOUTUBE_GROUP | schema::VOD => self.enter_youtube(window, cx),
            schema::SUBTITLES => self.enter_subtitles(cx),
            _ => {}
        }
    }

    // --- stored values ---

    pub fn value(&self, key: &str) -> SettingValue {
        match self.values.get(key) {
            Some(value) => value.clone(),
            None => match schema::find(key) {
                Some(setting) => default_value(setting),
                None => SettingValue::Int(0),
            },
        }
    }

    pub fn int(&self, key: &str) -> i32 {
        match self.value(key) {
            SettingValue::Bool(b) => i32::from(b),
            SettingValue::Int(i) => i,
            SettingValue::Text(t) => t.trim().parse().unwrap_or(0),
        }
    }

    pub fn text(&self, key: &str) -> String {
        match self.value(key) {
            SettingValue::Text(t) => t,
            SettingValue::Int(i) => i.to_string(),
            SettingValue::Bool(b) => b.to_string(),
        }
    }

    /// Saves a stored setting on every change and notifies the window.
    pub fn commit(&mut self, setting: &'static SettingDefinition, value: SettingValue, cx: &mut Context<Self>) {
        self.values.insert(setting.key, value.clone());
        self.write(move || CatalogWriter::open(None)?.write(setting, &value), "saving a setting");
        if setting.key == "language" {
            crate::i18n::set_language(self.int("language"));
        }
        cx.emit(SettingsEvent::Changed(setting.key));
        cx.notify();
    }

    /// Writes on the window's store thread, in request order.
    pub fn write(&self, job: impl FnOnce() -> anyhow::Result<()> + Send + 'static, what: &'static str) {
        let _ = self.writes.send(Box::new(move || {
            if let Err(e) = job() {
                log::warn!("{what} failed: {e}");
            }
        }));
    }

    /// Runs work off the UI thread and hands the result to the page if it still exists.
    pub fn work<T: Send + 'static>(
        &self,
        cx: &mut Context<Self>,
        job: impl FnOnce() -> T + Send + 'static,
        done: impl FnOnce(&mut Self, T, &mut Context<Self>) + 'static,
    ) {
        let result = tv::blocking(job);
        cx.spawn(async move |this, cx| {
            if let Some(value) = result.await {
                let _ = this.update(cx, |view, cx| done(view, value, cx));
            }
        })
        .detach();
    }

    /// Requests something from the window after this update.
    pub fn host_call<R: 'static>(
        &self,
        cx: &mut Context<Self>,
        ask: impl FnOnce(&mut AlptraApp, &mut Context<AlptraApp>) -> R + 'static,
        then: impl FnOnce(&mut Self, R, &mut Context<Self>) + 'static,
    ) {
        let host = self.host.clone();
        cx.spawn(async move |this, cx| {
            if let Ok(answer) = host.update(cx, ask) {
                let _ = this.update(cx, |view, cx| then(view, answer, cx));
            }
        })
        .detach();
    }

    /// Notifies the window without waiting for a reply.
    pub fn tell_host(&self, cx: &mut Context<Self>, act: impl FnOnce(&mut AlptraApp, &mut Context<AlptraApp>) + 'static) {
        self.host_call(cx, act, |_, _, _| {});
    }

    // --- text fields ---

    /// The page's text field by id, created on first draw; `handle` receives its events.
    pub fn input(
        &mut self,
        id: impl Into<SharedString>,
        window: &mut Window,
        cx: &mut Context<Self>,
        make: impl FnOnce(TextInput) -> TextInput,
        handle: impl Fn(&mut SettingsView, &Entity<TextInput>, &TextInputEvent, &mut Window, &mut Context<SettingsView>)
            + 'static,
    ) -> Entity<TextInput> {
        let id = id.into();
        if let Some(input) = self.inputs.get(&id) {
            return input.entity.clone();
        }
        let selection = crate::app::glass::selection();
        let entity = cx.new(|cx| {
            let mut input = make(TextInput::new(window, cx));
            input.set_selection_color(selection);
            input
        });
        let handler: InputHandler = Rc::new(handle);
        let run = handler.clone();
        let subscription = cx.subscribe_in(&entity, window, move |view, entity, event, window, cx| {
            run(view, entity, event, window, cx);
            if *event == TextInputEvent::Submitted {
                view.field_submitted(window);
            }
        });
        self.inputs.insert(id, PageInput { entity: entity.clone(), handler, _subscription: subscription });
        entity
    }

    /// An existing field, if any.
    pub fn existing_input(&self, id: &str) -> Option<Entity<TextInput>> {
        self.inputs.get(id).map(|input| input.entity.clone())
    }

    /// Forgets a field so the next draw recreates it from the stored value.
    pub fn drop_input(&mut self, id: &str) {
        self.inputs.remove(id);
    }

    /// A focused field is committed when the page is left.
    fn flush_inputs(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let focused: Vec<(Entity<TextInput>, InputHandler)> = self
            .inputs
            .values()
            .filter(|input| input.entity.read(cx).is_focused(window))
            .map(|input| (input.entity.clone(), input.handler.clone()))
            .collect();
        for (entity, handler) in focused {
            handler(self, &entity, &TextInputEvent::Blurred, window, cx);
        }
    }

    pub fn open_dialog(&mut self, dialog: Dialog, cx: &mut Context<Self>) {
        self.popup = None;
        self.dialog = Some(dialog);
        cx.notify();
    }

    fn answer_dialog(&mut self, button: DialogButton, window: &mut Window, cx: &mut Context<Self>) {
        let Some(dialog) = self.dialog.take() else { return };
        if button == DialogButton::Primary && !dialog.primary_enabled {
            self.dialog = Some(dialog);
            return;
        }
        (dialog.answer)(self, button, window, cx);
        window.focus(&self.focus);
        cx.notify();
    }

    fn close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        walk::forget();
        self.leave_page(window, cx);
        cx.emit(SettingsEvent::Closed);
    }

    fn key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let key = event.keystroke.key.as_str();
        let plain = !event.keystroke.modifiers.control && !event.keystroke.modifiers.alt;
        if self.page_key(event, window, cx) {
            cx.stop_propagation();
            return;
        }
        if self.walk_key(key, plain, window, cx) {
            cx.stop_propagation();
            return;
        }
        if key == "f" && event.keystroke.modifiers.control && !event.keystroke.modifiers.alt && self.only.is_none() && self.dialog.is_none() {
            self.focus_nav_search(window, cx);
            cx.stop_propagation();
            return;
        }
        match key {
            "escape" => {
                if self.dialog.is_some() {
                    self.answer_dialog(DialogButton::Close, window, cx);
                } else if self.popup.is_some() {
                    self.popup = None;
                    cx.notify();
                } else if !self.nav_query.is_empty() && self.nav_search_focused(window, cx) {
                    self.clear_nav_search(window, cx);
                } else if self.only.is_none() {
                    self.close(window, cx);
                }
            }
            "enter" if self.dialog.is_some() => {
                let default = self.dialog.as_ref().map_or(DialogButton::Close, |d| d.default);
                self.answer_dialog(default, window, cx);
            }
            "up" | "down" if plain && self.nav_focus.is_focused(window) => {
                let delta = if key == "up" { -1 } else { 1 };
                if let Some(next) = step_group(&sections(self.usage), self.group, delta) {
                    self.switch_to(next, window, cx);
                }
            }
            _ => return,
        }
        cx.stop_propagation();
    }

    /// Keys the page handles first: a shortcut being bound.
    fn page_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.group == SHORTCUTS_GROUP {
            return self.shortcut_key(event, window, cx);
        }
        false
    }

    // --- drawing ---

    fn page(&mut self, palette: &Palette, window: &mut Window, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let mut out = Vec::new();
        if self.failed {
            out.push(widgets::note(t("The settings database could not be opened."), palette).into_any_element());
            return out;
        }
        if !self.loaded {
            return out;
        }
        if self.only.is_none() {
            let (_, description) = page_info(self.group);
            let description = (!description.is_empty()).then(|| t_owned(description));
            let header = widgets::page_header(t_owned(self.group), description, palette);
            out.push(header.when(self.peek.is_some(), |s| s.opacity(0.)).into_any_element());
        }
        let page = match self.group {
            SUPPORT_GROUP => self.render_support(palette, window, cx),
            RECEIVER_GROUP => self.render_receiver(palette, window, cx),
            SHARING_GROUP => self.render_sharing(palette, window, cx),
            NETWORK_RECEIVERS_GROUP => self.render_network_receivers(palette, window, cx),
            SYNC_GROUP => self.render_sync(palette, window, cx),
            WHATS_NEW_GROUP => self.render_whats_new(palette, window, cx),
            UPDATES_GROUP => self.render_updates(palette, window, cx),
            ABOUT_GROUP => self.render_about(palette, window, cx),
            RESET_GROUP => self.render_reset(palette, window, cx),
            BACKUP_GROUP => self.render_backup(palette, window, cx),
            SATELLITE_GROUP => self.render_satellites(palette, window, cx),
            SEARCH_GROUP => self.render_search(palette, window, cx),
            TKGS_GROUP => self.render_tkgs(palette, window, cx),
            IPTV_GROUP => self.render_iptv(palette, window, cx),
            YOUTUBE_GROUP => self.render_youtube(palette, window, cx),
            schema::VOD => self.render_vod(palette, window, cx),
            MANUAL_IPTV_GROUP => self.render_manual_iptv(palette, window, cx),
            IPTV_GROUPS_GROUP => self.render_iptv_groups(palette, window, cx),
            IPTV_HIDDEN_GROUP => self.render_iptv_hidden(palette, window, cx),
            SHORTCUTS_GROUP => self.render_shortcuts(palette, window, cx),
            group => {
                let mut rows = self.render_generic(group, palette, window, cx);
                if group == schema::GENERAL && self.only.is_none() {
                    rows.extend(self.render_general(palette, window, cx));
                }
                rows
            }
        };
        out.extend(page);
        out
    }

    fn nav_search_focused(&self, window: &Window, cx: &Context<Self>) -> bool {
        self.nav_search.as_ref().is_some_and(|(input, _)| input.read(cx).is_focused(window))
    }

    fn clear_nav_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.nav_query.clear();
        if let Some((input, _)) = &self.nav_search {
            input.update(cx, |input, cx| input.set_text("", cx));
        }
        window.focus(&self.nav_focus);
        cx.notify();
    }

    /// The filter field above the list, created on first draw.
    fn nav_search_input(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Entity<TextInput> {
        if let Some((input, _)) = &self.nav_search {
            return input.clone();
        }
        let selection = crate::app::glass::selection();
        let input = cx.new(|cx| {
            let mut input = TextInput::new(window, cx).with_placeholder(t("Search settings")).max_chars(60);
            input.set_selection_color(selection);
            input
        });
        let subscription = cx.subscribe_in(&input, window, |view, input, event, window, cx| match event {
            TextInputEvent::Changed => {
                view.nav_query = input.read(cx).text().to_owned();
                cx.notify();
            }
            TextInputEvent::Submitted => {
                let first = filtered(&sections(view.usage), &view.nav_query).into_iter().find(|item| !item.heading);
                if let Some(item) = first {
                    view.switch_to(item.key, window, cx);
                }
            }
            TextInputEvent::Blurred => {}
        });
        self.nav_search = Some((input.clone(), subscription));
        input
    }

    /// The on-screen satellite channel as the window reports it; None with nothing on or an internet channel.
    pub fn reception(&self, cx: &App) -> Option<Reception> {
        let host = self.host.upgrade()?;
        let tv = &host.read(cx).tv;
        if tv.current.is_none() || tv.current_is_iptv() {
            return None;
        }
        let status = tv.tuner_status.as_ref();
        let (signal, quality) = super::receiver::gauges(status);
        let snr = status.filter(|s| s.locked).map(|s| s.snr_db());
        Some(Reception { signal, quality, snr })
    }

    fn focus_nav_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let input = self.nav_search_input(window, cx);
        input.read(cx).focus(window);
    }

    /// Page list column docked left: title and back button, search, sectioned pages, and the version and
    /// signal at the bottom.
    fn nav(&mut self, palette: &Palette, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let busy = self.busy;
        let search = self.nav_search_input(window, cx);
        let focused = search.read(cx).is_focused(window);
        let items = filtered(&sections(self.usage), &self.nav_query);
        let mut list = ui::scroll_column("settings-groups", &self.nav_scroll)
            .track_focus(&self.nav_focus)
            .pl(px(8.))
            .pr(px(2.))
            .pb(px(16.))
            .gap(px(2.));
        if items.is_empty() {
            list = list.child(ui::empty_state("search", t("No settings found"), palette).py(px(28.)));
        }
        for (index, item) in items.into_iter().enumerate() {
            if item.heading {
                list = list.child(
                    div()
                        .px(px(10.))
                        .pt(px(if index == 0 { 4. } else { 14. }))
                        .pb(px(4.))
                        .text_size(px(11.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(palette.text_tertiary)
                        .child(t_owned(item.key)),
                );
                continue;
            }
            let selected = item.key == self.group;
            let key = item.key;
            let (name, _) = page_info(key);
            list = list.child(
                ui::list_row(("settings-group", index), selected, palette)
                    .flex_none()
                    .h(px(36.))
                    .px(px(10.))
                    .gap(px(10.))
                    .text_size(px(13.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(if selected { palette.text } else { palette.text_secondary })
                    .child(icon(name, 15.).text_color(if selected { palette.sky } else { palette.text_tertiary }))
                    .child(div().flex_1().min_w_0().truncate().child(t_owned(item.key)))
                    .relative()
                    .child(walk::probe(format!("settings-group-{key}"), walk::Kind::Nav(key)))
                    .on_click(cx.listener(move |view, _, window, cx| {
                        window.focus(&view.nav_focus);
                        view.switch_to(key, window, cx);
                    })),
            );
        }
        let field = ui::search_frame(focused, palette)
            .id("settings-search")
            .child(icon("search", 14.).text_color(palette.text_tertiary))
            .child(div().flex_1().min_w_0().child(search.clone()))
            .when(self.nav_query.is_empty() && !focused, |s| s.child(ui::kbd("Ctrl F", palette)))
            .when(!self.nav_query.is_empty(), |s| {
                s.child(
                    ui::icon_button(
                        "settings-search-clear",
                        "x",
                        12.,
                        22.,
                        22.,
                        None,
                        palette,
                        cx.listener(|view, _, window, cx| {
                            cx.stop_propagation();
                            view.clear_nav_search(window, cx);
                        }),
                    )
                    .text_color(palette.text_secondary),
                )
            })
            .on_click(move |_, window, cx| search.read(cx).focus(window));
        let header = div()
            .flex_none()
            .px(px(12.))
            .pt(px(12.))
            .pb(px(10.))
            .flex()
            .items_center()
            .gap(px(6.))
            .child(
                ui::icon_button(
                    "settings-back",
                    "arrow-left",
                    15.,
                    28.,
                    28.,
                    Some(t("Back (Esc)").into()),
                    palette,
                    cx.listener(|view, _, window, cx| view.close(window, cx)),
                )
                .text_color(palette.text_secondary)
                .when(busy, |s| s.opacity(ui::DISABLED).cursor_default()),
            )
            .child(ui::panel_title(t("Settings")).flex_1());
        ui::side_panel(palette)
            .w(px(NAV_WIDTH))
            .flex_none()
            .h_full()
            .flex()
            .flex_col()
            .child(header)
            .child(div().flex_none().px(px(12.)).pb(px(10.)).child(field))
            .child(ui::scroll_row(list, ui::scrollbar("settings-groups-bar", &self.nav_scroll, palette)).flex_1())
            .child(self.nav_footer(palette, cx))
            .into_any_element()
    }

    /// Column footer: signal ring for the on-screen satellite channel, and the version.
    fn nav_footer(&self, palette: &Palette, cx: &App) -> AnyElement {
        let reception = self.reception(cx);
        let share = reception.as_ref().and_then(|r| r.quality).map(|q| q / 100.);
        let figure = |v: Option<f32>| v.map_or_else(|| "–".to_owned(), |v| format!("{v:.0}%"));
        let status = match &reception {
            Some(reception) => ui::tabular(div())
                .flex()
                .items_center()
                .gap(px(4.))
                .child(t("Signal"))
                .child(div().min_w(px(30.)).font_weight(FontWeight::EXTRA_BOLD).text_color(palette.text).child(figure(reception.signal)))
                .child(div().text_color(palette.text_tertiary).child("·"))
                .child(t("Quality"))
                .child(div().min_w(px(30.)).font_weight(FontWeight::EXTRA_BOLD).text_color(palette.text).child(figure(reception.quality))),
            None => div().child("Alptra TV"),
        };
        div()
            .flex_none()
            .h(px(40.))
            .px(px(14.))
            .flex()
            .items_center()
            .gap(px(9.))
            .border_t_1()
            .border_color(glass::hairline(palette))
            .text_size(px(12.))
            .text_color(palette.text_secondary)
            .child(ui::signal_ring(share, 16., 2.5, palette.sky, palette.track_strong))
            .child(status.flex_1().min_w_0().overflow_hidden().whitespace_nowrap())
            .child(
                ui::tabular(div())
                    .flex_none()
                    .text_size(px(11.))
                    .text_color(palette.text_tertiary)
                    .child(concat!("v", env!("CARGO_PKG_VERSION"))),
            )
            .into_any_element()
    }

    fn popup_layer(&mut self, palette: &Palette, window: &mut Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        let popup = self.popup.as_ref()?;
        let room = ui::menu_room(popup.at, false, window).min(px(420.));
        let card = widgets::combo_list(popup, room, palette, cx);
        Some(
            deferred(
                anchored()
                    .position(popup.at)
                    .anchor(Corner::TopLeft)
                    .snap_to_window_with_margin(px(8.))
                    .child(
                        div()
                            .id("settings-popup")
                            .occlude()
                            .on_mouse_down_out(cx.listener(|view, _, _, cx| {
                                view.popup = None;
                                cx.notify();
                            }))
                            .child(card),
                    ),
            )
            .with_priority(2)
            .into_any_element(),
        )
    }

    fn dialog_layer(&mut self, palette: &Palette, window: &mut Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        let dialog = self.dialog.as_ref()?;
        let body = match &dialog.body {
            DialogBody::Text(text) => div().text_size(px(14.)).child(text.clone()).into_any_element(),
            DialogBody::Custom(content) => {
                let content = content.clone();
                content(self, palette, window, cx)
            }
        };
        let dialog = self.dialog.as_ref()?;
        let scroll = ui::kept_scroll(SharedString::from(format!("settings-dialog-{}", dialog.title)), window, cx);
        Some(widgets::dialog_card(dialog, body, &scroll, palette, cx))
    }
}

pub fn default_value(setting: &SettingDefinition) -> SettingValue {
    use alptra_engine::catalog::settings_schema::SettingKind;
    match setting.kind {
        SettingKind::Toggle => SettingValue::Bool(setting.default.as_int() != 0),
        SettingKind::Number | SettingKind::Choice | SettingKind::UtcOffset => SettingValue::Int(setting.default.as_int()),
        _ => SettingValue::Text(setting.default.as_text()),
    }
}

impl Render for SettingsView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = self.palette(window);
        let peeking = self.peek.is_some();
        walk::begin_frame(&palette);
        let page = self.page(&palette, window, cx);
        walk::set_layer(0, walk::Area::Nav);
        let nav = (self.only.is_none()).then(|| self.nav(&palette, window, cx));
        walk::set_layer(1, walk::Area::Over);
        let popup = self.popup_layer(&palette, window, cx);
        walk::set_layer(2, walk::Area::Over);
        let dialog = self.dialog_layer(&palette, window, cx);
        let keypad = self.keypad_layer(&palette, cx);
        let clear = peeking;
        let ground = glass::backdrop(&palette);
        // Width in pixels from the last frame: a fraction of a not-yet-known width measured rows wider than drawn,
        // wrapping text onto fewer lines and making the page shorter than its rows.
        let view_width = f32::from(self.scroll.bounds().size.width);
        let page_width = if view_width > 0. { view_width.min(860.) } else { 860. };
        div()
            .id("settings")
            .key_context("Settings")
            .track_focus(&self.focus)
            .size_full()
            .flex()
            // The window's background, twice, so nothing under the page shows through the acrylic.
            .when(!clear, |s| s.bg(ground.clone()))
            // The background stays, transparent, so clicks never fall through to the window.
            .occlude()
            .font_family(crate::app::FONT)
            .text_color(palette.text)
            .on_key_down(cx.listener(Self::key_down))
            .on_mouse_move(cx.listener(|view, event, _, cx| view.slider_drag(event, cx)))
            .on_mouse_up(gpui::MouseButton::Left, cx.listener(|view, _, _, cx| view.slider_release(cx)))
            .on_mouse_down(
                gpui::MouseButton::Left,
                cx.listener(|view, _, window, cx| {
                    walk::pointer_pressed();
                    if !view.focus.contains_focused(window, cx) {
                        window.focus(&view.focus);
                    }
                }),
            )
            .child(
                div()
                    .size_full()
                    .flex()
                    .when(!clear, |s| s.bg(ground))
                    .children(nav.map(|n| div().h_full().flex_none().when(peeking, |s| s.opacity(0.)).child(n)))
                    // The scrollbar keeps its width either way, so the page never shifts sideways.
                    .child(
                        ui::scroll_row(
                            ui::scroll_column("settings-page", &self.scroll).child(
                                div()
                                    .flex_none()
                                    .mx_auto()
                                    .w(px(page_width))
                                    .px(px(36.))
                                    .pt(px(28.))
                                    .pb(px(48.))
                                    .flex()
                                    .flex_col()
                                    .gap(px(4.))
                                    .children(page),
                            ),
                            ui::scrollbar("settings-page-bar", &self.scroll, &palette).when(peeking, |s| s.opacity(0.)),
                        )
                        .flex_1()
                        .h_full(),
                    ),
            )
            .children(popup)
            .children(dialog)
            .children(keypad)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sections_follow_the_usage() {
        let both = sections(Usage::BOTH);
        assert_eq!(both.first(), Some(&GroupItem { key: APPLICATION_SECTION, heading: true }));
        assert!(both.iter().any(|i| i.key == SEARCH_GROUP));
        assert!(both.iter().any(|i| i.key == IPTV_GROUP));
        let internet = sections(Usage::INTERNET);
        assert!(!internet.iter().any(|i| i.key == SEARCH_GROUP || i.key == RECEIVER_GROUP));
        assert!(internet.iter().any(|i| i.key == NETWORK_RECEIVERS_GROUP));
        let satellite = sections(Usage::SATELLITE);
        assert!(!satellite.iter().any(|i| i.key == IPTV_GROUP || i.key == schema::VOD));
        // Unset means both.
        assert_eq!(sections(Usage(0)), both);
    }

    #[test]
    fn search_keeps_matching_pages_under_their_headings() {
        let _turn = crate::i18n::TURN.lock().unwrap_or_else(|e| e.into_inner());
        crate::i18n::set_language(crate::i18n::ENGLISH);
        let items = sections(Usage::BOTH);
        assert_eq!(filtered(&items, "  "), items);
        let found = filtered(&items, "subtitle");
        assert!(found.iter().any(|i| i.key == schema::SUBTITLES));
        assert!(found.iter().any(|i| i.key == WATCHING_SECTION && i.heading));
        assert!(!found.iter().any(|i| i.key == ABOUT_GROUP || i.key == PROGRAM_SECTION));
        // A setting's own name finds its page.
        assert!(filtered(&items, "hardware decoding").iter().any(|i| i.key == schema::PICTURE));
        assert!(filtered(&items, "no such setting anywhere").is_empty());
        for item in items.iter().filter(|i| !i.heading) {
            assert!(!page_info(item.key).1.is_empty(), "{}", item.key);
        }
    }

    #[test]
    fn stepping_skips_headings() {
        let items = sections(Usage::BOTH);
        assert_eq!(step_group(&items, SUPPORT_GROUP, 1), Some(schema::PICTURE));
        assert_eq!(step_group(&items, schema::PICTURE, -1), Some(SUPPORT_GROUP));
        assert_eq!(step_group(&items, schema::GENERAL, -1), None);
        assert_eq!(step_group(&items, ABOUT_GROUP, 1), None);
    }
}
