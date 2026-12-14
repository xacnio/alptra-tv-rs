//! Multiview: up to nine channels in tiles.
//!
//! One tuner locks one carrier, so all satellite tiles share the carrier of the first one placed; the receiver
//! streams each extra service on its own UDP port. Internet channels have no such limit. Only the chosen tile
//! is heard (others muted or quiet); with none chosen, all play.

use std::sync::atomic::AtomicBool;
use std::time::Duration;

use alptra_engine::daemon::DaemonOptions;
use alptra_engine::iptv::refresher::DEFAULT_USER_AGENT;
use alptra_engine::iptv::store::IptvStore;
use alptra_engine::iptv::{kick, twitch, youtube, youtube_channels, youtube_schedule, IptvChannel};
use alptra_player::{Event, Options, Player, State};
use gpui::{
    div, prelude::*, px, surface, AnyElement, Context, FontWeight, MouseButton, ObjectFit, SharedTexture, Window,
};

use super::rows::Row;
use super::tv::{self, blocking, Playing, Severity};
use super::glass;
use super::ui::{self, icon, MenuEntry};
use super::AlptraApp;
use crate::i18n::{f, t};
use crate::theme::Palette;

/// How many tiles the window shows at once.
pub const MAX_TILES: usize = 9;
/// What the unchosen tiles are turned down to when they are not silenced.
const QUIET_VOLUME: i32 = 12;
const TILE_SHAPE: f32 = 16. / 9.;
/// Tile players' serials, apart from the window's own.
const TILE_SERIAL_BASE: u64 = 1 << 62;
/// The receiver's extra service as a tile's player reads it.
const READ_OPTIONS: &str = "?fifo_size=1000000&overrun_nonfatal=1";

/// The carrier a satellite channel is on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Carrier {
    frequency_mhz: u32,
    polarisation: char,
    satellite_id: i32,
}

impl Carrier {
    pub fn of(row: &Row) -> Option<Self> {
        if row.is_iptv() {
            return None;
        }
        let tp = &row.satellite.as_ref()?.transponder;
        Some(Self { frequency_mhz: tp.frequency_mhz, polarisation: tp.polarisation, satellite_id: tp.satellite_id })
    }
}

/// Whether a channel can join tiles locked to `carrier`.
pub fn accepts(carrier: Option<Carrier>, row: &Row) -> bool {
    row.is_iptv() || carrier.is_none_or(|carrier| Carrier::of(row) == Some(carrier))
}

/// How many tiles stand in each row, top row first.
pub fn rows_for(count: usize) -> &'static [usize] {
    match count {
        0 | 1 => &[1],
        2 => &[2],
        3 => &[2, 1],
        4 => &[2, 2],
        5 => &[3, 2],
        6 => &[3, 3],
        7 => &[3, 3, 1],
        8 => &[3, 3, 2],
        _ => &[3, 3, 3],
    }
}

/// Where the tiles go: each the shape of a picture, as large as the space takes them, every row centred.
/// Left, top, width and height of each.
pub fn lay_out(count: usize, width: f32, height: f32) -> Vec<(f32, f32, f32, f32)> {
    if count == 0 || width <= 0. || height <= 0. {
        return Vec::new();
    }
    let rows = rows_for(count);
    let widest = rows.iter().copied().max().unwrap_or(1) as f32;
    let tile_w = (width / widest).min(height / rows.len() as f32 * TILE_SHAPE);
    let tile_h = tile_w / TILE_SHAPE;
    let mut top = (height - tile_h * rows.len() as f32) / 2.;
    let mut places = Vec::with_capacity(count);
    for &in_row in rows {
        let left = (width - tile_w * in_row as f32) / 2.;
        for column in 0..in_row {
            if places.len() == count {
                break;
            }
            places.push((left + column as f32 * tile_w, top, tile_w, tile_h));
        }
        top += tile_h;
    }
    places
}

/// The receiver's first extra service no tile has.
pub fn next_extra_slot(used: &[usize]) -> Option<usize> {
    (0..DaemonOptions::MAX_EXTRA_SERVICES).find(|slot| !used.contains(slot))
}

/// How tall a video a tile asks for: six or nine decode at once.
pub fn tile_youtube_height(tiles: usize) -> i32 {
    if tiles >= 5 { 480 } else { 720 }
}

/// A tile's sound: muted, and its level. An empty tile is never heard; muting the window mutes every tile.
pub fn tile_sound(index: usize, focus: Option<usize>, has_row: bool, quiet: bool, muted: bool, volume: i32) -> (bool, i32) {
    let heard = has_row && focus.is_none_or(|chosen| chosen == index);
    let level = if heard {
        volume
    } else if quiet {
        QUIET_VOLUME
    } else {
        0
    };
    (muted || (!heard && !quiet), level)
}

/// Which tile has the sound after one is taken off: the same tile where it is still there, else the first
/// one left with a channel. `rows` says which tiles have a channel once it is gone.
pub fn focus_after_removal(focus: Option<usize>, removed: usize, rows: &[bool]) -> Option<usize> {
    match focus {
        Some(chosen) if chosen < removed => Some(chosen),
        Some(chosen) if chosen > removed => Some(chosen - 1),
        _ => rows.iter().position(|has| *has),
    }
}

/// A tile's caption: the number before the name where there is one.
pub fn tile_label(row: &Row) -> String {
    if row.number > 0 { format!("{}  {}", row.number, row.name) } else { row.name.clone() }
}

/// One tile of the several-channel window.
pub struct Tile {
    pub id: u64,
    pub row: Option<Row>,
    /// Its own player; a borrowed tile shows the window's.
    pub player: Option<Playing>,
    /// The window's own player was moved here rather than made for this tile, and goes back with the tiles.
    pub borrowed: bool,
    /// Which of the receiver's extra services carries it.
    pub extra_slot: Option<usize>,
    pub label: String,
    /// Its player has started.
    pub picture: bool,
    /// Where a playlist tile is to start, once its video is open.
    pending_seek: Option<f64>,
    /// A failed open is said on the tile.
    trouble_on_error: bool,
}

