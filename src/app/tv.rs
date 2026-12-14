//! The main window's state: the lists, what is on, the receiver and the panels, and the threads blocking
//! work goes to so the window never waits.

use std::collections::HashMap;
use std::future::Future;
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant, SystemTime};

use alptra_engine::catalog::writer::CatalogWriter;
use alptra_engine::catalog::epg_store::EpgRecord;
use alptra_engine::daemon::{CamState, TunerDaemonClient, TunerOwnership, TunerStatus};
use alptra_engine::iptv::live_ts::LiveTransportStream;
use alptra_engine::iptv::store::IptvStore;
use alptra_player::{MediaInfo, Player};
use gpui::{App, Context, FocusHandle, Pixels, Point, UniformListScrollHandle};

use super::camd::CamdConfig;
use super::keys::ShortcutMap;
use super::logos::Logos;
use super::number_entry::NumberEntry;
use super::rows::{ListSource, ListView, Lists, Row};
use super::AlptraApp;

/// Settings the window reads from the catalog at start, with the C# defaults.
#[derive(Clone, Debug)]
pub struct Settings {
    pub open_last_channel: bool,
    pub clock_offset_minutes: i32,
    pub fallback_no_receiver: bool,
    /// A satellite channel of the mixed list goes over the internet when the dish fails it.
    pub fallback_on_failure: bool,
    /// The window takes each picture's shape; otherwise it keeps a 16:9 frame.
    pub window_follows_picture: bool,
    /// The window eases into a new shape rather than jumping.
    pub animate_window_shape: bool,
    /// Settings › Interface size, 80 to 200; 130 draws it as designed.
    pub font_scale: i32,
    /// Settings › Panel transparency, 0 to 90.
    pub transparency: i32,
    pub blank_on_switch: bool,
    pub channel_transition: i32,
    pub channel_transition_speed: i32,
    pub ambient_light: bool,
    pub ambient_dim: i32,
    pub copyright_mode: bool,
    /// A moving pointer brings the bar up over the picture; otherwise only a click on the picture does.
    pub controls_on_pointer_move: bool,
    pub hardware_decoding: bool,
    pub aspect: i32,
    pub volume: i32,
    pub muted: bool,
    pub panel_width: f32,
    pub subtitle_style: super::subtitle_style::SubtitleStyle,
    pub audio_languages: Vec<String>,
    pub subtitle_languages: Vec<String>,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            open_last_channel: true,
            clock_offset_minutes: 180,
            fallback_no_receiver: true,
            fallback_on_failure: true,
            window_follows_picture: true,
            animate_window_shape: true,
            font_scale: 130,
            transparency: 20,
            blank_on_switch: false,
            channel_transition: 1,
            channel_transition_speed: 1,
            ambient_light: true,
            ambient_dim: 0,
            copyright_mode: false,
            controls_on_pointer_move: true,
            hardware_decoding: true,
            aspect: 1,
            volume: 100,
            muted: false,
            panel_width: DEFAULT_PANEL_WIDTH,
            subtitle_style: Default::default(),
            audio_languages: Vec::new(),
            subtitle_languages: Vec::new(),
        }
    }
}

pub const DEFAULT_PANEL_WIDTH: f32 = 26.0;

/// What the window learns from the stores before the first list is shown.
pub struct Startup {
    pub settings: Settings,
    pub source: ListSource,
    pub custom_list: i64,
    pub view: ListView,
    pub last_channel: String,
    pub sound_leads: HashMap<u16, i32>,
    pub shortcuts: ShortcutMap,
}

/// The player on screen and the number its events carry.
pub struct Playing {
    pub player: Player,
    pub serial: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Severity {
    Informational,
    Warning,
    Error,
}

pub struct Notice {
    pub text: String,
    pub severity: Severity,
    pub stay: bool,
    pub serial: u64,
    /// A button on the note: its label and what it opens.
    pub action: Option<(String, NoticeAction)>,
}

/// What a note's button does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NoticeAction {
    Settings(&'static str),
}

/// The number card over the picture.
pub struct EntryCard {
    pub digits: String,
    pub rest: String,
    pub name: String,
}

/// Which pop-up menu is open, and where.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MenuKind {
    More,
    Tracks,
    Lists,
    Filters,
    /// The categories or internet groups, from the chip under the kinds.
    Groups,
    Channel,
    NumberPad,
    Quality,
    MultiView,
    /// The gear's menu in the title bar.
    App,
    /// Pages of a channel's menu: its lists, its categories, watching it over the internet, its internet source.
    ChannelLists,
    ChannelCategories,
    ChannelInternet,
    ChannelSource,
    /// Pages of the filters: the internet channels' countries and languages.
    Countries,
    Languages,
}

