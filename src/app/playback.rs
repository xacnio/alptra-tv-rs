//! Opening a channel and playing it: satellite channels through the receiver's loopback stream, internet
//! channels through the player or read here first, the player's news, the sound and the panel's state.

use std::io::Read;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use alptra_engine::catalog::TuneParameters;
use alptra_engine::daemon::receiver::{self, ReceiverState};
use alptra_engine::daemon::{CamState, ChannelPids};
use alptra_engine::iptv::ivs_llhls::{QualitiesFn, QualityFn};
use alptra_engine::iptv::live_ts::LiveTransportStream;
use alptra_engine::iptv::refresher::DEFAULT_USER_AGENT;
use alptra_engine::iptv::{kick, movie_channel_client, twitch, youtube, IptvChannel, IptvError};
use alptra_player::{Event, Options, Player, State};
use futures::StreamExt;
use gpui::{AsyncApp, Context, WeakEntity};

use super::platform_quality::QualityNews;
use super::receiver::{apply_camd, ensure_receiver};
use super::rows::{self, Row};
use super::tv::{self, blocking, Playing, Severity};
use super::AlptraApp;
use crate::i18n::{f, t};

/// The receiver's stream as the player opens it.
pub(super) const SATELLITE_STREAM: &str = "udp://127.0.0.1:5560?fifo_size=1000000&overrun_nonfatal=1";

/// The receiver's stream on a loopback port: the main one, or an extra slot's while a client owns the carrier.
pub(super) fn satellite_stream(port: u16) -> String {
    format!("udp://127.0.0.1:{port}?fifo_size=1000000&overrun_nonfatal=1")
}
/// What an internet channel holds before it moves.
const IPTV_BUFFER_MS: u64 = 1_500;
/// The sound starts the clock, so a picture sent ahead of its sound needs no extra hold; this only absorbs jitter.
const SATELLITE_BUFFER_MS: u64 = 700;
const SATELLITE_PROBE_BYTES: &str = "1500000";
const SATELLITE_ANALYZE_US: &str = "800000";
/// How long a satellite channel may take to start before it goes over the internet.
const SATELLITE_START_BACKUP: Duration = Duration::from_secs(12);
const SCRAMBLED_GRACE: Duration = Duration::from_secs(8);
const IPTV_PROTOCOLS: &str = "http,https,tls,tcp,udp,rtp,crypto,data,httpproxy,rtmp,rtmps,rtmpt,rtmpts,mmsh,mmst,srt,rist";
const PLAYER_NOT_STARTED: &str =
    "The video player could not be started. Close every Alptra TV window and start it again.";

/// What the player is handed.
pub(super) enum Source {
    Url(String),
    Reader(Box<dyn Read + Send>),
    /// Made once the old player has let go of what it read, on the player's own thread.
    After(Box<dyn FnOnce() -> Source + Send>),
}

/// Only an HTTP address that names no other kind of media is tried as a transport stream.
pub fn may_be_transport_stream(url: &str) -> bool {
    let Ok(parsed) = url::Url::parse(url) else { return false };
    if !parsed.scheme().to_lowercase().starts_with("http") {
        return false;
    }
    let extension = extension_of(parsed.path());
    matches!(extension.as_str(), "" | ".ts" | ".mts" | ".m2ts" | ".mpegts" | ".php")
}

/// A playlist under a name FFmpeg does not take for one, such as .m3u8s.
pub fn is_odd_playlist_name(url: &str) -> bool {
    let Ok(parsed) = url::Url::parse(url) else { return false };
    let extension = extension_of(parsed.path());
    extension.starts_with(".m3u") && extension != ".m3u8" && extension != ".m3u"
}

fn extension_of(path: &str) -> String {
    let name = path.rsplit('/').next().unwrap_or("");
    match name.rfind('.') {
        Some(at) if at > 0 => name[at..].to_lowercase(),
        _ => String::new(),
    }
}

/// The everyday name of a channel count.
pub fn audio_layout(channels: u32) -> Option<&'static str> {
    match channels {
        1 => Some("Mono"),
        2 => Some("Stereo"),
        6 => Some("5.1"),
        8 => Some("7.1"),
        _ => None,
    }
}

/// The native names for a picture size.
pub fn resolution_name(width: u32, height: u32) -> Option<&'static str> {
    if width == 0 || height == 0 {
        return None;
    }
    Some(if height >= 2000 || width >= 3800 {
        "4K"
    } else if height >= 1400 || width >= 2500 {
        "QHD"
    } else if height >= 1000 || width >= 1800 {
        "FHD"
    } else if height >= 700 || width >= 1200 {
        "HD"
    } else {
        "SD"
    })
}

pub fn codec_name(codec: &str) -> String {
    match codec.to_lowercase().as_str() {
        "" => String::new(),
        "h264" => "H.264".into(),
        "hevc" => "HEVC".into(),
        "mpeg2video" => "MPEG-2".into(),
        "mpeg1video" => "MPEG-1".into(),
        "av1" => "AV1".into(),
        "vvc" => "VVC".into(),
        "mp2" | "mp2float" => "MP2".into(),
        "mp3" | "mp3float" => "MP3".into(),
        "ac3" => "AC-3".into(),
        "eac3" => "E-AC-3".into(),
        "aac" | "aac_latm" => "AAC".into(),
        "opus" => "Opus".into(),
        "dvb_subtitle" | "dvbsub" => "DVB".into(),
        "dvb_teletext" | "teletext" => "Teletext".into(),
        "subrip" | "srt" => "SRT".into(),
        "ass" | "ssa" => "ASS".into(),
        "mov_text" => "TX3G".into(),
        other => other.replace('_', " ").to_uppercase(),
    }
}

/// The everyday name of a broadcast language code, in the interface's own.
pub fn language_name(code: &str) -> String {
    match code.to_lowercase().as_str() {
        "tur" | "tr" => t("Turkish").into(),
        "eng" | "en" => t("English").into(),
        "ger" | "deu" | "de" => t("German").into(),
        "ara" | "ar" => t("Arabic").into(),
        "fra" | "fre" | "fr" => t("French").into(),
        "rus" | "ru" => t("Russian").into(),
        "kur" | "ku" => t("Kurdish").into(),
        _ => code.to_owned(),
    }
}

fn state_name(state: &State) -> &'static str {
    match state {
        State::Opening => "Opening",
        State::Buffering => "Buffering",
        State::Playing => "Playing",
        State::Paused => "Paused",
        State::Ended => "Ended",
        State::Error(_) => "Failed",
        State::Stopped => "Stopped",
        #[allow(unreachable_patterns)]
        _ => "Idle",
    }
}