#[derive(Default)]
pub struct MultiView {
    pub on: bool,
    pub tiles: Vec<Tile>,
    /// Which tile has the sound; none for all of them.
    pub focus: Option<usize>,
    /// The unchosen tiles are turned down rather than silenced.
    pub quiet: bool,
    carrier: Option<Carrier>,
    /// The channel the window's own player plays while it is on loan to a tile.
    lent: Option<Row>,
    /// The extra service still carried because the window took a tile's player over; let go at the next change.
    adopted_slot: Option<usize>,
    next_id: u64,
    next_serial: u64,
}

impl MultiView {
    /// The carrier the list narrows to while the tiles are up.
    pub fn carrier(&self) -> Option<Carrier> {
        if self.on { self.carrier } else { None }
    }

    /// Whether this channel can join the tiles as they stand.
    pub fn accepts(&self, row: &Row) -> bool {
        !self.on || accepts(self.carrier, row)
    }

    pub fn showing(&self) -> usize {
        self.tiles.iter().filter(|tile| tile.row.is_some()).count()
    }

    /// The chosen tile's channel, which the details under the picture show while the tiles are up.
    pub fn banner_row(&self) -> Option<&Row> {
        if !self.on {
            return None;
        }
        self.tiles.get(self.focus?)?.row.as_ref()
    }

    fn index_of(&self, id: u64) -> Option<usize> {
        self.tiles.iter().position(|tile| tile.id == id)
    }

    fn tile(&self, id: u64) -> Option<&Tile> {
        self.tiles.iter().find(|tile| tile.id == id)
    }

    fn tile_mut(&mut self, id: u64) -> Option<&mut Tile> {
        self.tiles.iter_mut().find(|tile| tile.id == id)
    }

    /// Whether this tile is still meant to show this channel: the work before it waited, and the viewer may
    /// have moved on.
    fn still_wants(&self, id: u64, key: &str) -> bool {
        self.on && self.tile(id).and_then(|tile| tile.row.as_ref()).is_some_and(|row| row.key == key)
    }

    fn new_tile(&mut self) -> Tile {
        self.next_id += 1;
        Tile {
            id: self.next_id,
            row: None,
            player: None,
            borrowed: false,
            extra_slot: None,
            label: String::new(),
            picture: false,
            pending_seek: None,
            trouble_on_error: false,
        }
    }

    fn next_serial(&mut self) -> u64 {
        self.next_serial += 1;
        TILE_SERIAL_BASE + self.next_serial
    }

    fn used_slots(&self) -> Vec<usize> {
        self.tiles.iter().filter_map(|tile| tile.extra_slot).collect()
    }
}

/// What the tiles' menu does.
#[derive(Clone, Debug)]
pub enum TileChoice {
    Toggle,
    Quiet,
    HearAll,
    TakeOff(usize),
}

fn drop_later(player: Option<Playing>) {
    if let Some(player) = player {
        crate::app::tv::detach("worker", move || drop(player));
    }
}

impl AlptraApp {
    /// Turns the tiles on or off. On, the channel already playing takes the first tile.
    pub(super) fn set_multiview(&mut self, on: bool, cx: &mut Context<Self>) {
        if on == self.multiview.on {
            return;
        }
        log::info!("multi view: {}", if on { "on" } else { "off" });
        if on {
            self.wake_receiver(cx);
        }
        if !on {
            self.stop_multiview(None, cx);
            return;
        }
        self.multiview.on = true;
        // The channel that was on carries on in the first tile: the very same player, moved across.
        if let (Some(playing), true) = (self.tv.current.clone(), self.tv.player.is_some()) {
            if let Some(index) = self.add_tile() {
                let tile = &mut self.multiview.tiles[index];
                tile.borrowed = true;
                tile.label = tile_label(&playing);
                tile.row = Some(playing.clone());
                self.multiview.lent = Some(playing.clone());
                self.multiview.focus = Some(index);
                self.multiview.carrier = Carrier::of(&playing);
                log::info!("multi view: {} carries on in tile {index}", playing.name);
                self.apply_multiview_sound();
            }
        }
        let keep = self.tv.current.as_ref().map(|row| row.key.clone());
        self.narrow_list(keep, cx);
        cx.notify();
    }

    fn add_tile(&mut self) -> Option<usize> {
        if self.multiview.tiles.len() >= MAX_TILES {
            return None;
        }
        let tile = self.multiview.new_tile();
        self.multiview.tiles.push(tile);
        Some(self.multiview.tiles.len() - 1)
    }

    /// The list again with the carrier's narrowing, the highlight kept.
    fn narrow_list(&mut self, keep: Option<String>, cx: &mut Context<Self>) {
        self.apply_filter();
        if let Some(key) = keep {
            self.select_key(&key, true);
        }
        cx.notify();
    }

    /// A channel chosen from the list goes into a tile while the tiles are up, else to the whole window.
    pub(super) fn invoke_row(&mut self, row: Row, cx: &mut Context<Self>) {
        if self.multiview.on {
            self.place_in_multiview(row, cx);
        } else {
            self.open_channel(row, "list", cx);
        }
    }