#[derive(Clone, Copy, Debug)]
pub struct OpenMenu {
    pub kind: MenuKind,
    pub at: Point<Pixels>,
}

/// The banner's lines and the programme's progress.
#[derive(Clone, Debug, Default)]
pub struct Banner {
    pub now: String,
    pub next: String,
    pub progress: Option<f32>,
}

pub struct Tv {
    pub store_writes: mpsc::Sender<Box<dyn FnOnce() + Send>>,
    pub loaded: bool,
    pub lists: Rc<Lists>,
    pub source: ListSource,
    pub custom_list: i64,
    pub view: ListView,
    pub visible: Rc<Vec<Row>>,
    pub selected: Option<String>,
    pub scroll: UniformListScrollHandle,
    pub chips: super::channel_list::ChipCache,
    pub search_open: bool,
    /// The search's own keyboard, up, with the column and row under its highlight.
    pub keyboard: Option<(usize, usize)>,
    pub focus: FocusHandle,
    pub search_focus: FocusHandle,
    /// The title bar's search: what is typed, the result picked with the arrows, the field's keyboard and place.
    pub quick_text: String,
    pub quick_selected: usize,
    /// The list's scroll, and the row it was last brought to.
    pub quick_scroll: gpui::ScrollHandle,
    pub quick_shown: Option<usize>,
    /// The field, made the first time the title bar is drawn.
    pub quick_input: Option<(gpui::Entity<super::text_input::TextInput>, gpui::Subscription)>,
    pub quick_spot: super::ui::Spot,
    /// The country or language page's search field and what is typed in it.
    pub metadata_input: Option<(gpui::Entity<super::text_input::TextInput>, gpui::Subscription)>,
    pub metadata_query: String,
    /// The channel list narrowed to one language, chosen in the title bar's search; not kept between runs.
    pub language: Option<String>,
    pub sidebar_visible: bool,
    pub overlay_list: bool,
    pub panel_width: f32,
    pub grip: Option<(f32, f32)>,
    pub settings: Settings,
    pub sound_leads: HashMap<u16, i32>,
    pub last_channel: String,
    pub resume_when_shown: bool,
    pub resumed: bool,

    pub current: Option<Row>,
    /// The satellite channel on screen is watched from its internet source.
    pub use_backup: bool,
    pub generation: Arc<AtomicU64>,
    pub opening: bool,
    pub hold_panel: bool,
    pub stage_text: String,
    pub status_text: String,
    pub stage_percent: i32,
    pub picture_ready: bool,
    /// The last channel's frame, kept still on the stage until the next one's comes.
    pub still_frame: bool,
    /// The change of channel being shown, and where the picture was last drawn on the stage.
    pub switch: Option<super::transition::Switch>,
    pub picture_box: Option<(f32, f32, f32, f32)>,
    pub stage_size: Option<(f32, f32)>,
    pub player: Option<Playing>,
    pub player_serial: u64,
    pub live: Option<Arc<LiveTransportStream>>,
    pub live_follow: super::iptv_live::LiveFollow,
    pub paused: bool,
    pub media: Option<MediaInfo>,
    pub audio_track: Option<i32>,
    pub iptv_retried: u64,
    pub last_switch: Option<Instant>,
    pub stream_ready: bool,
    /// Why a scrambled channel shows no picture, once said.
    pub scrambled: Option<String>,
    pub artwork: usize,
    /// The shape the picture was last fitted to, kept while the next stream's is not known.
    pub last_shape: f32,
    pub received_kbps: f64,
    /// Since when nothing has used the receiver while the window is away.
    pub receiver_idle_since: Option<std::time::Instant>,
    /// The receiver's program was closed for being unused; it is started again when wanted.
    pub receiver_rested: bool,
    /// What the picture and the played sound carry, as the player measures them.
    pub video_kbps: u32,
    pub audio_kbps: u32,
    pub buffered_ms: u64,

