//! Discord Rich Presence over Discord's local IPC pipe (no SDK). A dedicated thread keeps the pipe and
//! reconnects when Discord starts or restarts.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::fs::File;
use std::io::{Read, Write};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::time::Duration;

use alptra_engine::catalog::logo_urls::LogoUrls;
use alptra_engine::catalog::settings_schema::DEFAULT_DISCORD_APPLICATION_ID;
use alptra_engine::catalog::ChannelCatalog;
use alptra_engine::iptv::{kick, twitch};
use gpui::Context;
use serde_json::{json, Value};

use super::tv;
use super::AlptraApp;
use crate::i18n::t;

const REFRESH: Duration = Duration::from_secs(5);
const HEARTBEAT: Duration = Duration::from_secs(15);
const RETRY: Duration = Duration::from_secs(10);
/// Where the button under the activity leads.
const APP_LINK: &str = "https://alptra.xacnio.dev/";

#[derive(Clone, Debug, PartialEq)]
struct Activity {
    details: String,
    state: String,
    image: Option<String>,
    image_text: Option<String>,
    started: Option<i64>,
    button: Option<String>,
}

#[derive(Clone, Copy)]
struct Shown {
    channel: bool,
    content: bool,
    image: bool,
    elapsed: bool,
    link: bool,
}

struct Presence {
    application_id: String,
    updates: Sender<Option<Activity>>,
    shown: Shown,
    /// The satellites' names and places, by id.
    satellites: HashMap<i32, String>,
    last: Option<Option<Activity>>,
    watching: Option<(String, i64)>,
    serial: u64,
}

thread_local! {
    static PRESENCE: RefCell<Option<Presence>> = const { RefCell::new(None) };
    /// Told apart from the ticking of an earlier presence, turned off or with another id.
    static SERIAL: Cell<u64> = const { Cell::new(0) };
}

fn valid_id(id: &str) -> bool {
    (17..=20).contains(&id.len()) && id.parse::<u64>().is_ok_and(|n| n != 0)
}

/// Runs of spaces made one, and within Discord's bounds.
/// Where the square logos live on the internet, shipped with the program.
fn logo_urls() -> Option<&'static LogoUrls> {
    static URLS: std::sync::OnceLock<Option<LogoUrls>> = std::sync::OnceLock::new();
    URLS.get_or_init(|| LogoUrls::parse(include_bytes!("../../assets/logo-urls.json"))).as_ref()
}

fn discord_text(text: &str) -> String {
    let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if text.chars().count() < 2 {
        return "Alptra TV".into();
    }
    if text.chars().count() <= 128 {
        return text;
    }
    text.chars().take(125).collect::<String>() + "..."
}

/// The programme without the times some guides put in front of it.
fn clean_programme(text: &str) -> String {
    let text = text.trim();
    match text.find("  ") {
        Some(at) if at > 0 && text[..at].contains('-') => text[at + 2..].trim().to_owned(),
        _ => text.to_owned(),
    }
}