    /// Puts a channel in the first tile still empty, else in a new one.
    pub(super) fn place_in_multiview(&mut self, row: Row, cx: &mut Context<Self>) {
        if !self.multiview.on {
            return;
        }
        if !self.multiview.accepts(&row) {
            self.notify_user(
                f(
                    "{0} is on another transponder. One tuner locks one carrier, so every satellite channel shown together must share it.",
                    &[&row.name],
                ),
                Severity::Warning,
                false,
                cx,
            );
            return;
        }
        // One channel, one tile: choosing it again moves the sound to where it is.
        if let Some(already) = self.multiview.tiles.iter().position(|t| t.row.as_ref().is_some_and(|r| r.key == row.key)) {
            self.notify_user(f("{0} is already in one of the tiles.", &[&row.name]), Severity::Informational, false, cx);
            self.multiview.focus = Some(already);
            self.apply_multiview_sound();
            cx.notify();
            return;
        }
        let free = self.multiview.tiles.iter().position(|t| t.row.is_none() && !t.borrowed);
        let Some(index) = free.or_else(|| self.add_tile()) else {
            self.notify_user(
                f("{0} pictures at once is as many as the window holds. Take one off to make room.", &[&MAX_TILES]),
                Severity::Informational,
                false,
                cx,
            );
            return;
        };
        log::info!("multi view: {} into tile {index}", row.name);
        let id = {
            let tile = &mut self.multiview.tiles[index];
            tile.row = Some(row.clone());
            tile.label = tile_label(&row);
            tile.picture = false;
            tile.id
        };
        // The first satellite channel decides the carrier for all of them, and narrows the list.
        if !row.is_iptv() && self.multiview.carrier.is_none() {
            self.multiview.carrier = Carrier::of(&row);
            self.narrow_list(Some(row.key.clone()), cx);
        }
        if row.is_iptv() && self.open_platform_tile(id, &row, cx) {
            self.tile_placed(cx);
            return;
        }
        let opened = match row.iptv.clone() {
            Some(channel) => {
                self.open_tile_player(id, &row.key, channel.stream_url.clone(), internet_options(&channel), cx);
                true
            }
            None => self.open_satellite_tile(id, &row, cx),
        };
        if !opened {
            if let Some(tile) = self.multiview.tile_mut(id) {
                tile.label = f("{0}: not available here", &[&row.name]);
            }
            cx.notify();
            return;
        }
        // The first channel put on screen is the one heard, so the tiles never start silent.
        if self.multiview.focus.is_none() && self.multiview.showing() == 1 {
            self.multiview.focus = Some(index);
        }
        self.tile_placed(cx);
    }

    fn tile_placed(&mut self, cx: &mut Context<Self>) {
        self.apply_multiview_sound();
        self.show_tile_details(cx);
        cx.notify();
    }

    /// A satellite tile: the receiver carries it on an extra service of its own, the carrier tuned once.
    fn open_satellite_tile(&mut self, id: u64, row: &Row, cx: &mut Context<Self>) -> bool {
        let Some(daemon) = self.tv.daemon.clone().filter(|d| d.is_running()) else { return false };
        let Some(channel) = row.satellite.clone() else { return false };
        // Every tile after the first is already on the carrier.
        let first = !self.multiview.tiles.iter().any(|t| t.id != id && t.row.as_ref().is_some_and(|r| !r.is_iptv()));
        let tune = if first { self.resolve_tune(row) } else { None };
        let slot = match self.multiview.tile(id).and_then(|t| t.extra_slot) {
            Some(slot) => slot,
            None => match next_extra_slot(&self.multiview.used_slots()) {
                Some(slot) => slot,
                None => {
                    log::info!("multi view: the receiver has no spare service left");
                    return false;
                }
            },
        };
        if let Some(tile) = self.multiview.tile_mut(id) {
            tile.extra_slot = Some(slot);
        }
        if tune.is_some() {
            self.tv.carrier_let = false;
        }
        let url = daemon.options().extra_stream_url(slot).replace("udp://@", "udp://") + READ_OPTIONS;
        let key = row.key.clone();
        let mut options = self.tile_options();
        options.force_format = Some("mpegts".into());
        cx.spawn(async move |this, cx| {
            blocking(move || {
                if let Some(tune) = tune {
                    if let Err(e) = daemon.tune(
                        tune.lband_khz,
                        tune.symbol_rate_ksps,
                        tune.lnb_voltage,
                        tune.tone_khz,
                        tune.diseqc_port,
                        tune.diseqc_uncommitted,
                        tune.tone_burst,
                        tune.diseqc_repeat,
                    ) {
                        log::warn!("tuning for the tiles failed: {e}");
                    }
                }
                if let Err(e) = daemon.set_extra(slot, channel.service_id, channel.pmt_pid, channel.video_pid, channel.audio_pid) {
                    log::warn!("setting an extra service failed: {e}");
                }
            })
            .await;
            let _ = this.update(cx, |app, cx| app.open_tile_player(id, &key, url, options, cx));
        })
        .detach();
        true
    }

    /// A tile player's options: the same decoding as the window's, held a little longer.
    fn tile_options(&self) -> Options {
        Options {
            volume: self.tv.settings.volume as f32 / 100.0,
            muted: true,
            hardware: true,
            min_buffer: Duration::from_secs(3),
            max_buffer: Duration::from_secs(20),
            ..Default::default()
        }
    }

    /// Opens a tile's player on an address, if the tile still wants it.
    fn open_tile_player(&mut self, id: u64, key: &str, url: String, options: Options, cx: &mut Context<Self>) {
        if !self.multiview.still_wants(id, key) || self.in_background {
            return;
        }
        let key = key.to_owned();
        tv::work(
            cx,
            move || Player::open_with(&url, options),
            move |app, player, cx| {
                if !app.multiview.still_wants(id, &key) {
                    crate::app::tv::detach("worker", move || drop(player));
                    return;
                }
                let serial = app.multiview.next_serial();
                if let Some(events) = player.events() {
                    app.pump_player_events(events, serial, cx);
                }
                if let Some(tile) = app.multiview.tile_mut(id) {
                    drop_later(tile.player.replace(Playing { player, serial }));
                    tile.picture = false;
                }
                app.apply_multiview_sound();
                cx.notify();
            },
        );
    }

    /// Whether the channel is a streaming platform's, which needs its playback address resolved first.
    fn open_platform_tile(&mut self, id: u64, row: &Row, cx: &mut Context<Self>) -> bool {
        let Some(channel) = row.iptv.clone() else { return false };
        let address = channel.stream_url.clone();
        if let Some(slug) = kick::try_stream_slug(&address) {
            self.open_live_tile(id, row, "Kick", move || kick::get_channel(&slug).map(|c| c.playback_url), cx);
            return true;
        }
        if let Some(login) = twitch::try_stream_login(&address) {
            self.open_live_tile(id, row, "Twitch", move || twitch::get_channel(&login).map(|c| c.playback_url), cx);
            return true;
        }
        if let Some(playlist) = youtube::stream_playlist(&address) {
            self.open_youtube_tile(id, row, channel, Some(playlist), None, cx);
            return true;
        }
        if let Some(handle) = youtube::live_channel(&address) {
            self.open_youtube_tile(id, row, channel, None, Some(handle), cx);
            return true;
        }
        false
    }