fn overtaken(this: &WeakEntity<AlptraApp>, cx: &mut AsyncApp, generation: u64, where_: &str) -> bool {
    let current = this.update(cx, |app, _| app.tv.generation()).unwrap_or(u64::MAX);
    if current == generation {
        return false;
    }
    log::info!("switch {generation}: overtaken {where_}");
    true
}

impl AlptraApp {
    /// Opens a channel from the list, the number keys, a step or the start.
    pub(super) fn open_channel(&mut self, row: Row, source: &'static str, cx: &mut Context<Self>) {
        let same = self.tv.current.as_ref().is_some_and(|c| c.key == row.key);
        let already_on = same && !self.tv.opening && self.tv.playing();
        if matches!(source, "satellite" | "recording") {
            self.tv.backup_chosen.remove(&row.key);
        }
        let use_backup = if row.is_iptv() || row.backup.is_none() {
            false
        } else if source == "backup" {
            true
        } else if already_on && !matches!(source, "satellite" | "recording") {
            self.tv.use_backup
        } else {
            self.tv.source.combined()
                && !matches!(source, "satellite" | "recording")
                && (self.tv.backup_chosen.contains(&row.key)
                    || ((self.tv.ownership.is_none() || self.resolve_tune(&row).is_none())
                        && self.tv.settings.fallback_no_receiver))
        };
        if use_backup && !already_on {
            log::info!("mixed: {} opens over the internet (no receiver or transponder)", row.name);
        }
        if self.recording_blocks(&row, source, cx) {
            return;
        }
        if row.is_iptv() || use_backup {
            self.open_iptv(row, use_backup, source, cx);
            return;
        }
        // A paired server's channel goes to the servers, with nothing of this PC's to tune.
        let network = row.network.is_some();
        if !self.tv.lists.has_catalog && !network {
            return;
        }
        if source != "satellite" && source != "recording" && already_on {
            log::info!("{} is already on; showing its details instead of tuning again", row.name);
            self.show_banner(cx);
            return;
        }
        if self.list_refresh_holds(&row) {
            return;
        }
        let tune = if network {
            Some(TuneParameters {
                lband_khz: 0,
                symbol_rate_ksps: 0,
                lnb_voltage: 0,
                tone_khz: 0,
                diseqc_port: 0,
                diseqc_uncommitted: 0,
                tone_burst: 0,
                diseqc_repeat: 0,
            })
        } else {
            self.resolve_tune(&row)
        };
        let Some(tune) = tune else {
            self.show_message(&row.name.clone(), t("No usable transponder row."), cx);
            return;
        };
        let channel = row.satellite.clone().expect("a satellite row");
        let pids = ChannelPids {
            service_id: channel.service_id,
            pmt_pid: channel.pmt_pid,
            video_pid: channel.video_pid,
            audio_pid: channel.audio_pid,
            teletext_pid: channel.teletext_pid,
            ca_system_id: channel.ca_system_id,
            ca_pid: channel.ca_pid,
        };
        let has_backup = row.backup.is_some() && self.tv.source.combined();
        let generation = self.begin_switch(row.clone(), false, source, t("Tuning"), cx);
        log::info!("switch {generation}: {} (sid {}) via {source}", channel.name, channel.service_id);
        if has_backup {
            tv::after(cx, SATELLITE_START_BACKUP, move |app, cx| {
                if app.tv.generation() == generation && app.tv.opening && !app.tv.picture_ready {
                    app.go_over_internet(&row, t("The channel did not start"), false, cx);
                }
            });
        }
        let quick = self.note_switch();
        cx.spawn(async move |this, cx| open_satellite(this, cx, generation, quick, tune, pids).await).detach();
    }

    /// The tune for a satellite row, from the satellites read with the list.
    pub(super) fn resolve_tune(&self, row: &Row) -> Option<TuneParameters> {
        let channel = row.satellite.as_ref()?;
        let satellite = self.tv.lists.satellites.get(&channel.satellite_id)?;
        alptra_engine::catalog::tune::resolve(satellite, &channel.transponder)
    }

    /// Whether this change follows close behind the last; a run of them only opens the last.
    fn note_switch(&mut self) -> bool {
        let now = Instant::now();
        let quick = self.tv.last_switch.is_some_and(|last| now - last < Duration::from_millis(800));
        self.tv.last_switch = Some(now);
        quick
    }

    /// What every change does first: the row is the one on screen, and the panel says it is coming.
    pub(super) fn begin_switch(
        &mut self,
        row: Row,
        use_backup: bool,
        source: &str,
        stage: &str,
        cx: &mut Context<Self>,
    ) -> u64 {
        let _ = source;
        self.forget_catchup();
        self.sat_ip_switch(&row);
        // The last frame first, while the channel before still has its picture.
        self.begin_transition(&row);
        // A tile's player taken over by the window read an extra service that is not needed now.
        self.let_adopted_slot_go();
        self.leave_owned_media(cx);
        self.teletext_channel_left(cx);
        self.forget_chosen_subtitles(cx);
        self.tv.use_backup = use_backup;
        self.tv.last_channel = row.key.clone();
        self.tv.save_iptv_text("last_channel_key", row.key.clone());
        let key = row.key.clone();
        self.tv.current = Some(row.clone());
        let generation = self.tv.next_generation();
        self.select_key(&key, true);
        self.tv.paused = false;
        self.tv.opening = true;
        self.tv.stage_text = stage.to_owned();
        self.tv.status_text.clear();
        self.tv.stage_percent = 0;
        self.tv.stream_ready = false;
        self.tv.live_teletext = false;
        self.tv.tuner_status = None;
        self.tv.scrambled = None;
        self.tv.media = None;
        self.tv.audio_track = None;
        self.fill_banner_guide(&row, cx);
        self.show_banner(cx);
        self.show_state(cx);
        self.prepare_for_switch();
        cx.notify();
        generation
    }

    /// The last channel's picture: kept still until the next one comes, or cleared away.
    fn prepare_for_switch(&mut self) {
        self.clear_staying_notice();
        if self.tv.picture_ready && !self.tv.settings.blank_on_switch {
            if let Some(playing) = &self.tv.player {
                playing.player.pause();
                self.tv.still_frame = true;
            }
        } else {
            self.drop_player();
        }
        self.tv.picture_ready = false;
    }

    /// The player and the live reader go, on a thread of their own: stopping waits for the player's threads.
    pub(super) fn drop_player(&mut self) {
        self.stop_timeshift();
        let player = self.tv.player.take();
        let live = self.tv.live.take();
        self.tv.still_frame = false;
        if player.is_none() && live.is_none() {
            return;
        }
        crate::app::tv::detach("worker", move || {
            // A reader blocked at the live edge ends when the stream is disposed.
            if let Some(live) = live {
                live.dispose();
            }
            drop(player);
        });
    }