impl AlptraApp {
    /// Started, stopped or set up again from the settings as they stand.
    pub(super) fn configure_discord(&mut self, cx: &mut Context<Self>) {
        tv::work(
            cx,
            || {
                let catalog = ChannelCatalog::open(None).ok()?;
                let on = catalog.setting_int("discord_presence", 0) != 0;
                let id = catalog.setting_text("discord_application_id", DEFAULT_DISCORD_APPLICATION_ID).trim().to_owned();
                let shown = Shown {
                    channel: catalog.setting_int("discord_show_channel", 1) != 0,
                    content: catalog.setting_int("discord_show_content", 1) != 0,
                    image: catalog.setting_int("discord_show_image", 1) != 0,
                    elapsed: catalog.setting_int("discord_show_elapsed", 1) != 0,
                    link: catalog.setting_int("discord_show_link", 1) != 0,
                };
                let satellites = catalog
                    .satellites()
                    .unwrap_or_default()
                    .into_iter()
                    .map(|s| {
                        let side = if s.orbital_tenths < 0 { "W" } else { "E" };
                        (s.id, format!("{} {:.1}°{side}", s.name, s.orbital_degrees().abs()))
                    })
                    .collect::<HashMap<_, _>>();
                Some((on, id, shown, satellites))
            },
            |app, read, cx| {
                let Some((on, id, shown, satellites)) = read else { return };
                if !on {
                    if PRESENCE.with(|p| p.borrow_mut().take()).is_some() {
                        log::info!("discord: off");
                    }
                    return;
                }
                // An empty or invalid custom id falls back to the default one.
                let id = if valid_id(&id) {
                    id
                } else {
                    if !id.is_empty() {
                        log::info!("discord: the custom application id is not valid; using Alptra TV's own");
                    }
                    DEFAULT_DISCORD_APPLICATION_ID.to_owned()
                };
                let start = PRESENCE.with(|p| {
                    let mut p = p.borrow_mut();
                    match p.as_mut() {
                        Some(presence) if presence.application_id == id => {
                            presence.shown = shown;
                            presence.satellites = satellites;
                            presence.last = None;
                            false
                        }
                        _ => {
                            let (updates, wanted) = mpsc::channel();
                            let thread_id = id.clone();
                            let _ = std::thread::Builder::new()
                                .name("discord".into())
                                .spawn(move || run(&thread_id, wanted));
                            *p = Some(Presence {
                                application_id: id.clone(),
                                updates,
                                shown,
                                satellites,
                                last: None,
                                watching: None,
                                serial: SERIAL.with(|s| {
                                    s.set(s.get() + 1);
                                    s.get()
                                }),
                            });
                            true
                        }
                    }
                });
                app.refresh_discord();
                if start {
                    let serial = PRESENCE.with(|p| p.borrow().as_ref().map(|p| p.serial)).unwrap_or(0);
                    app.discord_tick(serial, cx);
                }
            },
        );
    }

    fn discord_tick(&mut self, serial: u64, cx: &mut Context<Self>) {
        tv::after(cx, REFRESH, move |app, cx| {
            let same = PRESENCE.with(|p| p.borrow().as_ref().is_some_and(|p| p.serial == serial));
            if same {
                app.refresh_discord();
                app.discord_tick(serial, cx);
            }
        });
    }

    fn refresh_discord(&mut self) {
        let activity = PRESENCE.with(|p| {
            let mut p = p.borrow_mut();
            let presence = p.as_mut()?;
            Some(self.discord_activity(presence))
        });
        let Some(activity) = activity else { return };
        PRESENCE.with(|p| {
            if let Some(presence) = p.borrow_mut().as_mut() {
                if presence.last.as_ref() != Some(&activity) {
                    match &activity {
                        Some(a) => log::info!("discord: showing \"{}\" / \"{}\" (image {})", a.details, a.state, a.image.as_deref().unwrap_or("none")),
                        None => log::info!("discord: nothing on"),
                    }
                    presence.last = Some(activity.clone());
                    let _ = presence.updates.send(activity);
                }
            }
        });
    }