    /// A live platform channel: its playback address asked for and opened. What goes wrong is said on the tile.
    fn open_live_tile<E: std::fmt::Display + Send + 'static>(
        &mut self,
        id: u64,
        row: &Row,
        platform: &'static str,
        lookup: impl FnOnce() -> Result<Option<String>, E> + Send + 'static,
        cx: &mut Context<Self>,
    ) {
        let (key, name) = (row.key.clone(), row.name.clone());
        let mut options = self.tile_options();
        options.force_format = Some("hls".into());
        options.format_options.push(("user_agent".into(), DEFAULT_USER_AGENT.into()));
        tv::work(cx, move || lookup().map_err(|e| e.to_string()), move |app, found, cx| {
            if !app.multiview.still_wants(id, &key) {
                return;
            }
            match found {
                Ok(Some(url)) => {
                    log::info!("multi view: tile opens {name} on {platform}");
                    app.open_tile_player(id, &key, url, options, cx);
                }
                Ok(None) => app.tile_trouble(id, f("{0} is not live", &[&name]), cx),
                Err(e) => {
                    log::info!("multi view: {platform} would not give {name}: {e}");
                    app.tile_trouble(id, f("{0} could not be opened", &[&name]), cx);
                }
            }
        });
    }

    /// A video platform's channel: a playlist channel at the point its clock has reached, or a creator's broadcast
    /// when there is one. A tile is a small picture, so it asks for a small one.
    fn open_youtube_tile(
        &mut self,
        id: u64,
        row: &Row,
        channel: IptvChannel,
        playlist: Option<String>,
        handle: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let (key, name) = (row.key.clone(), row.name.clone());
        let height = tile_youtube_height(self.multiview.tiles.len());
        enum Found {
            Media(youtube::YoutubeMedia, f64),
            Empty,
            NotLive,
        }
        tv::work(
            cx,
            move || -> Result<Found, String> {
                super::youtube::prepare();
                let cancel = AtomicBool::new(false);
                if let Some(handle) = handle {
                    let live = youtube::get_live_channel(&handle, &cancel).map_err(|e| e.to_string())?;
                    let Some(video) = live.video_id else { return Ok(Found::NotLive) };
                    let media = youtube::resolve(&video, height, false, false, &cancel).map_err(|e| e.to_string())?;
                    return Ok(Found::Media(media, 0.));
                }
                let playlist = playlist.unwrap_or_default();
                let kept = IptvStore::open(None).ok().and_then(|s| s.youtube_channel(&playlist).ok().flatten());
                let state = match kept {
                    Some(state) if !state.videos.is_empty() => state,
                    _ => youtube_channels::refresh(&playlist, None, &cancel).map_err(|e| e.to_string())?,
                };
                if state.videos.is_empty() {
                    return Ok(Found::Empty);
                }
                // The clock the whole channel runs on, so the tile is where the window would be.
                let now = chrono::Utc::now();
                let spot = youtube_schedule::locate(&state.videos, youtube_schedule::effective_epoch(&state, now), now);
                let (video, offset) = if spot.left < 3. {
                    (&state.videos[(spot.index + 1) % state.videos.len()], 0.)
                } else {
                    (&state.videos[spot.index], spot.offset)
                };
                let media = youtube::resolve(&video.id, height, false, true, &cancel).map_err(|e| e.to_string())?;
                Ok(Found::Media(media, offset))
            },
            move |app, found, cx| {
                if !app.multiview.still_wants(id, &key) {
                    return;
                }
                match found {
                    Ok(Found::Media(media, offset)) => {
                        let mut internet = channel.clone();
                        internet.stream_url = media.video_url.clone();
                        internet.user_agent = media.user_agent.clone();
                        internet.referrer.clear();
                        let mut options = internet_options(&internet);
                        options.min_buffer = Duration::from_secs(3);
                        super::youtube::shape_tile_options(&mut options, &media);
                        log::info!("multi view: tile plays {name} from {} at {offset:.0} s", media.video_id);
                        if let Some(tile) = app.multiview.tile_mut(id) {
                            tile.pending_seek = (offset > 1.).then_some(offset);
                            tile.trouble_on_error = true;
                        }
                        app.open_tile_player(id, &key, media.video_url.clone(), options, cx);
                    }
                    Ok(Found::Empty) => app.tile_trouble(id, f("{0} has no videos to play", &[&name]), cx),
                    Ok(Found::NotLive) => app.tile_trouble(id, f("{0} is not live", &[&name]), cx),
                    Err(e) => {
                        log::info!("multi view: the YouTube channel {name} failed: {e}");
                        app.tile_trouble(id, f("{0} could not be opened", &[&name]), cx);
                    }
                }
            },
        );
    }

    /// Says on the tile itself what went wrong, leaving the window's own channel alone.
    fn tile_trouble(&mut self, id: u64, what: String, cx: &mut Context<Self>) {
        if let Some(tile) = self.multiview.tile_mut(id) {
            tile.label = what;
        }
        cx.notify();
    }

    /// News from a tile's player.
    pub(super) fn tile_player_event(&mut self, serial: u64, event: Event, cx: &mut Context<Self>) {
        let Some(tile) = self.multiview.tiles.iter_mut().find(|t| t.player.as_ref().is_some_and(|p| p.serial == serial)) else {
            return;
        };
        match event {
            Event::Opened(_) => {
                if let (Some(at), Some(playing)) = (tile.pending_seek.take(), &tile.player) {
                    playing.player.seek(at);
                }
            }
            Event::State(State::Playing) if !tile.picture => {
                tile.picture = true;
                cx.notify();
            }
            Event::State(State::Error(message)) => {
                log::info!("multi view: tile {} failed: {message}", tile.id);
                if tile.trouble_on_error {
                    if let Some(row) = &tile.row {
                        tile.label = f("{0} could not be opened", &[&row.name]);
                    }
                    cx.notify();
                }
            }
            _ => {}
        }
    }

    /// Empties a tile and gives back what the receiver was carrying for it.
    fn clear_tile(&mut self, index: usize, cx: &mut Context<Self>) {
        let Some(tile) = self.multiview.tiles.get_mut(index) else { return };
        // A borrowed one is the window's own player, which goes back with the tiles.
        if !tile.borrowed {
            drop_later(tile.player.take());
        }
        if let Some(slot) = tile.extra_slot.take() {
            self.clear_extra(slot);
        }
        let tile = &mut self.multiview.tiles[index];
        tile.row = None;
        tile.label.clear();
        tile.picture = false;
        tile.pending_seek = None;
        // The carrier is only forgotten once no satellite tile is left.
        if !self.multiview.tiles.iter().any(|t| t.row.as_ref().is_some_and(|r| !r.is_iptv())) {
            self.multiview.carrier = None;
            self.narrow_list(None, cx);
        }
    }

    fn clear_extra(&self, slot: usize) {
        if let Some(daemon) = self.tv.daemon.clone().filter(|d| d.is_running()) {
            crate::app::tv::detach("worker", move || {
                if let Err(e) = daemon.set_extra(slot, 0, 0, 0, 0) {
                    log::warn!("clearing an extra service failed: {e}");
                }
            });
        }
    }

    /// A tile going away: its player stopped, or the window's handed back.
    fn release_tile(&mut self, mut tile: Tile) {
        if tile.borrowed {
            // Its tile has gone but the tiles have not: nothing shows it, so it stops.
            if self.multiview.on {
                self.drop_player();
                self.tv.picture_ready = false;
                self.multiview.lent = None;
            }
            return;
        }
        drop_later(tile.player.take());
    }

    /// Takes a channel off the screen and its tile with it. The last one going ends the tiles.
    pub(super) fn remove_from_multiview(&mut self, index: usize, cx: &mut Context<Self>) {
        if !self.multiview.on || index >= self.multiview.tiles.len() {
            return;
        }
        let going = self.multiview.tiles[index].row.clone();
        log::info!("multi view: {} off tile {index}", going.as_ref().map_or("an empty tile", |r| r.name.as_str()));
        if self.multiview.tiles.len() == 1 {
            self.stop_multiview(going, cx);
            return;
        }
        self.clear_tile(index, cx);
        let tile = self.multiview.tiles.remove(index);
        self.release_tile(tile);
        let rows: Vec<bool> = self.multiview.tiles.iter().map(|t| t.row.is_some()).collect();
        self.multiview.focus = focus_after_removal(self.multiview.focus, index, &rows);
        self.apply_multiview_sound();
        self.show_tile_details(cx);
        cx.notify();
    }

    fn remove_tile_by_id(&mut self, id: u64, cx: &mut Context<Self>) {
        if let Some(index) = self.multiview.index_of(id) {
            self.remove_from_multiview(index, cx);
        }
    }

    /// Ends the tiles and puts the window back on one channel: the chosen tile's, else the one named.
    fn stop_multiview(&mut self, back: Option<Row>, cx: &mut Context<Self>) {
        let chosen = match self.multiview.focus.filter(|f| *f < self.multiview.tiles.len()) {
            Some(index) => Some(index),
            None => self.multiview.tiles.iter().position(|t| t.row.is_some()),
        };
        let keep = chosen
            .and_then(|i| self.multiview.tiles[i].row.clone())
            .or(back)
            .or_else(|| self.multiview.lent.clone())
            .or_else(|| self.tv.current.clone());
        self.multiview.on = false;
        self.multiview.focus = None;
        self.multiview.carrier = None;
        let lent = self.multiview.lent.as_ref().zip(keep.as_ref()).is_some_and(|(lent, keep)| lent.key == keep.key);
        self.narrow_list(keep.as_ref().map(|r| r.key.clone()), cx);

        // The channel going back to the whole window plays in a tile: that player takes the window over.
        let adopted = !lent
            && chosen.is_some_and(|i| {
                let tile = &self.multiview.tiles[i];
                !tile.borrowed
                    && tile.player.is_some()
                    && tile.row.as_ref().zip(keep.as_ref()).is_some_and(|(row, keep)| row.key == keep.key)
            })
            && self.adopt_tile(chosen.unwrap_or_default(), cx);
        if let Some(keep) = keep.clone().filter(|_| !lent && !adopted) {
            log::info!("multi view: {} moves to the whole window", keep.name);
            self.open_channel(keep, "multi view", cx);
        }
        for tile in std::mem::take(&mut self.multiview.tiles) {
            self.release_tile(tile);
        }
        self.multiview.lent = None;
        self.push_volume();
        if adopted || lent {
            self.show_banner(cx);
        }
        // Release the receiver's extra services for the tiles.
        let adopted_slot = self.multiview.adopted_slot;
        if let Some(daemon) = self.tv.daemon.clone().filter(|d| d.is_running()) {
            crate::app::tv::detach("worker", move || {
                for slot in (0..DaemonOptions::MAX_EXTRA_SERVICES).filter(|s| Some(*s) != adopted_slot) {
                    if let Err(e) = daemon.set_extra(slot, 0, 0, 0, 0) {
                        log::warn!("clearing an extra service failed: {e}");
                    }
                }
            });
        }
        cx.notify();
    }

    /// A tile's player becomes the window's: nothing is opened and nothing stops. The window then reads the
    /// extra service the tile was given, kept until the next channel change.
    fn adopt_tile(&mut self, index: usize, cx: &mut Context<Self>) -> bool {
        let Some(tile) = self.multiview.tiles.get_mut(index) else { return false };
        let (Some(playing), Some(row)) = (tile.player.take(), tile.row.clone()) else { return false };
        let slot = tile.extra_slot.take();
        let started = tile.picture;
        self.leave_owned_media(cx);
        self.tv.next_generation();
        self.multiview.adopted_slot = slot;
        self.tv.media = playing.player.info();
        self.tv.audio_track = playing.player.audio_track();
        self.tv.picture_ready = started;
        let old = self.tv.player.replace(playing);
        self.drop_old_player(old);
        self.tv.still_frame = false;
        self.tv.opening = false;
        self.tv.hold_panel = false;
        self.tv.paused = false;
        self.tv.scrambled = None;
        self.tv.use_backup = false;
        self.tv.last_channel = row.key.clone();
        self.select_key(&row.key, true);
        self.tv.current = Some(row.clone());
        self.fill_banner_guide(&row, cx);
        log::info!(
            "multi view: {} takes the whole window over from its tile{}",
            row.name,
            slot.map_or(String::new(), |s| format!(" (still on the receiver's extra service {s})"))
        );
        true
    }

    fn drop_old_player(&mut self, old: Option<Playing>) {
        let live = self.tv.live.take();
        if old.is_none() && live.is_none() {
            return;
        }
        crate::app::tv::detach("worker", move || {
            if let Some(live) = live {
                live.dispose();
            }
            drop(old);
        });
    }

    /// Gives back the extra service the window has played from since it took a tile's player over.
    pub(super) fn let_adopted_slot_go(&mut self) {
        if let Some(slot) = self.multiview.adopted_slot.take() {
            self.clear_extra(slot);
        }
    }

    /// The tile that has the sound. Choosing the one already chosen lets it go, and every tile is heard.
    pub(super) fn focus_tile(&mut self, index: usize, cx: &mut Context<Self>) {
        if !self.multiview.on || index >= self.multiview.tiles.len() {
            return;
        }
        self.multiview.focus = if self.multiview.focus == Some(index) { None } else { Some(index) };
        match self.multiview.focus {
            None => log::info!("multi view: no tile chosen; all of them are heard"),
            Some(index) => log::info!("multi view: tile {index} has the sound"),
        }
        self.apply_multiview_sound();
        self.show_tile_details(cx);
        cx.notify();
    }

    /// The chosen tile's channel under the picture; with none chosen, the window's own.
    fn show_tile_details(&mut self, cx: &mut Context<Self>) {
        if let Some(row) = self.multiview.banner_row().cloned().or_else(|| self.tv.current.clone()) {
            self.fill_banner_guide(&row, cx);
        }
        self.show_banner(cx);
    }

    /// Muting the window mutes every tile; beyond that the chosen tile is heard and the rest are silenced
    /// or turned down.
    pub(super) fn apply_multiview_sound(&mut self) {
        let muted = self.tv.settings.muted || self.tv.settings.volume <= 0;
        let volume = self.tv.settings.volume;
        let (focus, quiet) = (self.multiview.focus, self.multiview.quiet);
        for (index, tile) in self.multiview.tiles.iter().enumerate() {
            let player = if tile.borrowed { self.tv.player.as_ref() } else { tile.player.as_ref() };
            let Some(playing) = player else { continue };
            let (mute, level) = tile_sound(index, focus, tile.row.is_some(), quiet, muted, volume);
            playing.player.set_muted(mute);
            playing.player.set_volume(level as f32 / 100.0);
        }
    }

    /// The window goes away: the tiles end, the chosen channel kept for when it comes back.
    pub(super) fn end_multiview_for_background(&mut self) {
        if !self.multiview.on {
            return;
        }
        let chosen = self.multiview.banner_row().cloned().or_else(|| self.multiview.tiles.iter().find_map(|t| t.row.clone()));
        self.multiview.on = false;
        self.multiview.focus = None;
        self.multiview.carrier = None;
        self.multiview.lent = None;
        for tile in std::mem::take(&mut self.multiview.tiles) {
            if !tile.borrowed {
                drop_later(tile.player);
            }
        }
        if let Some(row) = chosen {
            self.tv.current = Some(row);
        }
        self.clear_all_extras();
        self.apply_filter();
    }

    fn clear_all_extras(&mut self) {
        self.multiview.adopted_slot = None;
        if let Some(daemon) = self.tv.daemon.clone().filter(|d| d.is_running()) {
            crate::app::tv::detach("worker", move || {
                for slot in 0..DaemonOptions::MAX_EXTRA_SERVICES {
                    let _ = daemon.set_extra(slot, 0, 0, 0, 0);
                }
            });
        }
    }

    /// The tiles' players, handed over to be let go as the program ends.
    pub(super) fn take_tile_players(&mut self) -> Vec<Playing> {
        self.multiview.tiles.iter_mut().filter(|t| !t.borrowed).filter_map(|t| t.player.take()).collect()
    }

    // --- the menu ---

    pub(super) fn multiview_entries(&self) -> Vec<MenuEntry<TileChoice>> {
        let on = self.multiview.on;
        let mut entries = vec![MenuEntry::choice(t("Several channels at once"), on, TileChoice::Toggle)];
        entries.push(MenuEntry::separator());
        if !on {
            entries.push(MenuEntry::heading(t("Choose a channel to add another picture, up to nine")));
            return entries;
        }
        entries.push(MenuEntry::choice(t("Keep the other channels quietly audible"), self.multiview.quiet, TileChoice::Quiet));
        entries.push(MenuEntry::with_icon(t("Hear them all"), Some("volume-up"), TileChoice::HearAll));
        if self.multiview.showing() == 0 {
            return entries;
        }
        entries.push(MenuEntry::separator());
        for (index, tile) in self.multiview.tiles.iter().enumerate() {
            if let Some(row) = &tile.row {
                entries.push(MenuEntry::with_icon(f("Take {0} off", &[&row.name]), Some("x"), TileChoice::TakeOff(index)));
            }
        }
        entries
    }

    pub(super) fn multiview_chosen(&mut self, choice: TileChoice, cx: &mut Context<Self>) {
        match choice {
            TileChoice::Toggle => {
                let on = !self.multiview.on;
                self.set_multiview(on, cx);
            }
            TileChoice::Quiet => {
                self.multiview.quiet = !self.multiview.quiet;
                self.apply_multiview_sound();
            }
            TileChoice::HearAll => {
                self.multiview.focus = None;
                self.apply_multiview_sound();
            }
            TileChoice::TakeOff(index) => self.remove_from_multiview(index, cx),
        }
        cx.notify();
    }

    // --- the tiles on the stage ---

    /// The tiles in the space above the bar.
    pub(super) fn multiview_stage(&self, width: f32, height: f32, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let places = lay_out(self.multiview.tiles.len(), width, height);
        let weak = cx.entity().downgrade();
        // The tiles are pictures: what is drawn on them stays light whatever the theme.
        let over = Palette::picture();
        let mut stage = div().absolute().left_0().top_0().w(px(width)).h(px(height));
        let mut moving = false;
        for (index, (tile, (left, top, w, h))) in self.multiview.tiles.iter().zip(places).enumerate() {
            let player = if tile.borrowed { self.tv.player.as_ref() } else { tile.player.as_ref() };
            let ready = if tile.borrowed { self.tv.picture_ready || self.tv.still_frame } else { tile.picture };
            let picture = player.and_then(|p| p.player.surface()).filter(|_| ready);
            moving |= picture.is_some();
            let id = tile.id;
            let (choose, remove) = (weak.clone(), weak.clone());
            let chosen = self.multiview.focus == Some(index);
            let caption = (!tile.label.is_empty()).then(|| {
                // A picture chip that fits the tile; the chosen one, whose sound plays, with the speaker in sky.
                div()
                    .absolute()
                    .left(px(10.))
                    .bottom(px(10.))
                    .max_w(px((w - 24.).max(40.)))
                    .h(px(22.))
                    .px(px(8.))
                    .flex()
                    .items_center()
                    .gap(px(5.))
                    .rounded(px(ui::RADIUS_BADGE))
                    .bg(glass::picture_chip())
                    .border_1()
                    .border_color(if chosen { over.sky.opacity(0.5) } else { glass::ink(0.14) })
                    .text_size(px(11.))
                    .font_weight(FontWeight::BOLD)
                    .text_color(if chosen { over.text } else { glass::picture_text() })
                    .when(chosen, |s| s.child(icon("volume-up", 12.).text_color(over.sky)))
                    .child(div().min_w_0().truncate().child(tile.label.clone()))
            });
            let frame = div()
                .relative()
                .size_full()
                .rounded(px(ui::RADIUS_PANEL))
                .overflow_hidden()
                .bg(glass::picture_ground())
                .border_1()
                .border_color(glass::picture_edge())
                .when(chosen, |s| s.shadow(glass::glow(over.sky.opacity(0.55), 16.)))
                .when_some(picture, |s, info| {
                    if super::copyright::on() {
                        return s.child(self.blurred_picture(&info, ObjectFit::Contain, ui::RADIUS_PANEL - 1.));
                    }
                    let texture = SharedTexture { handle: info.handle, id: info.id, width: info.width, height: info.height };
                    s.child(surface(texture).size_full().object_fit(ObjectFit::Contain).rounded(px(ui::RADIUS_PANEL - 1.)))
                })
                .children(caption)
                .when(chosen, |s| {
                    s.child(div().absolute().inset_0().rounded(px(ui::RADIUS_PANEL)).border_1().border_color(over.sky.opacity(0.9)))
                });
            stage = stage.child(
                div()
                    .id(("tile", id as usize))
                    .absolute()
                    .left(px(left))
                    .top(px(top))
                    .w(px(w))
                    .h(px(h))
                    .p(px(2.))
                    .child(frame)
                    .on_click(move |event, _, cx| {
                        if event.is_right_click() {
                            return;
                        }
                        cx.stop_propagation();
                        let _ = choose.update(cx, |app, cx| {
                            if let Some(index) = app.multiview.index_of(id) {
                                app.focus_tile(index, cx);
                            }
                        });
                    })
                    .on_mouse_down(MouseButton::Right, move |_, _, cx| {
                        cx.stop_propagation();
                        let _ = remove.update(cx, |app, cx| app.remove_tile_by_id(id, cx));
                    }),
            );
        }
        if moving {
            window.request_animation_frame();
        }
        stage.into_any_element()
    }
}

