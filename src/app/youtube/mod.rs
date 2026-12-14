//! YouTube playlist, live and film channels: scheduled playback with quality, audio and timeline controls.

mod clock;
mod controls;
mod handover;
mod live;
mod media;
mod movie;
mod overlay;
mod playlist;
mod robot;
mod settings;
mod sponsor;
mod subtitles;
mod warm;

use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Once};
use std::time::{Duration, Instant};

use alptra_engine::iptv::store::{IptvStore, MovieChannelState, YoutubeChannelState};
use alptra_engine::iptv::youtube::{self, YoutubeMedia, YoutubeStartPicture, YoutubeVideo};
use alptra_engine::iptv::{movie_channel_client, IptvChannel};
use alptra_player::{Event, Options, Player};
use gpui::{Context, Image};

use super::seek::SeekOwner;
use super::tv::{self, Playing};
use super::AlptraApp;

pub use controls::MenuChoice;
pub use media::MediaError;

/// Transition between videos, from the channel change setting.
pub const EFFECT_OFF: i32 = 0;
pub const EFFECT_CROSSFADE: i32 = 1;

/// Poll interval of the playlist, film and transition logic.
const TICK: Duration = Duration::from_millis(100);

type MediaWaiter = Box<dyn FnOnce(&mut AlptraApp, Result<YoutubeMedia, MediaError>, &mut Context<AlptraApp>)>;

/// A video's stream URLs, pending or resolved.
enum Asked {
    Waiting(u64, Vec<MediaWaiter>),
    Ready(Box<YoutubeMedia>),
}

/// The on-screen playlist channel, its switch generation and the video it plays.
#[derive(Clone)]
pub struct OnAir {
    pub playlist_id: String,
    pub channel: IptvChannel,
    pub state: Rc<YoutubeChannelState>,
    pub generation: u64,
    pub index: usize,
    pub video_id: String,
    pub height: i32,
    pub picture: Option<YoutubeStartPicture>,
    pub used_account: bool,
}

impl OnAir {
    pub fn video(&self) -> &YoutubeVideo {
        &self.state.videos[self.index]
    }
}

/// The on-screen film channel.
#[derive(Clone)]
pub struct MovieOnAir {
    pub channel_id: String,
    pub channel: IptvChannel,
    pub state: Rc<MovieChannelState>,
    pub generation: u64,
    pub index: usize,
    pub item_id: String,
}

/// A paused off-screen player for the next video or a higher-quality stream of the current one.
pub struct Hidden {
    pub player: Player,
    pub media: YoutubeMedia,
}

#[derive(Default)]
pub struct Youtube {
    /// Stream URLs by video, cached for a while; the next one is fetched before it is due.
    asked: HashMap<String, Asked>,
    asked_serial: u64,
    /// Videos that failed to play this run; the schedule skips them.
    refused: HashSet<String>,
    /// While YouTube is taken to be rate-limiting this connection: no extra requests.
    limited_until: Option<Instant>,

    pub on_air: Option<OnAir>,
    opening: Option<playlist::Opening>,
    /// Switch generation a video is being resolved and opened in.
    opening_switch: Option<u64>,
    /// Switch generation whose channel was given up with a message.
    gave_up: Option<u64>,
    changing_video: bool,
    clock: clock::Clock,

    /// A stall lowers this for the rest of the visit; selecting the channel again retries the best.
    automatic_max_height: i32,
    automatic_playlist: Option<String>,
    played_at: Option<Instant>,
    quality_changed_at: Option<Instant>,
    seeked_at: Option<Instant>,
    dry: Option<(String, Instant)>,
    /// Height chosen on the bar (zero for YouTube's auto choice) and the codec chosen with it.
    height_choice: i32,
    codec_choice: Option<String>,
    /// Audio language chosen from the menu for this playlist; None follows the settings.
    audio_choice: Option<String>,
    tracks_playlist: Option<String>,
    preferred_audio: Vec<String>,
    subtitles: subtitles::YoutubeSubtitles,
    effect: i32,

    handover: handover::Handover,
    sponsor: sponsor::Sponsor,
    controls: controls::Controls,
    thumbnails: HashMap<String, Option<Arc<Image>>>,
    up_next: Option<overlay::UpNext>,
    /// Picture width when last drawn: a narrow one has no room for the card.
    picture_width: f32,

    pub movie: Option<MovieOnAir>,
    movie_opening: Option<movie::MovieOpening>,
    movie_clock: movie::MovieClock,
    movie_changing: bool,
    movie_refused: HashSet<String>,
    movie_healed: HashSet<String>,