    fn discord_activity(&self, presence: &mut Presence) -> Option<Activity> {
        let row = self.tv.current.as_ref()?;
        let shown = presence.shown;
        let youtube = self.youtube.on_air.as_ref().filter(|on_air| row.iptv.as_ref().is_some_and(|c| c.stream_url == on_air.channel.stream_url));
        let key = match youtube {
            Some(on_air) => format!("{}/{}", row.key, on_air.video_id),
            None => row.key.clone(),
        };
        if presence.watching.as_ref().is_none_or(|(watching, _)| *watching != key) {
            presence.watching = Some((key, chrono::Utc::now().timestamp()));
        }
        let channel = row.name.clone();
        let (details, state) = match youtube {
            Some(on_air) => (
                if shown.content {
                    on_air.video().title.clone()
                } else if shown.channel {
                    channel.clone()
                } else {
                    t("Watching YouTube").to_owned()
                },
                if shown.channel { format!("YouTube · {channel}") } else { t("Watching in Alptra TV").to_owned() },
            ),
            None => {
                let details = if shown.channel { channel.clone() } else { t("Watching in Alptra TV").to_owned() };
                // The last line says where it comes from, kept whole when the programme gives way for it.
                let source = if shown.channel { self.discord_source(row, presence) } else { String::new() };
                let programme = if shown.content { clean_programme(&self.tv.banner.now) } else { String::new() };
                let state = match (source.is_empty(), programme.is_empty()) {
                    (true, true) => t("Watching live television").to_owned(),
                    (true, false) => programme,
                    (false, true) => source,
                    (false, false) => {
                        let room = 128usize.saturating_sub(source.chars().count() + 3);
                        let programme = if programme.chars().count() <= room {
                            programme
                        } else {
                            programme.chars().take(room.saturating_sub(3)).collect::<String>() + "..."
                        };
                        format!("{programme} · {source}")
                    }
                };
                (details, state)
            }
        };
        let (image, image_text) = if shown.image {
            let logo = row.iptv.as_ref().map(|c| c.logo_url.clone()).filter(|u| u.starts_with("http://") || u.starts_with("https://"));
            let image = match youtube {
                Some(on_air) => Some(format!("https://i.ytimg.com/vi/{}/hqdefault.jpg", on_air.video_id)),
                // Shipped square logos first, as Discord draws a square; a playlist's own may be any shape.
                None => logo_urls().and_then(|urls| urls.find(&row.name)).or(logo).or_else(|| (presence.application_id == DEFAULT_DISCORD_APPLICATION_ID).then(|| "alptra".to_owned())),
            };
            (image, Some(discord_text(if shown.channel { &channel } else { "Alptra TV" })))
        } else {
            (None, None)
        };
        // Discord caps a button's label at 32 characters.
        let button = shown.link.then(|| t("Get Alptra TV").chars().take(32).collect());
        Some(Activity {
            details: discord_text(&details),
            state: discord_text(&state),
            image,
            image_text,
            started: shown.elapsed.then(|| presence.watching.as_ref().map(|(_, since)| *since)).flatten(),
            button,
        })
    }

    /// Where a channel is watched from: its satellite, the internet, or the platform.
    fn discord_source(&self, row: &super::rows::Row, presence: &Presence) -> String {
        // The row is the one on screen: what it plays over the internet, if it does.
        if let Some(internet) = self.tv.current_internet() {
            return if twitch::try_stream_login(&internet.stream_url).is_some() {
                "Twitch".into()
            } else if kick::try_stream_slug(&internet.stream_url).is_some() {
                "Kick".into()
            } else {
                t("Internet TV").into()
            };
        }
        row.satellite
            .as_ref()
            .and_then(|c| presence.satellites.get(&c.satellite_id).cloned())
            .unwrap_or_else(|| t("Satellite").into())
    }
}

/// The pipe thread: connects, handshakes, sends each new activity and resends the last one periodically.
fn run(application_id: &str, wanted: Receiver<Option<Activity>>) {
    let mut latest: Option<Activity> = None;
    loop {
        match connect(application_id) {
            Ok(mut pipe) => {
                log::info!("discord: connected");
                loop {
                    if let Err(e) = send_activity(&mut pipe, latest.as_ref()) {
                        log::info!("discord: {e}");
                        break;
                    }
                    match wanted.recv_timeout(HEARTBEAT) {
                        Ok(activity) => latest = activity,
                        Err(RecvTimeoutError::Timeout) => {}
                        Err(RecvTimeoutError::Disconnected) => return,
                    }
                    while let Ok(activity) = wanted.try_recv() {
                        latest = activity;
                    }
                }
            }
            Err(e) => log::debug!("discord: {e}"),
        }
        // Waits to try again, taking what is wanted meanwhile; gone when the presence was turned off.
        let until = std::time::Instant::now() + RETRY;
        loop {
            let left = until.saturating_duration_since(std::time::Instant::now());
            if left.is_zero() {
                break;
            }
            match wanted.recv_timeout(left) {
                Ok(activity) => latest = activity,
                Err(RecvTimeoutError::Timeout) => break,
                Err(RecvTimeoutError::Disconnected) => return,
            }
        }
    }
}