/// An internet tile's reading, as the window's own player reads the channel.
fn internet_options(channel: &IptvChannel) -> Options {
    let mut options = Options { muted: true, min_buffer: Duration::from_secs(3), max_buffer: Duration::from_secs(20), ..Default::default() };
    let agent = if channel.user_agent.is_empty() { DEFAULT_USER_AGENT } else { &channel.user_agent };
    options.format_options.push(("user_agent".into(), agent.into()));
    if !channel.referrer.is_empty() {
        options.format_options.push(("referer".into(), channel.referrer.clone()));
    }
    for (key, value) in [
        ("reconnect", "1"),
        ("reconnect_streamed", "1"),
        ("reconnect_delay_max", "5"),
        ("rw_timeout", "15000000"),
        ("extension_picky", "0"),
    ] {
        options.format_options.push((key.into(), value.into()));
    }
    options
}

#[cfg(test)]
mod tests {
    use super::*;
    use alptra_engine::catalog::{Channel, Transponder};

    fn satellite(frequency: u32, polarisation: char, satellite_id: i32, sid: u16) -> Row {
        let channel = Channel {
            number: 1,
            position: 0,
            satellite_id,
            service_id: sid,
            pmt_pid: 0,
            video_pid: 0,
            audio_pid: 0,
            teletext_pid: 0,
            ca_system_id: 0,
            ca_pid: 0,
            has_video: true,
            has_audio: true,
            scrambled: false,
            favourite: false,
            categories: String::new(),
            name: format!("S{sid}"),
            transponder: Transponder { satellite_id, position: 0, frequency_mhz: frequency, symbol_rate_ksps: 27500, polarisation },
        };
        Row::from_satellite(channel)
    }