    robot: robot::RobotCheck,
    warm: warm::Warm,
    dialog: Option<settings::Dialog>,
    ticking: bool,
    tick_count: u64,
}

impl Youtube {
    fn limited(&self) -> bool {
        self.limited_until.is_some_and(|until| Instant::now() < until)
    }
}

/// yt-dlp settings, read once from the stores at startup.
fn setup() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        youtube::use_data_folder();
        let files = alptra_engine::daemon::native_location::program_files();
        alptra_engine::iptv::yt_dlp::set_bundled_directory(Some(files.join("yt-dlp")));
        let tool = alptra_engine::iptv::yt_dlp::choose_directory();
        youtube::set_tool_directory(tool.or_else(alptra_engine::iptv::yt_dlp::bundled_directory));
        match IptvStore::open(None) {
            Ok(store) => {
                youtube::set_authentication(&store.get_text(youtube::AUTHENTICATION_SETTING_KEY, "").unwrap_or_default());
                let height = store.get_int(youtube::QUALITY_SETTING_KEY, 0).unwrap_or(0);
                youtube::set_maximum_height(height);
                let codec = store.get_text(youtube::CODEC_SETTING_KEY, "").unwrap_or_default();
                youtube::set_preferred_codec(&youtube::normalize_codec(Some(&codec)));
                let fallback = if height > 0 { youtube::MAXIMUM_QUALITY } else { youtube::AUTOMATIC_QUALITY };
                let mode = store.get_int(youtube::QUALITY_MODE_SETTING_KEY, fallback).unwrap_or(fallback);
                youtube::set_quality_mode(mode.clamp(youtube::AUTOMATIC_QUALITY, youtube::FIXED_QUALITY));
                let seconds = store
                    .get_int(youtube::TRANSITION_SECONDS_SETTING_KEY, youtube::DEFAULT_TRANSITION_SECONDS)
                    .unwrap_or(youtube::DEFAULT_TRANSITION_SECONDS);
                youtube::set_transition_seconds(seconds.clamp(1, 10));
                youtube::set_quick_start(store.get_int(youtube::QUICK_START_SETTING_KEY, 1).unwrap_or(1) != 0);
                use alptra_engine::iptv::pot_provider;
                pot_provider::set_enabled(store.get_int(pot_provider::ENABLED_SETTING_KEY, 1).unwrap_or(1) != 0);
                if pot_provider::enabled() && pot_provider::is_installed() {
                    crate::app::tv::detach("pot-provider", || {
                        let log: alptra_engine::iptv::yt_dlp::LogFn = Arc::new(|line: &str| log::info!("{line}"));
                        let _ = pot_provider::start(Some(&log), &AtomicBool::new(false));
                    });
                }
            }
            Err(e) => log::warn!("youtube settings could not be read: {e}"),
        }
    });
}

/// yt-dlp settings for a video opened outside the window's own channel.
pub(super) fn prepare() {
    setup();
}

/// Player options for a video with separately served audio.
pub(super) fn shape_tile_options(options: &mut Options, media: &YoutubeMedia) {
    media::shape_options(options, &media.video_url, media.audio_url.as_deref());
}

/// Per-visit settings besides the playlist: the transition and preferred audio languages.
fn read_visit_settings() -> (i32, Vec<String>) {
    use alptra_engine::catalog::ChannelCatalog;
    match ChannelCatalog::open(None) {
        Ok(catalog) => {
            let effect = catalog.setting_int("channel_transition", EFFECT_CROSSFADE);
            let languages = ["default_audio_language_code", "audio_language_2"]
                .iter()
                .map(|key| catalog.setting_text(key, ""))
                .filter(|code| !code.is_empty())
                .collect();
            (effect, languages)
        }
        Err(_) => (EFFECT_OFF, Vec::new()),
    }
}

impl AlptraApp {
    /// Opens a YouTube or film channel URL for switch generation `generation`.
    pub(super) fn open_youtube(&mut self, channel: IptvChannel, generation: u64, cx: &mut Context<Self>) {
        let url = channel.stream_url.clone();
        self.ensure_youtube_ticking(cx);
        if let Some(playlist_id) = youtube::stream_playlist(&url) {
            self.open_playlist(channel, playlist_id, generation, cx);
        } else if let Some(handle) = youtube::live_channel(&url) {
            self.open_youtube_live(channel, handle, generation, cx);
        } else if let Some(channel_id) = movie_channel_client::stream_channel(&url) {
            self.open_movie_channel(channel, channel_id, generation, cx);
        }
    }