    fn close_live(&mut self) {
        if let Some(live) = self.tv.live.take() {
            crate::app::tv::detach("worker", move || live.dispose());
        }
    }

    /// The player's options for the channel on screen.
    pub(super) fn player_options(&self, internet: Option<&IptvChannel>, live: bool) -> Options {
        let mut options = Options {
            volume: self.tv.settings.volume as f32 / 100.0,
            muted: self.tv.settings.muted || self.tv.settings.volume == 0,
            hardware: self.tv.settings.hardware_decoding,
            ..Default::default()
        };
        match internet {
            None => {
                options.force_format = Some("mpegts".into());
                // The table lists streams the receiver does not send; a long probe waits out its full length for them.
                options.format_options = vec![
                    ("probesize".into(), SATELLITE_PROBE_BYTES.into()),
                    ("analyzeduration".into(), SATELLITE_ANALYZE_US.into()),
                ];
                options.min_buffer = Duration::from_millis(SATELLITE_BUFFER_MS);
            }
            Some(_) if live => {
                options.force_format = Some("mpegts".into());
                options.min_buffer = Duration::from_millis(IPTV_BUFFER_MS);
            }
            Some(channel) => {
                options.min_buffer = Duration::from_millis(IPTV_BUFFER_MS);
                options.force_format = is_odd_playlist_name(&channel.stream_url).then(|| "hls".into());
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
                    ("protocol_whitelist", IPTV_PROTOCOLS),
                ] {
                    options.format_options.push((key.into(), value.into()));
                }
            }
        }
        options
    }

    /// Opens the player for the current switch; the old one goes first so the port is free.
    pub(super) fn start_player(&mut self, source: Source, options: Options, generation: u64, cx: &mut Context<Self>) {
        if self.in_background {
            log::info!("switch {generation}: in the background, the player is not started");
            return;
        }
        // Anything but the receiver's stream held in memory: the memory goes first, so the old player's
        // reader cannot wait at its edge for a broadcast that no longer comes.
        if !matches!(source, Source::After(_)) {
            self.stop_timeshift();
        }
        let old = self.tv.player.take();
        self.tv.still_frame = false;
        self.tv.player_serial += 1;
        let serial = self.tv.player_serial;
        let what = match &source {
            Source::Url(url) => url.clone(),
            Source::Reader(_) => "a live reader".into(),
            Source::After(_) => "the receiver's stream".into(),
        };
        log::info!("switch {generation}: player opening {what}");
        tv::work(
            cx,
            move || {
                drop(old);
                let source = match source {
                    Source::After(make) => make(),
                    source => source,
                };
                match source {
                    Source::Url(url) => Player::open_with(&url, options),
                    Source::Reader(reader) => Player::open_reader(reader, options),
                    Source::After(_) => Player::open_with(SATELLITE_STREAM, options),
                }
            },
            move |app, player, cx| {
                if app.tv.generation() != generation || app.tv.player_serial != serial {
                    crate::app::tv::detach("worker", move || drop(player));
                    return;
                }
                if let Some(events) = player.events() {
                    app.pump_player_events(events, serial, cx);
                }
                app.tv.player = Some(Playing { player, serial });
                app.push_volume();
                cx.notify();
            },
        );
    }

    pub(super) fn pump_player_events(&mut self, events: std::sync::mpsc::Receiver<Event>, serial: u64, cx: &mut Context<Self>) {
        let (tx, mut rx) = futures::channel::mpsc::unbounded();
        crate::app::tv::detach("player-events", move || {
            for event in events {
                if tx.unbounded_send(event).is_err() {
                    return;
                }
            }
        });
        cx.spawn(async move |this, cx| {
            while let Some(event) = rx.next().await {
                let alive = this.update(cx, |app, cx| {
                    if app.tv.player.as_ref().is_some_and(|p| p.serial == serial) {
                        app.player_event(event, cx);
                    } else {
                        app.tile_player_event(serial, event, cx);
                    }
                });
                if alive.is_err() {
                    return;
                }
            }
        })
        .detach();
    }

    /// The channel's picture is on screen: what stood in for it goes.
    fn picture_shown(&mut self, cx: &mut Context<Self>) {
        if self.tv.picture_ready {
            return;
        }
        log::info!("switch {}: picture shown", self.tv.generation());
        self.tv.picture_ready = true;
        self.catchup_picture_ready();
        self.reveal_transition();
        self.tv.scrambled = None;
        self.push_volume();
        self.end_state(cx);
        self.update_teletext_reader(cx);
    }

    fn player_event(&mut self, event: Event, cx: &mut Context<Self>) {
        if self.subtitle_player_event(&event, cx) {
            return;
        }
        if self.owned_player_event(&event, cx) {
            cx.notify();
            return;
        }
        match event {
            Event::Opened(info) => {
                self.tv.media = Some(info);
                self.keep_sound_with_picture(cx);
                self.follow_picture_shape(cx);
            }
            Event::AudioTrack(track) => self.tv.audio_track = track,
            Event::Subtitle(_) | Event::SubtitleTrack(_) => {}
            // The first picture is up while the buffer fills for the sound: shown at once, still until it moves.
            Event::FirstPicture => {
                if self.tv.media.as_ref().and_then(|m| m.video.as_ref()).is_some_and(|v| v.width == 0) {
                    self.tv.media = self.tv.player.as_ref().and_then(|p| p.player.info());
                }
                self.picture_shown(cx);
            }
            Event::State(state) => {
                log::info!("player: {}", state_name(&state));
                match state {
                    State::Playing => self.picture_shown(cx),
                    State::Error(message) if self.tv.current_is_iptv() => {
                        log::info!("player failed: {message}");
                        let generation = self.tv.generation();
                        if self.tv.iptv_retried != generation {
                            self.tv.iptv_retried = generation;
                            log::info!("switch {generation}: iptv open failed, trying once more");
                            tv::after(cx, Duration::from_millis(600), move |app, cx| {
                                if app.tv.generation() == generation {
                                    if let Some(channel) = app.tv.current_internet().cloned() {
                                        app.open_iptv_stream(channel, generation, cx);
                                    }
                                }
                            });
                            return;
                        }
                        self.show_message(
                            t("The stream could not be opened"),
                            t("The channel may be off the air, or the account may not allow it."),
                            cx,
                        );
                    }
                    State::Error(message) => log::info!("player failed: {message}"),
                    State::Ended if self.tv.current_is_iptv() && !self.tv.paused && !self.tv.opening => {
                        self.show_message(t("The stream ended"), t("Open the channel again to reconnect."), cx);
                    }
                    _ => {}
                }
            }
        }
        cx.notify();
    }

    /// How far the picture of a satellite channel is sent ahead of its sound, for the log.
    fn keep_sound_with_picture(&mut self, _: &mut Context<Self>) {
        if self.tv.current_is_iptv() {
            return;
        }
        let Some(info) = &self.tv.media else { return };
        let Some(lead) = info.sound_lead(self.tv.audio_track) else { return };
        log::info!("sound lead: the picture is {} ms ahead of the sound", (lead * 1000.0) as i64);
    }

    /// The receiver's stream, once it says it is ready or three seconds have gone.
    fn restart_satellite_playback(&mut self, generation: u64, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            let started = Instant::now();
            loop {
                let Ok(ready) = this.update(cx, |app, _| app.tv.stream_ready) else { return };
                if ready {
                    break;
                }
                if started.elapsed() >= Duration::from_secs(3) {
                    log::info!("switch {generation}: player starting before stream-ready timeout");
                    break;
                }
                cx.background_executor().timer(Duration::from_millis(50)).await;
            }
            let _ = this.update(cx, |app, cx| {
                if app.tv.generation() != generation {
                    return;
                }
                app.close_live();
                let options = app.player_options(None, false);
                let source = app.satellite_source();
                app.start_player(source, options, generation, cx);
            });
        })
        .detach();
    }

    /// An internet channel, or a satellite channel's internet source.
    fn open_iptv(&mut self, row: Row, use_backup: bool, source: &'static str, cx: &mut Context<Self>) {
        let Some(channel) = (if use_backup { row.backup.clone() } else { row.iptv.clone() }) else { return };
        self.stop_network_watching();
        let same = self.tv.current.as_ref().is_some_and(|c| c.key == row.key);
        if !matches!(source, "backup" | "catchup") && same && !self.tv.opening && self.tv.playing() {
            log::info!("{} is already on; showing its details instead of opening it again", row.name);
            self.show_banner(cx);
            return;
        }
        let generation = self.begin_switch(row, use_backup, source, t("Connecting"), cx);
        log::info!("switch {generation}: {} (iptv, source {}) via {source}", channel.name, channel.source_id);
        self.release_carrier("an internet channel");
        self.start_status_tick(cx);
        let quick = self.note_switch();
        cx.spawn(async move |this, cx| {
            if quick {
                cx.background_executor().timer(Duration::from_millis(300)).await;
                if overtaken(&this, cx, generation, "before connecting") {
                    return;
                }
            }
            let _ = this.update(cx, |app, cx| {
                app.watch_opening(generation, cx);
                app.open_iptv_stream(channel, generation, cx);
            });
        })
        .detach();
    }

    /// Twenty seconds on and still not started: said, and why as far as can be told.
    fn watch_opening(&mut self, generation: u64, cx: &mut Context<Self>) {
        tv::after(cx, Duration::from_secs(20), move |app, cx| {
            if app.tv.generation() != generation || !app.tv.opening || !app.tv.current_is_iptv() {
                return;
            }
            if app.tv.current_internet().is_some_and(|c| twitch::try_stream_login(&c.stream_url).is_some()) {
                return;
            }
            let why = match (&app.tv.player, &app.tv.live) {
                (None, _) => t(PLAYER_NOT_STARTED).to_owned(),
                (_, Some(live)) if live.received_kbps() > 0.0 => {
                    t("Data is arriving, but the player could not start the picture.").to_owned()
                }
                (_, Some(_)) => t("The server sends nothing for this channel.").to_owned(),
                (Some(p), None) => f("The player is {0}.", &[&state_name(&p.player.state())]),
            };
            log::info!("switch {generation}: not started after 20 s: {why}");
            app.show_message(t("The channel did not start"), &why, cx);
        });
    }

    /// The stream of an internet channel: a platform's live stream, a transport stream read here from its
    /// first key frame, or the address handed to the player.
    pub(super) fn open_iptv_stream(&mut self, channel: IptvChannel, generation: u64, cx: &mut Context<Self>) {
        let url = channel.stream_url.clone();
        if youtube::stream_playlist(&url).is_some()
            || youtube::live_channel(&url).is_some()
            || movie_channel_client::stream_channel(&url).is_some()
        {
            self.close_live();
            self.open_youtube(channel, generation, cx);
            return;
        }
        self.close_live();
        cx.spawn(async move |this, cx| open_iptv_stream(this, cx, channel, generation).await).detach();
    }

    fn open_address(&mut self, channel: &IptvChannel, generation: u64, cx: &mut Context<Self>) {
        let options = self.player_options(Some(channel), false);
        self.start_player(Source::Url(channel.stream_url.clone()), options, generation, cx);
    }

    /// An address of the channel on screen played as a recording rather than live: a provider's archive.
    pub(super) fn play_recorded(&mut self, url: String, channel: &IptvChannel, cx: &mut Context<Self>) {
        let mut options = self.player_options(Some(channel), false);
        options.force_format = is_odd_playlist_name(&url).then(|| "hls".into());
        let generation = self.tv.generation();
        self.start_player(Source::Url(url), options, generation, cx);
    }

    /// The satellite channel on screen goes over the internet instead, where a combined list has a source.
    pub(super) fn go_over_internet(&mut self, row: &Row, why: &str, no_receiver: bool, cx: &mut Context<Self>) -> bool {
        let is_current = self.tv.current.as_ref().is_some_and(|c| c.key == row.key);
        if !self.tv.source.combined() || !is_current || row.is_iptv() || self.tv.use_backup || row.backup.is_none() {
            return false;
        }
        let allowed = if no_receiver { self.tv.settings.fallback_no_receiver } else { self.tv.settings.fallback_on_failure };
        if !allowed || self.recording_running() {
            return false;
        }
        let backup = row.backup.as_ref().map(|b| b.name.clone()).unwrap_or_default();
        log::info!("mixed: {} over the internet from {backup}: {why}", row.name);
        self.notify_user(f("{0}: {1}. Watching it over the internet.", &[&row.name, &why]), Severity::Warning, false, cx);
        self.open_channel(row.clone(), "backup", cx);
        true
    }

    /// The internet stream on screen opened again in the player at its live edge, the stream itself kept.
    fn reopen_at_live_edge(&mut self, generation: u64, cx: &mut Context<Self>) -> bool {
        let Some(live) = self.tv.live.clone().filter(|l| l.is_alive()) else { return false };
        let Some(channel) = self.tv.current_internet().cloned() else { return false };
        let Some(edge) = live.find_edge(0.0) else { return false };
        let reader = live.open_reader(edge.keyframe);
        let start = reader.start_pts();
        let options = self.player_options(Some(&channel), true);
        self.start_player(Source::Reader(Box::new(reader)), options, generation, cx);
        self.live_reader_opened(start, cx);
        true
    }

    // --- the sound ---

    pub(super) fn push_volume(&mut self) {
        // In tiles the window's own player is one of them, and which are heard is the tiles' business.
        if self.multiview.on {
            self.apply_multiview_sound();
            return;
        }
        let level = self.tv.settings.volume;
        let muted = self.tv.settings.muted || level <= 0;
        if let Some(playing) = &self.tv.player {
            playing.player.set_volume(level as f32 / 100.0);
            playing.player.set_muted(muted);
        }
    }

    pub(super) fn set_volume(&mut self, value: i32, cx: &mut Context<Self>) {
        let value = value.clamp(0, 100);
        if value > self.tv.settings.volume {
            self.tv.settings.muted = false;
        }
        self.tv.settings.volume = value;
        self.push_volume();
        self.show_controls(None, cx);
        self.tv.volume_serial += 1;
        let serial = self.tv.volume_serial;
        tv::after(cx, Duration::from_secs(1), move |app, _| {
            if app.tv.volume_serial == serial {
                app.tv.save_setting("volume", app.tv.settings.volume);
            }
        });
        cx.notify();
    }

    pub(super) fn toggle_mute(&mut self, cx: &mut Context<Self>) {
        self.tv.settings.muted = !self.tv.settings.muted;
        self.push_volume();
        self.show_controls(None, cx);
        self.tv.save_setting("muted", self.tv.settings.muted as i32);
        cx.notify();
    }

    /// K: paused, or back to live television, which opens the stream afresh at its edge.
    pub(super) fn toggle_pause(&mut self, cx: &mut Context<Self>) {
        if self.youtube_toggle_pause(cx) || self.vod_toggle_pause(cx) {
            return;
        }
        if self.tv.player.is_none() || self.tv.current.is_none() {
            return;
        }
        if self.tv.paused && (self.resume_from_timeshift() || self.resume_catchup()) {
            self.tv.paused = false;
        } else if self.tv.paused {
            self.tv.paused = false;
            log::info!("back to live");
            let generation = self.tv.next_generation();
            if self.recording_holds_live() && self.reopen_at_live_edge(generation, cx) {
                // The stream being recorded goes on; only the player opens again at its edge.
            } else if let Some(channel) = self.tv.current_internet().cloned() {
                self.open_iptv_stream(channel, generation, cx);
            } else {
                self.tv.stream_ready = true;
                self.restart_satellite_playback(generation, cx);
            }
        } else if self.tv.player.is_some() {
            self.pause_into_timeshift();
            if let Some(playing) = &self.tv.player {
                playing.player.pause();
            }
            self.tv.paused = true;
            log::info!("paused");
        }
        self.show_controls(None, cx);
        cx.notify();
    }

    pub(super) fn choose_audio(&mut self, index: i32, cx: &mut Context<Self>) {
        if let Some(playing) = &self.tv.player {
            if playing.player.set_audio_track(index) {
                self.tv.audio_track = Some(index);
                log::info!("audio track {index} chosen");
            }
        }
        cx.notify();
    }

    pub(super) fn set_aspect(&mut self, aspect: i32, cx: &mut Context<Self>) {
        self.tv.settings.aspect = aspect.clamp(0, 5);
        log::info!("aspect {}", self.tv.settings.aspect);
        self.tv.save_setting("video_aspect", self.tv.settings.aspect);
        self.follow_picture_shape(cx);
        cx.notify();
    }

    // --- the panel ---

    /// The banner's two lines from the stored guides.
    pub(super) fn fill_banner_guide(&mut self, row: &Row, cx: &mut Context<Self>) {
        let source = self.tv.source;
        let row = row.clone();
        let key = row.key.clone();
        let offset = rows::offset_of(self.tv.settings.clock_offset_minutes);
        tv::work(
            cx,
            move || {
                let now = chrono::Utc::now();
                let from = now - chrono::Duration::hours(12);
                rows::banner_lines(&rows::schedule_of(&row, source, from), now, offset)
            },
            move |app, (now, next, progress), cx| {
                let shown = app.multiview.banner_row().or(app.tv.current.as_ref());
                if shown.is_none_or(|c| c.key != key) {
                    return;
                }
                // The carrier's own now/next wins: the stored guide may hold an older version of the same hour and the
                // two would alternate.
                let tile = app.multiview.banner_row().is_some();
                let carrier = app.tv.tuner_status.as_ref().filter(|_| !tile);
                let carrier_now = carrier.is_some_and(|s| !s.now_title.trim().is_empty());
                let carrier_next = carrier.is_some_and(|s| !s.next_title.trim().is_empty());
                if !carrier_now && (!now.is_empty() || app.tv.tuner_status.is_none()) {
                    app.tv.banner.now = now;
                }
                if !carrier_next && (!next.is_empty() || app.tv.tuner_status.is_none()) {
                    app.tv.banner.next = next;
                }
                app.tv.banner.progress = progress;
                cx.notify();
            },
        );
    }

    pub(super) fn show_banner(&mut self, cx: &mut Context<Self>) {
        if self.tv.current.is_none() && self.multiview.banner_row().is_none() {
            return;
        }
        self.show_controls(Some(Duration::from_secs(6)), cx);
    }

    /// Before any channel: no channel, the application's mark, no reading.
    pub(super) fn show_idle_banner(&mut self) {
        if self.tv.current.is_some() || self.tv.hold_panel {
            return;
        }
        self.tv.banner = tv::Banner { now: t("Choose a channel from the list").into(), ..Default::default() };
    }

    /// The receiver's state up, and the panel with it, for as long as it lasts.
    pub(super) fn show_state(&mut self, cx: &mut Context<Self>) {
        self.tv.hold_panel = true;
        self.tv.controls_visible = true;
        cx.notify();
    }

    /// Something to read rather than wait for: the channel stops, the artwork stays without its ring.
    pub(super) fn show_message(&mut self, title: &str, detail: &str, cx: &mut Context<Self>) {
        self.drop_player();
        // The last channel's frame kept for the change goes too: the trouble is shown, not an old picture.
        self.end_channel_transition();
        self.tv.picture_ready = false;
        self.tv.opening = false;
        self.tv.stage_text = title.to_owned();
        self.tv.status_text = detail.to_owned();
        self.show_state(cx);
        if self.tv.current.is_some() && !detail.is_empty() {
            self.notify_user(format!("{title}: {detail}"), Severity::Error, true, cx);
        }
    }

    /// The channel is on, or the trouble is over; the panel's own timer takes over from the hold.
    pub(super) fn end_state(&mut self, cx: &mut Context<Self>) {
        self.clear_staying_notice();
        let held = self.tv.hold_panel;
        self.tv.hold_panel = false;
        self.tv.opening = false;
        self.show_idle_banner();
        if held && self.tv.controls_visible {
            self.show_controls(Some(Duration::from_secs(5)), cx);
        }
        cx.notify();
    }

    /// The bar over the picture comes up, and goes after a while unless something keeps it.
    pub(super) fn show_controls(&mut self, stay: Option<Duration>, cx: &mut Context<Self>) {
        self.tv.controls_visible = true;
        self.tv.controls_serial += 1;
        let serial = self.tv.controls_serial;
        tv::after(cx, stay.unwrap_or(Duration::from_secs(3)), move |app, cx| {
            if app.tv.controls_serial == serial {
                app.hide_controls_if_idle(cx);
            }
        });
        cx.notify();
    }

    fn hide_controls_if_idle(&mut self, cx: &mut Context<Self>) {
        if self.tv.hold_panel || self.tv.paused || self.tv.pointer_on_bar || self.tv.menu.is_some() {
            self.show_controls(None, cx);
            return;
        }
        self.tv.controls_visible = false;
        cx.notify();
    }

    /// A scrambled channel with no picture: the card's answer, or the grace before saying so.
    pub(super) fn update_scrambled_access(&mut self, begin_grace: bool, cx: &mut Context<Self>) {
        let scrambled = self.tv.current.as_ref().is_some_and(Row::scrambled) && !self.tv.current_is_iptv();
        if !scrambled || self.tv.picture_ready {
            return;
        }
        let state = self.tv.cam_state;
        let failed = matches!(state, CamState::Rejected | CamState::Error);
        if self.tv.camd.is_none() || failed {
            self.show_scrambled(if failed { Some(self.tv.status_text.clone()) } else { None }, cx);
            return;
        }
        if state == CamState::Decrypting {
            self.tv.scrambled = None;
        }
        if begin_grace {
            let generation = self.tv.generation();
            tv::after(cx, SCRAMBLED_GRACE, move |app, cx| {
                if app.tv.generation() == generation && !app.tv.picture_ready {
                    app.show_scrambled(None, cx);
                }
            });
        }
    }

    fn show_scrambled(&mut self, detail: Option<String>, cx: &mut Context<Self>) {
        let Some(row) = self.tv.current.clone() else { return };
        if self.tv.picture_ready {
            return;
        }
        let detail = detail.filter(|d| !d.trim().is_empty()).unwrap_or_else(|| t("This broadcast could not be decrypted.").into());
        log::info!("scrambled fallback shown for {}: {detail}", row.name);
        self.tv.scrambled = Some(detail);
        self.tv.opening = false;
        if self.go_over_internet(&row, t("Encrypted broadcast"), false, cx) {
            self.tv.scrambled = None;
        }
        cx.notify();
    }

    // --- the window going and coming back ---

    /// The window went to the notification area: the picture and the sound stop, the channel is kept.
    pub(super) fn stop_for_background(&mut self, cx: &mut Context<Self>) {
        self.close_teletext(cx);
        self.stop_teletext_reader();
        self.clear_subtitle(cx);
        self.tv.next_generation();
        // An internet channel being recorded keeps its stream; only the picture goes.
        let live = if self.recording_holds_live() { self.tv.live.take() } else { None };
        self.drop_player();
        if live.is_some() {
            self.tv.live = live;
        }
        self.tv.picture_ready = false;
        self.tv.opening = false;
    }

    /// The window is back: what was on plays again, or the last channel held back at the start opens.
    pub(super) fn restore_after_background(&mut self, cx: &mut Context<Self>) {
        if self.tv.resume_when_shown {
            self.tv.resume_when_shown = false;
            self.resume_last_channel(cx);
            return;
        }
        if self.recording_holds_live() {
            let generation = self.tv.next_generation();
            if self.reopen_at_live_edge(generation, cx) {
                return;
            }
        }
        if let Some(row) = self.tv.current.clone() {
            let source = if self.tv.use_backup { "backup" } else { "restore" };
            self.open_channel(row, source, cx);
        }
    }

    /// Everything that holds the receiver or the sound, handed over to be let go as the program ends.
    pub(super) fn release_for_quit(&mut self) -> impl FnOnce() + Send + 'static {
        let vod = self.vod_quit_job(self.sync_running());
        let sync = self.sync_exit_job();
        let share = self.share_exit_job();
        let recording = self.recording_quit_job();
        // A player reading the held broadcast would wait at its edge for ever.
        self.stop_timeshift();
        let teletext = self.teletext_quit_job();
        self.tv.next_generation();
        let player = self.tv.player.take();
        let tiles = self.take_tile_players();
        let live = self.tv.live.take();
        let daemon = self.tv.daemon.take();
        let epg = std::mem::take(&mut self.tv.epg_pending);
        move || {
            vod();
            recording();
            teletext();
            share();
            // What changed since the last sync goes alongside the teardown, bounded.
            let flush = std::thread::Builder::new().name("sync-exit".into()).spawn(sync);
            if let Some(live) = live {
                live.dispose();
            }
            drop(player);
            drop(tiles);
            if !epg.is_empty() {
                if let Ok(mut store) = alptra_engine::catalog::epg_store::EpgStore::open(None) {
                    let _ = store.save(&epg);
                }
            }
            if let Some(daemon) = daemon {
                daemon.shutdown();
            }
            if let Ok(flush) = flush {
                let _ = flush.join();
            }
        }
    }
}