    fn internet() -> Row {
        let channel = IptvChannel { name: "Net".into(), stream_url: "http://host/a.m3u8".into(), ..Default::default() };
        Row::from_iptv(channel, 0)
    }

    #[test]
    fn rows_of_tiles() {
        assert_eq!(rows_for(1), &[1]);
        assert_eq!(rows_for(3), &[2, 1]);
        assert_eq!(rows_for(5), &[3, 2]);
        assert_eq!(rows_for(7), &[3, 3, 1]);
        assert_eq!(rows_for(9), &[3, 3, 3]);
        assert_eq!(rows_for(12), &[3, 3, 3]);
        for count in 1..=MAX_TILES {
            assert_eq!(rows_for(count).iter().sum::<usize>(), count);
        }
    }

    #[test]
    fn tiles_are_laid_out_centred() {
        // Two side by side in a wide space: the height decides, the row is centred across.
        let places = lay_out(2, 1600., 450.);
        assert_eq!(places.len(), 2);
        let (l0, t0, w0, h0) = places[0];
        assert!((w0 - 800.).abs() < 0.01 && (h0 - 450.).abs() < 0.01 && t0.abs() < 0.01 && l0.abs() < 0.01);
        assert!((places[1].0 - 800.).abs() < 0.01);
        // Three as two over one: the lone tile centred under them.
        let places = lay_out(3, 1600., 900.);
        let (_, _, w, h) = places[0];
        assert!((w - 800.).abs() < 0.01 && (h - 450.).abs() < 0.01);
        assert!((places[2].0 - 400.).abs() < 0.01 && (places[2].1 - 450.).abs() < 0.01);
        // A tall space: the width decides, the block centred down it.
        let places = lay_out(4, 800., 1000.);
        let (_, top, w, h) = places[0];
        assert!((w - 400.).abs() < 0.01 && (h - 225.).abs() < 0.01);
        assert!((top - (1000. - 450.) / 2.).abs() < 0.01);
        assert!(lay_out(0, 800., 600.).is_empty());
        assert!(lay_out(3, 0., 600.).is_empty());
    }