    pub ownership: Option<TunerOwnership>,
    pub daemon: Option<Arc<TunerDaemonClient>>,
    /// The carrier was let go for an internet channel; the next tune takes it again.
    pub carrier_let: bool,
    pub receiver_starting: bool,
    pub receiver_text: String,
    pub receiver_busy: bool,
    pub tuner_status: Option<TunerStatus>,
    pub camd: Option<CamdConfig>,
    pub camd_read: bool,
    pub camd_stamp: Option<SystemTime>,
    pub cam_state: CamState,
    pub live_teletext: bool,
    pub epg_pending: Vec<EpgRecord>,
    pub epg_flush_queued: bool,
    pub status_ticking: bool,
    pub guide_ticks: u32,
    pub satellite_names: HashMap<i32, String>,

    pub banner: Banner,
    pub controls_visible: bool,
    /// The control bar's button the keys have highlighted.
    pub dock_cursor: Option<gpui::SharedString>,
    /// The list header's button the keys have highlighted.
    pub header_cursor: Option<gpui::SharedString>,
    /// The open menu's entry the keys have highlighted, and the submenu's.
    pub menu_cursor: Option<usize>,
    pub menu_sub_cursor: Option<usize>,
    /// The keys moved the menu's highlight: its rows scroll to it as they are drawn next.
    pub menu_follow: bool,
    pub controls_serial: u64,
    pub pointer_on_bar: bool,
    /// The docked bar is one row with a video's own buttons in little room: everything in it sits closer.
    pub dock_tight: bool,
    /// The docked controls' groups as last drawn, wide.
    pub dock_parts: std::rc::Rc<std::cell::Cell<[f32; 3]>>,
    /// The width the controls took when last drawn spaced out.
    pub dock_wide_need: f32,
    /// How much narrower the controls are closed up, learned as they close up.
    pub dock_saving: Option<f32>,
    /// The docked bar is in two rows: the title's row leaves room for the badges.
    pub dock_two_rows: bool,
    pub entry: NumberEntry,
    pub entry_card: Option<EntryCard>,
    pub entry_serial: u64,
    pub notice: Option<Notice>,
    pub notice_serial: u64,
    pub menu: Option<OpenMenu>,
    /// The menu a press outside just closed, and when.
    pub menu_dismissed: Option<(MenuKind, Instant)>,
    pub menu_row: Option<Row>,
    /// The quality menu's submenu beside it: the pictures of this height.
    pub menu_sub: Option<i32>,
    /// Where the open menu and its submenu were drawn, for placing the submenu and for presses on it.
    pub menu_bounds: std::rc::Rc<std::cell::Cell<Option<gpui::Bounds<gpui::Pixels>>>>,
    pub menu_sub_bounds: std::rc::Rc<std::cell::Cell<Option<gpui::Bounds<gpui::Pixels>>>>,
    /// What the channel menu's page shows.
    pub menu_page: super::list_menus::ChannelPage,
    /// Satellite channels of a combined list put on the internet by hand, until watched from the dish again.
    pub backup_chosen: std::collections::HashSet<String>,
    pub last_pointer_move: Instant,
    pub cursor_hidden: bool,
    pub logos: Logos,
    pub shortcuts: ShortcutMap,
    pub volume_serial: u64,
    pub was_fullscreen: bool,
}