/// The receiver tuned and the service set, then the player on its stream.
async fn open_satellite(
    this: WeakEntity<AlptraApp>,
    cx: &mut AsyncApp,
    generation: u64,
    quick: bool,
    tune: TuneParameters,
    pids: ChannelPids,
) {
    if quick {
        cx.background_executor().timer(Duration::from_millis(300)).await;
        if overtaken(&this, cx, generation, "before tuning") {
            return;
        }
    }
    let (owned, network, listed, running) = this
        .update(cx, |app, cx| {
            let listed = app.tv.current.as_ref().is_some_and(|row| row.network.is_some());
            let running = app.tv.daemon.as_ref().is_some_and(|d| d.is_running());
            (app.tv.ownership.is_some(), app.may_watch_over_network(cx), listed, running)
        })
        .unwrap_or((false, false, false, false));
    // Claimed, yet none plugged in (a laptop using a paired PC's receiver): the network, not the daemon.
    let plugged = owned
        && (running || !network || blocking(|| receiver::probe().state == ReceiverState::Ready).await.unwrap_or(true));
    // SAT>IP first where the settings prefer it.
    let row = this.update(cx, |app, _| app.tv.current.clone()).ok().flatten();
    let preferred = !listed && this.update(cx, |app, _| app.sat_ip_preferred()).unwrap_or(false);
    if let Some(row) = row.as_ref().filter(|_| preferred) {
        if super::sat_ip_play::try_sat_ip(&this, cx, row, generation).await {
            let _ = this.update(cx, |app, cx| {
                if app.tv.generation() == generation {
                    app.restart_satellite_playback(generation, cx);
                    app.show_banner(cx);
                }
            });
            return;
        }
    }
    let _ = this.update(cx, |app, _| app.stop_sat_ip());
    if (!plugged || listed) && network {
        // No receiver of its own: the paired servers are asked, in their order.
        let row = this.update(cx, |app, _| app.tv.current.clone()).ok().flatten();
        if let Some(row) = row {
            if super::share::watch_network_channel(&this, cx, &row, generation).await {
                let _ = this.update(cx, |app, cx| {
                    if app.tv.generation() == generation {
                        app.restart_satellite_playback(generation, cx);
                        app.show_banner(cx);
                    }
                });
            }
        }
        return;
    }
    if !ensure_receiver(&this, cx).await {
        // No receiver of its own: the SAT>IP servers, if there are any.
        if let Some(row) = row.as_ref() {
            if super::sat_ip_play::try_sat_ip(&this, cx, row, generation).await {
                let _ = this.update(cx, |app, cx| {
                    if app.tv.generation() == generation {
                        app.restart_satellite_playback(generation, cx);
                        app.show_banner(cx);
                    }
                });
                return;
            }
        }
        if !owned {
            let _ = this.update(cx, |app, cx| {
                if app.tv.generation() == generation {
                    let reason = app.refusal.clone().unwrap_or_default();
                    app.show_message(t("Receiver unavailable"), &crate::i18n::t_owned(&reason), cx);
                }
            });
        }
        return;
    }
    if overtaken(&this, cx, generation, "while the receiver started") {
        return;
    }
    apply_camd(&this, cx, false).await;
    if overtaken(&this, cx, generation, "before sending the tune") {
        return;
    }
    // While sharing, the server's arbiter is asked first: the carrier may already be there, or this PC reads a slot.
    let asked = this.update(cx, |app, _| app.tv.current.as_ref().and_then(|row| app.share_service_for(row))).ok().flatten();
    if let Some((server, service)) = asked {
        let local = super::settings::sharing::share_device_name();
        let Some(decision) = blocking(move || server.request_local(&service, &local)).await else { return };
        if overtaken(&this, cx, generation, "while the server decided") {
            return;
        }
        let shared = this.update(cx, |app, cx| app.local_decision(decision, generation, cx)).unwrap_or(false);
        if shared {
            let _ = this.update(cx, |app, cx| {
                app.restart_satellite_playback(generation, cx);
                app.show_banner(cx);
                app.update_scrambled_access(true, cx);
            });
            return;
        }
    }
    let Ok(Some((daemon, counter))) =
        this.update(cx, |app, _| app.tv.daemon.clone().map(|d| (d, app.tv.generation.clone())))
    else {
        return;
    };
    let _ = this.update(cx, |app, _| app.tv.carrier_let = false);
    let sent = blocking(move || -> anyhow::Result<bool> {
        daemon.tune(
            tune.lband_khz,
            tune.symbol_rate_ksps,
            tune.lnb_voltage,
            tune.tone_khz,
            tune.diseqc_port,
            tune.diseqc_uncommitted,
            tune.tone_burst,
            tune.diseqc_repeat,
        )?;
        if counter.load(Ordering::SeqCst) != generation {
            return Ok(false);
        }
        daemon.set_channel(&pids)?;
        Ok(true)
    })
    .await;
    match sent {
        Some(Ok(true)) => {}
        Some(Ok(false)) => {
            log::info!("switch {generation}: overtaken after the tune");
            return;
        }
        Some(Err(e)) => {
            log::warn!("switch {generation}: the receiver did not take the channel: {e:#}");
            let _ = this.update(cx, |app, cx| {
                if app.tv.generation() == generation {
                    app.show_message(t("Receiver unavailable"), &format!("{e}"), cx);
                }
            });
            return;
        }
        None => return,
    }
    let _ = this.update(cx, |app, cx| {
        if app.tv.generation() == generation {
            log::info!("switch {generation}: service set");
            app.restart_satellite_playback(generation, cx);
            app.show_banner(cx);
            app.update_scrambled_access(true, cx);
        }
    });
}