    #[test]
    fn extra_slots() {
        assert_eq!(next_extra_slot(&[]), Some(0));
        assert_eq!(next_extra_slot(&[0, 1, 3]), Some(2));
        let all: Vec<usize> = (0..DaemonOptions::MAX_EXTRA_SERVICES).collect();
        assert_eq!(next_extra_slot(&all), None);
    }

    #[test]
    fn sound_follows_the_chosen_tile() {
        // The chosen tile is heard, the others silenced.
        assert_eq!(tile_sound(0, Some(0), true, false, false, 80), (false, 80));
        assert_eq!(tile_sound(1, Some(0), true, false, false, 80), (true, 0));
        // Kept quietly audible.
        assert_eq!(tile_sound(1, Some(0), true, true, false, 80), (false, QUIET_VOLUME));
        // None chosen: all of them.
        assert_eq!(tile_sound(2, None, true, false, false, 80), (false, 80));
        // An empty tile never.
        assert_eq!(tile_sound(2, None, false, false, false, 80), (true, 0));
        // The window muted mutes every tile.
        assert_eq!(tile_sound(0, Some(0), true, false, true, 80), (true, 80));
    }

    #[test]
    fn the_sound_stays_with_its_tile() {
        assert_eq!(focus_after_removal(Some(3), 1, &[true, true, true]), Some(2));
        assert_eq!(focus_after_removal(Some(0), 2, &[true, true]), Some(0));
        // The tile that had it went: the first one left with a channel takes it.
        assert_eq!(focus_after_removal(Some(1), 1, &[false, true]), Some(1));
        assert_eq!(focus_after_removal(None, 0, &[false, false]), None);
    }