impl Tv {
    pub fn new(cx: &mut App) -> Self {
        start_spawner();
        let (store_writes, jobs) = mpsc::channel::<Box<dyn FnOnce() + Send>>();
        // One thread for every write, so they land in the order they were asked for.
        crate::app::tv::detach("store-writes", move || {
            for job in jobs {
                job();
            }
        });
        let seed = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).map_or(0, |d| d.subsec_nanos());
        Self {
            store_writes,
            loaded: false,
            lists: Rc::new(Lists::default()),
            source: ListSource::Satellite,
            custom_list: 0,
            view: ListView::default(),
            visible: Rc::new(Vec::new()),
            selected: None,
            scroll: UniformListScrollHandle::new(),
            chips: Default::default(),
            search_open: false,
            keyboard: None,
            focus: cx.focus_handle(),
            search_focus: cx.focus_handle(),
            quick_text: String::new(),
            quick_selected: 0,
            quick_scroll: Default::default(),
            quick_shown: None,
            quick_input: None,
            quick_spot: Default::default(),
            metadata_input: None,
            metadata_query: String::new(),
            language: None,
            sidebar_visible: true,
            overlay_list: false,
            panel_width: DEFAULT_PANEL_WIDTH,
            grip: None,
            settings: Settings::default(),
            sound_leads: HashMap::new(),
            last_channel: String::new(),
            resume_when_shown: false,
            resumed: false,
            current: None,
            use_backup: false,
            generation: Arc::new(AtomicU64::new(0)),
            opening: false,
            hold_panel: false,
            stage_text: String::new(),
            status_text: String::new(),
            stage_percent: 0,
            picture_ready: false,
            still_frame: false,
            switch: None,
            picture_box: None,
            stage_size: None,
            player: None,
            player_serial: 0,
            live: None,
            live_follow: Default::default(),
            paused: false,
            media: None,
            audio_track: None,
            iptv_retried: 0,
            last_switch: None,
            stream_ready: false,
            scrambled: None,
            artwork: seed as usize % 3,
            last_shape: 16.0 / 9.0,
            received_kbps: 0.0,
            receiver_idle_since: None,
            receiver_rested: false,
            video_kbps: 0,
            audio_kbps: 0,
            buffered_ms: 0,
            ownership: None,
            daemon: None,
            carrier_let: false,
            receiver_starting: false,
            receiver_text: "Receiver idle".into(),
            receiver_busy: false,
            tuner_status: None,
            camd: None,
            camd_read: false,
            camd_stamp: None,
            cam_state: CamState::Off,
            live_teletext: false,
            epg_pending: Vec::new(),
            epg_flush_queued: false,
            status_ticking: false,
            guide_ticks: 0,
            satellite_names: HashMap::new(),
            banner: Banner::default(),
            controls_visible: false,
            dock_cursor: None,
            header_cursor: None,
            menu_cursor: None,
            menu_sub_cursor: None,
            menu_follow: false,
            controls_serial: 0,
            pointer_on_bar: false,
            dock_tight: false,
            dock_parts: Default::default(),
            dock_wide_need: 0.,
            dock_saving: None,
            dock_two_rows: false,
            entry: NumberEntry::default(),
            entry_card: None,
            entry_serial: 0,
            notice: None,
            notice_serial: 0,
            menu: None,
            menu_dismissed: None,
            menu_row: None,
            menu_sub: None,
            menu_bounds: Default::default(),
            menu_sub_bounds: Default::default(),
            menu_page: Default::default(),
            backup_chosen: Default::default(),
            last_pointer_move: Instant::now(),
            cursor_hidden: false,
            logos: Logos::new(),
            shortcuts: ShortcutMap::default(),
            volume_serial: 0,
            was_fullscreen: false,
        }
    }

    pub fn generation(&self) -> u64 {
        self.generation.load(Ordering::SeqCst)
    }

    pub fn next_generation(&self) -> u64 {
        self.generation.fetch_add(1, Ordering::SeqCst) + 1
    }

    /// The rows of the list shown, before the filter.
    pub fn all(&self) -> &[Row] {
        self.lists.rows(self.source)
    }

    pub fn current_is_iptv(&self) -> bool {
        self.current.as_ref().is_some_and(|row| row.is_iptv() || self.use_backup)
    }

    /// What plays over the internet for the channel on screen.
    pub fn current_internet(&self) -> Option<&alptra_engine::iptv::IptvChannel> {
        let row = self.current.as_ref()?;
        row.iptv.as_ref().or(if self.use_backup { row.backup.as_ref() } else { None })
    }

    pub fn playing(&self) -> bool {
        self.player.as_ref().is_some_and(|p| {
            matches!(p.player.state(), alptra_player::State::Playing | alptra_player::State::Paused)
        })
    }

    /// Writes on the store thread, in order.
    pub fn write(&self, job: impl FnOnce() -> anyhow::Result<()> + Send + 'static, what: &'static str) {
        let _ = self.store_writes.send(Box::new(move || {
            if let Err(e) = job() {
                log::warn!("{what} failed: {e}");
            }
        }));
    }

    pub fn save_setting(&self, key: &'static str, value: i32) {
        self.write(move || CatalogWriter::open(None)?.set_int(key, value), "saving a setting");
    }

    pub fn save_iptv_text(&self, key: &'static str, value: String) {
        self.write(move || IptvStore::open(None)?.set_text(key, &value), "saving to the internet store");
    }

    /// The country and language filters, under the keys the C# window keeps them in.
    pub fn save_metadata_filters(&self) {
        let (countries, languages) = (ListView::write_set(&self.view.countries), ListView::write_set(&self.view.languages));
        self.write(
            move || {
                let store = IptvStore::open(None)?;
                store.set_text(ListView::COUNTRIES_KEY, &countries)?;
                store.set_text(ListView::LANGUAGES_KEY, &languages)?;
                store.set_text(ListView::OLD_COUNTRY_KEY, "*")
            },
            "saving the country and language filters",
        );
    }

    pub fn save_iptv_int(&self, key: &'static str, value: i32) {
        self.write(move || IptvStore::open(None)?.set_int(key, value), "saving to the internet store");
    }
}