/// The internet channel's stream, the platform's first where it is one.
async fn open_iptv_stream(this: WeakEntity<AlptraApp>, cx: &mut AsyncApp, mut channel: IptvChannel, generation: u64) {
    let identity = channel.stream_url.clone();
    let mut factory: Option<alptra_engine::iptv::live_ts::StreamFactory> = None;
    let mut waiting: Option<&'static str> = None;

    let platform = if let Some(slug) = kick::try_stream_slug(&channel.stream_url) {
        Some(("Kick", slug))
    } else {
        twitch::try_stream_login(&channel.stream_url).map(|login| ("Twitch", login))
    };
    if let Some((name, id)) = platform {
        let opening = if name == "Kick" { t("Opening the Kick channel") } else { t("Opening the Twitch channel") };
        let _ = this.update(cx, |app, cx| {
            app.tv.stage_text = opening.into();
            cx.notify();
        });
        let looked = blocking(move || -> Result<(Option<String>, String), IptvError> {
            if name == "Kick" {
                let found = kick::get_channel(&id)?;
                Ok((found.playback_url, kick::channel_address(&found.slug)))
            } else {
                let found = twitch::get_channel(&id)?;
                Ok((found.playback_url, twitch::channel_address(&found.login)))
            }
        })
        .await;
        if overtaken(&this, cx, generation, "after the platform lookup") {
            return;
        }
        match looked {
            Some(Ok((Some(playback), referrer))) => {
                let address = playback.clone();
                let kick = name == "Kick";
                let (news_tx, mut news_rx) = futures::channel::mpsc::unbounded::<QualityNews>();
                let Ok(maximum_height) = this.update(cx, |app, cx| {
                    app.platform_quality_opened(generation);
                    cx.spawn(async move |this, cx| {
                        while let Some(news) = news_rx.next().await {
                            if this.update(cx, |app, cx| app.platform_quality_news(generation, news, cx)).is_err() {
                                return;
                            }
                        }
                    })
                    .detach();
                    app.platform_quality.choice
                }) else {
                    return;
                };
                factory = Some(Box::new(move |_cancel: &AtomicBool| {
                    let log: alptra_engine::iptv::ivs_llhls::LogFn = Box::new(|line: &str| log::info!("{line}"));
                    let current = news_tx.clone();
                    let changed: QualityFn = Box::new(move |height| {
                        let _ = current.unbounded_send(QualityNews::Current(height));
                    });
                    let ladder = news_tx.clone();
                    let found: QualitiesFn = Box::new(move |heights: &[i32]| {
                        let _ = ladder.unbounded_send(QualityNews::Heights(heights.to_vec()));
                    });
                    let stream = if kick {
                        kick::open_live_stream(&address, Some(log), maximum_height, Some(changed), Some(found))?
                    } else {
                        twitch::open_live_stream(&address, Some(log), maximum_height, Some(changed), Some(found))?
                    };
                    Ok(Box::new(stream) as Box<dyn Read + Send>)
                }));
                waiting = Some(if kick { t("Waiting for the Kick stream") } else { t("Waiting for the Twitch stream") });
                channel.stream_url = playback;
                channel.referrer = referrer;
            }
            Some(Ok((None, _))) => {
                let title = if name == "Kick" { t("The Kick channel is offline") } else { t("The Twitch channel is offline") };
                let _ = this.update(cx, |app, cx| {
                    app.show_message(title, t("Try opening it again when the channel is live."), cx)
                });
                return;
            }
            Some(Err(e)) => {
                let title = if name == "Kick" {
                    t("The Kick channel could not be opened")
                } else {
                    t("The Twitch channel could not be opened")
                };
                let _ = this.update(cx, |app, cx| app.show_message(title, &crate::i18n::t_owned(&e.spelled()), cx));
                return;
            }
            None => return,
        }
    }

    if factory.is_none() && !may_be_transport_stream(&channel.stream_url) {
        let _ = this.update(cx, |app, cx| {
            if app.tv.generation() == generation {
                app.open_address(&channel, generation, cx);
            }
        });
        return;
    }

    let log: alptra_engine::iptv::yt_dlp::LogFn = Arc::new(|line: &str| log::info!("{line}"));
    let platform_stream = factory.is_some();
    let live = Arc::new(match factory {
        Some(factory) => LiveTransportStream::with_factory(&identity, factory, Some(log)),
        None => {
            let agent = if channel.user_agent.is_empty() { DEFAULT_USER_AGENT } else { &channel.user_agent };
            LiveTransportStream::new(&identity, agent, &channel.referrer, Some(log))
        }
    });
    let (failed_tx, mut failed_rx) = futures::channel::mpsc::unbounded::<()>();
    live.on_failed(move |_| {
        let _ = failed_tx.unbounded_send(());
    });
    let watched = Arc::downgrade(&live);
    let _ = this.update(cx, |app, cx| {
        app.tv.live = Some(live.clone());
        if platform_stream {
            app.platform_quality_live(generation, &live);
        }
        app.tv.live_follow.forget();
        if let Some(text) = waiting {
            app.tv.stage_text = text.into();
        }
        cx.notify();
        cx.spawn(async move |this, cx| {
            if failed_rx.next().await.is_some() {
                let _ = this.update(cx, |app, cx| {
                    let ours = watched.upgrade().is_some_and(|w| app.tv.live.as_ref().is_some_and(|l| Arc::ptr_eq(l, &w)));
                    if ours && app.tv.current_is_iptv() {
                        app.show_message(t("The stream ended"), t("Open the channel again to reconnect."), cx);
                    }
                });
            }
        })
        .detach();
    });
    let timeout = if platform_stream { Duration::from_secs(240) } else { Duration::from_secs(15) };
    let starting = live.clone();
    let first = blocking(move || starting.start(timeout, &AtomicBool::new(false))).await;
    let Ok(ours) = this.update(cx, |app, _| app.tv.live.as_ref().is_some_and(|l| Arc::ptr_eq(l, &live))) else {
        return;
    };
    if !ours {
        return;
    }
    let _ = this.update(cx, |app, cx| {
        let current = app.tv.generation() == generation;
        match first {
            Some(Ok(Some(keyframe))) if current => {
                log::info!("switch {generation}: iptv first key frame");
                let reader = live.open_reader(keyframe);
                let start = reader.start_pts();
                let options = app.player_options(Some(&channel), true);
                app.start_player(Source::Reader(Box::new(reader)), options, generation, cx);
                app.live_reader_opened(start, cx);
            }
            Some(Ok(None)) if current => {
                app.close_live();
                app.open_address(&channel, generation, cx);
            }
            Some(Err(e)) if current => {
                app.close_live();
                log::info!("switch {generation}: iptv stream failed: {e:#}");
                let known = e.downcast_ref::<IptvError>();
                let detail = match known {
                    Some(refused) if matches!(refused.detail.as_str(), "HTTP 503" | "HTTP 429" | "HTTP 403" | "HTTP 401") => f(
                        "The server refused the stream ({0}). The account's connection may be in use elsewhere: another window, player or device.",
                        &[&refused.detail],
                    ),
                    Some(known) => crate::i18n::t_owned(&known.spelled()),
                    None => t("The channel may be off the air, or the account may not allow it.").into(),
                };
                app.show_message(t("The stream could not be opened"), &detail, cx);
            }
            _ => app.close_live(),
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn transport_stream_addresses() {
        assert!(may_be_transport_stream("http://host/live/user/pass/1234"));
        assert!(may_be_transport_stream("https://host/a/b.ts?token=1"));
        assert!(may_be_transport_stream("http://host/play.php?id=3"));
        assert!(!may_be_transport_stream("http://host/a/index.m3u8"));
        assert!(!may_be_transport_stream("rtmp://host/live"));
        assert!(!may_be_transport_stream("not a url"));
    }

    #[test]
    fn odd_playlist_names() {
        assert!(is_odd_playlist_name("http://host/list.m3u8s"));
        assert!(!is_odd_playlist_name("http://host/list.m3u8"));
        assert!(!is_odd_playlist_name("http://host/list.m3u"));
        assert!(!is_odd_playlist_name("http://host/live.ts"));
    }

    #[test]
    fn picture_and_sound_names() {
        assert_eq!(resolution_name(1920, 1080), Some("FHD"));
        assert_eq!(resolution_name(720, 576), Some("SD"));
        assert_eq!(resolution_name(1280, 720), Some("HD"));
        assert_eq!(resolution_name(3840, 2160), Some("4K"));
        assert_eq!(resolution_name(0, 0), None);
        assert_eq!(audio_layout(6), Some("5.1"));
        assert_eq!(audio_layout(3), None);
        assert_eq!(codec_name("mpeg2video"), "MPEG-2");
        assert_eq!(codec_name("pcm_s16le"), "PCM S16LE");
    }
}