    pub(super) fn youtube_seek(&mut self, seconds: f64, cx: &mut Context<Self>) {
        self.seek_on_demand_to(seconds, cx);
    }

    pub(super) fn youtube_seek_key(&mut self, direction: i32, held: bool, cx: &mut Context<Self>) {
        self.nudge_seek(direction, held, cx);
    }

    /// Player events for a playlist or film channel; true when handled here.
    pub(super) fn youtube_player_event(&mut self, event: &Event, cx: &mut Context<Self>) -> bool {
        if self.movie_player_event(event, cx) {
            return true;
        }
        self.playlist_player_event(event, cx)
    }

    /// Another channel opens: the playlist position is saved and everything else released.
    pub(super) fn youtube_leave(&mut self, cx: &mut Context<Self>) {
        self.leave_playlist(cx);
        self.leave_movie_channel();
        self.youtube.robot.offered = None;
        self.release_timeline(SeekOwner::Youtube);
        self.release_timeline(SeekOwner::MovieChannel);
    }

    /// Current playback position.
    pub(super) fn picture_position(&self) -> Option<f64> {
        self.tv.player.as_ref().and_then(|p| p.player.position())
    }

    /// A video's stream URLs: from memory while valid, else from YouTube (or its disk cache).
    /// Concurrent callers share one request.
    fn with_media(
        &mut self,
        video_id: &str,
        done: impl FnOnce(&mut AlptraApp, Result<YoutubeMedia, MediaError>, &mut Context<AlptraApp>) + 'static,
        cx: &mut Context<Self>,
    ) {
        match self.youtube.asked.get_mut(video_id) {
            Some(Asked::Ready(media))
                if alptra_engine::iptv::youtube_cache::still_good(media, chrono::Utc::now()) =>
            {
                let media = media.as_ref().clone();
                done(self, Ok(media), cx);
                return;
            }
            Some(Asked::Waiting(_, waiters)) => {
                waiters.push(Box::new(done));
                return;
            }
            _ => {}
        }
        self.youtube.asked_serial += 1;
        let serial = self.youtube.asked_serial;
        self.youtube.asked.insert(video_id.to_owned(), Asked::Waiting(serial, vec![Box::new(done)]));
        let id = video_id.to_owned();
        let height = self.effective_max_height();
        let fixed = youtube::quality_mode() == youtube::FIXED_QUALITY;
        let began = Instant::now();
        tv::work(
            cx,
            move || -> Result<YoutubeMedia, MediaError> {
                setup();
                youtube::resolve(&id, height, fixed, true, &AtomicBool::new(false)).map_err(|e| MediaError::from_error(&e))
            },
            {
                let id = video_id.to_owned();
                move |app: &mut AlptraApp, result: Result<YoutubeMedia, MediaError>, cx: &mut Context<AlptraApp>| {
                    match &result {
                        Ok(media) => log::info!(
                            "youtube timing: addresses of {id} in {} ms{}",
                            began.elapsed().as_millis(),
                            if media.cached { " (kept)" } else { "" }
                        ),
                        Err(e) => log::info!("youtube: {id} will not play: {}", e.spelled),
                    }
                    let waiters = match app.youtube.asked.remove(&id) {
                        Some(Asked::Waiting(s, waiters)) if s == serial => waiters,
                        Some(other) => {
                            // Requested again meanwhile: the newer request stands.
                            app.youtube.asked.insert(id.clone(), other);
                            return;
                        }
                        None => return,
                    };
                    if let Ok(media) = &result {
                        app.youtube.asked.insert(id.clone(), Asked::Ready(Box::new(media.clone())));
                    }
                    for waiter in waiters {
                        waiter(app, result.clone(), cx);
                    }
                }
            },
        );
    }

    /// URLs that failed to open: evicted from memory and disk so they are resolved again.
    fn forget_media(&mut self, video_id: &str) {
        if matches!(self.youtube.asked.get(video_id), Some(Asked::Ready(_))) {
            self.youtube.asked.remove(video_id);
        }
        let id = video_id.to_owned();
        crate::app::tv::detach("worker", move || alptra_engine::iptv::youtube_cache::forget(&id));
    }

    /// Stream URLs of the current video, if resolved.
    fn current_media(&self) -> Option<YoutubeMedia> {
        let on_air = self.youtube.on_air.as_ref()?;
        match self.youtube.asked.get(&on_air.video_id) {
            Some(Asked::Ready(media)) => Some(media.as_ref().clone()),
            _ => None,
        }
    }