type Detached = (String, Box<dyn FnOnce() + Send>);

/// Creates the threads asked for by the window. Creating one can block for seconds (a first run being
/// scanned, for one), which must not stop the window.
fn spawner() -> &'static mpsc::Sender<Detached> {
    static SPAWNER: std::sync::OnceLock<mpsc::Sender<Detached>> = std::sync::OnceLock::new();
    SPAWNER.get_or_init(|| {
        let (tx, rx) = mpsc::channel::<Detached>();
        let started = std::thread::Builder::new().name("spawner".into()).spawn(move || {
            for (name, job) in rx {
                if let Err(e) = std::thread::Builder::new().name(name).spawn(job) {
                    log::warn!("worker not started: {e}");
                }
            }
        });
        if let Err(e) = started {
            log::warn!("spawner not started: {e}");
        }
        tx
    })
}

/// Starts the thread that creates the others, before the window needs it.
pub fn start_spawner() {
    spawner();
}

/// Runs `job` on a thread of its own, created off the window's thread.
pub fn detach<T: 'static>(name: impl Into<String>, job: impl FnOnce() -> T + Send + 'static) {
    let job: Box<dyn FnOnce() + Send> = Box::new(move || {
        job();
    });
    if let Err(mpsc::SendError((name, job))) = spawner().send((name.into(), job)) {
        if let Err(e) = std::thread::Builder::new().name(name).spawn(job) {
            log::warn!("worker not started: {e}");
        }
    }
}

/// Runs blocking work on a thread of its own; the result comes back to the window.
pub fn blocking<T: Send + 'static>(job: impl FnOnce() -> T + Send + 'static) -> impl Future<Output = Option<T>> {
    let (tx, rx) = futures::channel::oneshot::channel();
    detach("tv-work", move || {
        let _ = tx.send(job());
    });
    async move { rx.await.ok() }
}

/// Blocking work whose result is handed to the window when it is done.
pub fn work<T: Send + 'static>(
    cx: &mut Context<AlptraApp>,
    job: impl FnOnce() -> T + Send + 'static,
    done: impl FnOnce(&mut AlptraApp, T, &mut Context<AlptraApp>) + 'static,
) {
    let result = blocking(job);
    cx.spawn(async move |this, cx| {
        if let Some(value) = result.await {
            let _ = this.update(cx, |app, cx| done(app, value, cx));
        }
    })
    .detach();
}

/// Runs `then` on the window after a wait.
pub fn after(
    cx: &mut Context<AlptraApp>,
    wait: Duration,
    then: impl FnOnce(&mut AlptraApp, &mut Context<AlptraApp>) + 'static,
) {
    cx.spawn(async move |this, cx| {
        cx.background_executor().timer(wait).await;
        let _ = this.update(cx, |app, cx| then(app, cx));
    })
    .detach();
}