    #[test]
    fn one_carrier_for_the_satellite_tiles() {
        let first = satellite(11054, 'V', 1, 10);
        let carrier = Carrier::of(&first);
        assert!(carrier.is_some());
        assert!(accepts(carrier, &satellite(11054, 'V', 1, 11)));
        assert!(!accepts(carrier, &satellite(11054, 'H', 1, 12)));
        assert!(!accepts(carrier, &satellite(11054, 'V', 2, 13)));
        assert!(!accepts(carrier, &satellite(12000, 'V', 1, 14)));
        assert!(accepts(carrier, &internet()));
        assert!(accepts(None, &satellite(12000, 'H', 3, 15)));
        assert_eq!(Carrier::of(&internet()), None);
    }

    #[test]
    fn tiles_and_their_state() {
        let mut view = MultiView::default();
        assert!(view.accepts(&satellite(1, 'H', 1, 1)));
        assert_eq!(view.carrier(), None);
        view.on = true;
        view.carrier = Carrier::of(&satellite(11054, 'V', 1, 10));
        assert!(!view.accepts(&satellite(12000, 'V', 1, 14)));
        let mut tile = view.new_tile();
        tile.row = Some(satellite(11054, 'V', 1, 10));
        let id = tile.id;
        view.tiles.push(tile);
        let empty = view.new_tile();
        view.tiles.push(empty);
        assert_eq!(view.showing(), 1);
        let key = view.tiles[0].row.as_ref().unwrap().key.clone();
        assert!(view.still_wants(id, &key));
        assert!(!view.still_wants(id, "other"));
        assert_eq!(view.banner_row().map(|r| r.service_id()), None);
        view.focus = Some(0);
        assert_eq!(view.banner_row().map(|r| r.service_id()), Some(10));
        view.on = false;
        assert_eq!(view.banner_row().map(|r| r.service_id()), None);
        assert!(view.next_serial() > TILE_SERIAL_BASE);
    }

    #[test]
    fn labels_and_heights() {
        let mut row = satellite(1, 'H', 1, 5);
        row.number = 7;
        assert_eq!(tile_label(&row), "7  S5");
        row.number = 0;
        assert_eq!(tile_label(&row), "S5");
        assert_eq!(tile_youtube_height(4), 720);
        assert_eq!(tile_youtube_height(5), 480);
    }
}