    fn effective_max_height(&self) -> i32 {
        let maximum = youtube::maximum_height();
        let automatic = self.youtube.automatic_max_height;
        match youtube::quality_mode() {
            youtube::FIXED_QUALITY => maximum,
            youtube::MAXIMUM_QUALITY if automatic > 0 => if maximum > 0 { maximum.min(automatic) } else { automatic },
            youtube::MAXIMUM_QUALITY => maximum,
            _ => automatic,
        }
    }

    /// Initial audio track of a video, from the menu choice and the language settings.
    fn audio_url_for(&self, media: &YoutubeMedia) -> Option<String> {
        media::audio_track_for(media, self.youtube.audio_choice.as_deref(), &self.youtube.preferred_audio)
            .map(|track| track.url.clone())
            .or_else(|| media.audio_url.clone())
    }

    /// The player's options for a video of `channel`.
    fn media_options(&self, channel: &IptvChannel, media: &YoutubeMedia) -> Options {
        let mut internet = channel.clone();
        internet.stream_url = media.video_url.clone();
        internet.user_agent = media.user_agent.clone();
        internet.referrer.clear();
        let mut options = self.player_options(Some(&internet), false);
        let audio = self.audio_url_for(media);
        media::shape_options(&mut options, &media.video_url, audio.as_deref());
        options
    }

    /// Opens a player off screen, paused and muted, for `done`.
    fn open_hidden(
        &mut self,
        channel: &IptvChannel,
        media: YoutubeMedia,
        cx: &mut Context<Self>,
        done: impl FnOnce(&mut AlptraApp, Hidden, &mut Context<AlptraApp>) + 'static,
    ) {
        let mut options = self.media_options(channel, &media);
        options.muted = true;
        let url = media.video_url.clone();
        tv::work(
            cx,
            move || {
                let player = Player::open_with(&url, options);
                player.pause();
                player
            },
            move |app, player, cx| done(app, Hidden { player, media }, cx),
        );
    }

    /// Puts an already open player on screen; returns the one it replaces.
    fn install_player(&mut self, player: Player, cx: &mut Context<Self>) -> Option<Player> {
        self.tv.player_serial += 1;
        let serial = self.tv.player_serial;
        if let Some(events) = player.events() {
            self.pump_player_events(events, serial, cx);
        }
        self.tv.media = player.info();
        self.tv.audio_track = player.audio_track();
        let old = self.tv.player.replace(Playing { player, serial });
        self.tv.still_frame = false;
        self.tv.picture_ready = true;
        old.map(|playing| playing.player)
    }

    /// Background work while a playlist or film channel is on: clock, next video, transitions.
    fn ensure_youtube_ticking(&mut self, cx: &mut Context<Self>) {
        if self.youtube.ticking {
            return;
        }
        self.youtube.ticking = true;
        cx.spawn(async move |this, cx| loop {
            cx.background_executor().timer(TICK).await;
            let going = this.update(cx, |app, cx| app.youtube_tick(cx)).unwrap_or(false);
            if !going {
                return;
            }
        })
        .detach();
    }

    fn youtube_tick(&mut self, cx: &mut Context<Self>) -> bool {
        let generation = self.tv.generation();
        let y = &self.youtube;
        let busy = y.on_air.is_some()
            || y.opening.is_some()
            || y.opening_switch.is_some()
            || y.movie.is_some()
            || y.movie_opening.is_some()
            || y.handover.busy()
            || y.controls.ramping();
        if !busy {
            self.youtube.ticking = false;
            return false;
        }
        // The window closed or another switch began without leaving: release what was ours.
        if y.on_air.as_ref().is_some_and(|o| o.generation != generation) && y.opening_switch != Some(generation) {
            self.leave_playlist(cx);
        }
        if self.youtube.movie.as_ref().is_some_and(|m| m.generation != generation) && self.youtube.movie_opening.is_none() {
            self.leave_movie_channel();
        }
        self.youtube.tick_count += 1;
        let count = self.youtube.tick_count;
        self.step_transition(cx);
        self.step_upgrade(cx);
        self.try_start_transition(cx);
        self.step_ramp(cx);
        self.youtube_subtitles_tick(cx);
        if count.is_multiple_of(2) {
            self.sponsor_tick(cx);
            self.update_up_next(cx);
        }
        if count.is_multiple_of(10) {
            self.tick_clock();
            self.tick_movie_clock();
            self.prepare_transition_if_near_end(cx);
        }
        true
    }
}