/// Reads what the window needs from the stores before its first list.
pub fn read_startup() -> Startup {
    use alptra_engine::catalog::ChannelCatalog;
    use alptra_engine::iptv::store::IptvKeys;

    let mut settings = Settings::default();
    if let Ok(catalog) = ChannelCatalog::open(None) {
        settings = Settings {
            open_last_channel: catalog.setting_int("open_last_channel", 1) != 0,
            clock_offset_minutes: catalog.setting_int("timezone_offset_minutes", 180),
            fallback_no_receiver: catalog.setting_int("fallback_no_receiver", 1) != 0,
            fallback_on_failure: catalog.setting_int("fallback_on_failure", 1) != 0,
            window_follows_picture: catalog.setting_int("window_follows_picture", 1) != 0,
            animate_window_shape: catalog.setting_int("animate_window_shape", 1) != 0,
            font_scale: catalog.setting_int("font_scale", 130),
            transparency: catalog.setting_int("transparency", 20),
            blank_on_switch: catalog.setting_int("blank_on_switch", 0) != 0,
            channel_transition: catalog.setting_int("channel_transition", 1).clamp(0, 5),
            channel_transition_speed: catalog.setting_int("channel_transition_speed", 1).clamp(0, 2),
            ambient_light: catalog.setting_int("ambient_light", 1) != 0,
            ambient_dim: catalog.setting_int("ambient_dim", 0).clamp(0, 90),
            copyright_mode: catalog.setting_int(super::copyright::SETTING_KEY, 0) != 0,
            controls_on_pointer_move: catalog.setting_int("full_screen_controls", 0) == 0,
            hardware_decoding: catalog.setting_int("hwdec_mode", 0) != 3,
            aspect: catalog.setting_int("video_aspect", 1).clamp(0, 5),
            volume: catalog.setting_int("volume", 100).clamp(0, 100),
            muted: catalog.setting_int("muted", 0) != 0,
            panel_width: catalog.setting_int("panel_width", DEFAULT_PANEL_WIDTH as i32).clamp(15, 50) as f32,
            ..Settings::default()
        };
    }
    settings.subtitle_style = super::subtitles::read_style();
    (settings.audio_languages, settings.subtitle_languages) = super::subtitles::read_languages();
    let mut source = ListSource::Satellite;
    let mut custom_list = 0;
    let mut view = ListView::default();
    let mut last_channel = String::new();
    let mut sound_leads = HashMap::new();
    if let Ok(store) = IptvStore::open(None) {
        source = ListSource::from_setting(store.get_int("show_iptv", 0).unwrap_or(0));
        custom_list = store.get_int("custom_list", 0).unwrap_or(0) as i64;
        if let Some(read) =
            store.get_text(ListView::KEY, "").ok().filter(|s| !s.is_empty()).and_then(|s| ListView::from_json(&s))
        {
            view = read;
        }
        const MISSING: &str = "\0";
        match store.get_text(ListView::COUNTRIES_KEY, MISSING).unwrap_or_else(|_| MISSING.into()) {
            text if text == MISSING => {
                let old = store.get_text(ListView::OLD_COUNTRY_KEY, "*").unwrap_or_default();
                if !old.is_empty() && old != "*" {
                    view.countries.insert(old);
                }
            }
            text => view.countries = ListView::read_set(&text),
        }
        view.languages = ListView::read_set(&store.get_text(ListView::LANGUAGES_KEY, "").unwrap_or_default());
        last_channel = store.get_text("last_channel_key", "").unwrap_or_default();
        sound_leads = parse_sound_leads(&store.get_text(IptvKeys::SOUND_LEAD, "").unwrap_or_default());
    }
    Startup {
        settings,
        source,
        custom_list,
        view,
        last_channel,
        sound_leads,
        shortcuts: ShortcutMap::load(),
    }
}

pub const SOUND_LEAD_CEILING: i32 = 10_000;

/// "sid=ms;sid=ms", as the C# window keeps what each channel needs held for its sound.
pub fn parse_sound_leads(text: &str) -> HashMap<u16, i32> {
    text.split(';')
        .filter_map(|entry| {
            let (sid, ms) = entry.split_once('=')?;
            let sid: u16 = sid.trim().parse().ok()?;
            let ms: i32 = ms.trim().parse().ok().filter(|ms| *ms > 0)?;
            Some((sid, ms.min(SOUND_LEAD_CEILING)))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sound_leads_are_read() {
        let leads = parse_sound_leads("12=4000;3=99999;bad;7=0;8=x");
        assert_eq!(leads.get(&12), Some(&4000));
        assert_eq!(leads.get(&3), Some(&SOUND_LEAD_CEILING));
        assert_eq!(leads.len(), 2);
    }
}