fn connect(application_id: &str) -> std::io::Result<File> {
    let mut last = std::io::Error::new(std::io::ErrorKind::NotFound, "Discord is not running");
    for index in 0..10 {
        match File::options().read(true).write(true).open(format!(r"\\.\pipe\discord-ipc-{index}")) {
            Ok(mut pipe) => {
                write_frame(&mut pipe, 0, &json!({ "v": 1, "client_id": application_id }))?;
                let (opcode, reply) = read_frame(&mut pipe)?;
                // 2 is Discord closing the connection, which is what an unknown application id gets.
                if opcode == 2 {
                    return Err(std::io::Error::other(format!("Discord refused the application id: {reply}")));
                }
                return Ok(pipe);
            }
            Err(e) => last = e,
        }
    }
    Err(last)
}

fn send_activity(pipe: &mut File, activity: Option<&Activity>) -> std::io::Result<()> {
    let body = activity.map(|a| {
        let mut body = json!({ "type": 3, "details": a.details, "state": a.state });
        if let Some(started) = a.started {
            body["timestamps"] = json!({ "start": started });
        }
        if let Some(image) = a.image.as_ref().filter(|i| !i.is_empty()) {
            body["assets"] = json!({ "large_image": image, "large_text": a.image_text });
        }
        if let Some(label) = &a.button {
            body["buttons"] = json!([{ "label": label, "url": APP_LINK }]);
        }
        body
    });
    let nonce = format!("{:032x}", rand_nonce());
    let command = json!({
        "cmd": "SET_ACTIVITY",
        "args": { "pid": std::process::id(), "activity": body.unwrap_or(Value::Null) },
        "nonce": nonce,
    });
    write_frame(pipe, 1, &command)?;
    let (opcode, reply) = read_frame(pipe)?;
    if opcode == 2 || reply.contains("\"evt\":\"ERROR\"") {
        log::info!("discord: activity was refused: {reply}");
    }
    Ok(())
}

fn rand_nonce() -> u128 {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default();
    now.as_nanos() ^ ((std::process::id() as u128) << 64)
}

fn write_frame(pipe: &mut File, opcode: i32, body: &Value) -> std::io::Result<()> {
    let json = serde_json::to_vec(body)?;
    let mut frame = Vec::with_capacity(8 + json.len());
    frame.extend_from_slice(&opcode.to_le_bytes());
    frame.extend_from_slice(&(json.len() as i32).to_le_bytes());
    frame.extend_from_slice(&json);
    pipe.write_all(&frame)?;
    pipe.flush()
}

fn read_frame(pipe: &mut File) -> std::io::Result<(i32, String)> {
    let mut header = [0u8; 8];
    pipe.read_exact(&mut header)?;
    let opcode = i32::from_le_bytes(header[..4].try_into().unwrap());
    let length = i32::from_le_bytes(header[4..].try_into().unwrap());
    if !(0..=1_048_576).contains(&length) {
        return Err(std::io::Error::other("Discord returned an invalid RPC frame"));
    }
    let mut payload = vec![0; length as usize];
    pipe.read_exact(&mut payload)?;
    Ok((opcode, String::from_utf8_lossy(&payload).into_owned()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn texts_fit_discord() {
        assert_eq!(discord_text(" a  b "), "a b");
        assert_eq!(discord_text("x"), "Alptra TV");
        assert_eq!(discord_text(&"y".repeat(200)).chars().count(), 128);
    }

    #[test]
    fn programme_times_are_dropped() {
        assert_eq!(clean_programme("20:00 - 21:00  News"), "News");
        assert_eq!(clean_programme("News  tonight"), "News  tonight");
        assert!(valid_id(DEFAULT_DISCORD_APPLICATION_ID));
        assert!(!valid_id("123"));
    }
}
