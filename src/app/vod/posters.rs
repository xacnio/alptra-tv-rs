//! Film and series posters: read from the on-disk poster cache or fetched into it, then decoded and downscaled
//! off the UI thread, with a few hundred kept ready to draw.
//!
//! Requests carry the frame that made them and their distance from the screen: the latest frame goes first,
//! on-screen before nearby, then in draw order. Requests no frame repeats are dropped. Cached files are read by
//! dedicated threads so they never wait behind a slow download.

use std::cmp::Reverse;
use std::collections::{HashMap, HashSet};
use std::io::Read;
use std::path::PathBuf;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

use alptra_engine::data_folder;
use alptra_engine::iptv::refresher::DEFAULT_USER_AGENT;
use futures::channel::mpsc::{unbounded, UnboundedReceiver, UnboundedSender};
use gpui::RenderImage;
use sha2::{Digest, Sha256};

/// Posters kept decoded; least recently drawn are evicted first, never one used in the last frame.
const CAPACITY: usize = 360;
const LARGEST: u64 = 4 * 1024 * 1024;
/// Threads reading the disk cache.
const READERS: usize = 3;
/// Download threads, sharing one connection pool.
const FETCHERS: usize = 8;
/// Attempts before a poster is deferred to a later pass: a burst of fetches makes transient failures likely.
const ATTEMPTS: u32 = 3;
/// Frames after which a request not repeated by any frame is dropped.
const STALE_FRAMES: u64 = 90;
/// Consecutive connection failures after which a host is skipped for a while.
const HOST_FAILURES: u32 = 3;
const HOST_REST: Duration = Duration::from_secs(30);

/// A card's width in points.
const CARD_POINTS: f32 = 140.;
/// Width of the info screen poster and the home screen slider.
pub const DETAIL_WIDTH: u32 = 440;
/// Width of the banner poster while a film plays.
pub const BANNER_WIDTH: u32 = 92;

/// On screen.
pub const NOW: u8 = 0;
/// Within one screen of it.
pub const SOON: u8 = 1;
/// Further off.
pub const LATER: u8 = 2;

pub type Key = (String, u32);
pub type Arrival = (Key, Option<Arc<RenderImage>>);

/// The card poster width in pixels for a display scale, stepped so close scales share a decode.
pub fn card_width(scale: f32) -> u32 {
    let pixels = CARD_POINTS * scale.clamp(1., 3.);
    ((pixels / 20.).ceil() * 20.) as u32
}

/// How close a span is to a view along one axis: on it, within one view length, or further.
pub fn nearness(start: f32, end: f32, view_start: f32, view_end: f32) -> u8 {
    let length = (view_end - view_start).max(0.);
    if end >= view_start && start <= view_end {
        NOW
    } else if end >= view_start - length && start <= view_end + length {
        SOON
    } else {
        LATER
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct Ticket {
    frame: u64,
    rank: u8,
    stamp: u64,
}

impl Ticket {
    /// Lower sorts first: latest frame, then nearest, then draw order.
    fn order(&self) -> (Reverse<u64>, u8, u64) {
        (Reverse(self.frame), self.rank, self.stamp)
    }

    fn merge(&mut self, newer: Ticket) {
        if newer.frame > self.frame {
            *self = newer;
        } else if newer.frame == self.frame && newer.rank < self.rank {
            self.rank = newer.rank;
        }
    }
}

/// Every request is in exactly one place until its result has been consumed.
#[derive(Default)]
struct Board {
    disk: HashMap<Key, Ticket>,
    net: HashMap<Key, Ticket>,
    running: HashSet<Key>,
}

impl Board {
    /// True when the key is new and a reader should be woken.
    fn want(&mut self, key: &Key, ticket: Ticket) -> bool {
        if self.running.contains(key) {
            return false;
        }
        if let Some(waiting) = self.disk.get_mut(key).or_else(|| self.net.get_mut(key)) {
            waiting.merge(ticket);
            return false;
        }
        self.disk.insert(key.clone(), ticket);
        true
    }

    fn take(map: &mut HashMap<Key, Ticket>, running: &mut HashSet<Key>) -> Option<(Key, Ticket)> {
        let key = map.iter().min_by_key(|(_, t)| t.order()).map(|(k, _)| k.clone())?;
        let ticket = map.remove(&key)?;
        running.insert(key.clone());
        Some((key, ticket))
    }

    fn take_disk(&mut self) -> Option<(Key, Ticket)> {
        Self::take(&mut self.disk, &mut self.running)
    }

    fn take_net(&mut self) -> Option<(Key, Ticket)> {
        Self::take(&mut self.net, &mut self.running)
    }

    /// Not in the cache: moves to the download queue, keeping its position.
    fn to_network(&mut self, key: Key, ticket: Ticket) {
        self.running.remove(&key);
        self.net.insert(key, ticket);
    }

    fn done(&mut self, key: &Key) {
        self.running.remove(key);
    }

    fn expire(&mut self, frame: u64) {
        let fresh = |t: &mut Ticket| t.frame + STALE_FRAMES >= frame;
        self.disk.retain(|_, t| fresh(t));
        self.net.retain(|_, t| fresh(t));
    }

    fn cancel(&mut self) {
        self.disk.clear();
        self.net.clear();
    }
}

/// Hosts that stopped responding are skipped for a while instead of tying up every download thread.
#[derive(Default)]
struct Hosts {
    failures: HashMap<String, (u32, Instant)>,
}

impl Hosts {
    fn is_down(&self, host: &str, now: Instant) -> bool {
        matches!(self.failures.get(host), Some(&(n, at)) if n >= HOST_FAILURES && now.duration_since(at) < HOST_REST)
    }

    fn failed(&mut self, host: &str, now: Instant) {
        let entry = self.failures.entry(host.to_owned()).or_insert((0, now));
        entry.0 += 1;
        entry.1 = now;
    }

    fn worked(&mut self, host: &str) {
        self.failures.remove(host);
    }
}

#[derive(Default)]
struct Shared {
    board: Mutex<Board>,
    disk_ready: Condvar,
    net_ready: Condvar,
    hosts: Mutex<Hosts>,
}

impl Shared {
    fn board(&self) -> MutexGuard<'_, Board> {
        self.board.lock().unwrap_or_else(|e| e.into_inner())
    }
}

struct Kept {
    image: Arc<RenderImage>,
    used: u64,
}

pub struct Posters {
    images: HashMap<Key, Kept>,
    failed: HashSet<Key>,
    shared: Arc<Shared>,
    started: bool,
    frame: u64,
    stamp: u64,
    card_width: u32,
}

impl Default for Posters {
    fn default() -> Self {
        Self {
            images: HashMap::new(),
            failed: HashSet::new(),
            shared: Arc::new(Shared::default()),
            started: false,
            frame: 0,
            stamp: 0,
            card_width: card_width(1.),
        }
    }
}

impl Posters {
    /// Starts the readers; results come back on the receiver, returned once.
    pub fn start(&mut self) -> Option<UnboundedReceiver<Arrival>> {
        if self.started {
            return None;
        }
        self.started = true;
        let (results, receiver) = unbounded();
        for n in 0..READERS {
            let (shared, results) = (self.shared.clone(), results.clone());
            crate::app::tv::detach(format!("vod-posters-disk-{n}"), move || read_cached(shared, results));
        }
        for n in 0..FETCHERS {
            let (shared, results) = (self.shared.clone(), results.clone());
            crate::app::tv::detach(format!("vod-posters-net-{n}"), move || fetch_new(shared, results));
        }
        Some(receiver)
    }

    /// A new page frame: its requests go ahead of earlier frames' requests.
    pub fn next_frame(&mut self, scale: f32) {
        self.frame += 1;
        self.card_width = card_width(scale);
        if self.frame % 8 == 0 {
            self.shared.board().expire(self.frame);
        }
    }

    /// The width card posters are decoded at for the display.
    pub fn card_width(&self) -> u32 {
        self.card_width
    }

    /// The poster if ready; otherwise requested as on-screen.
    pub fn get(&mut self, url: &str, width: u32) -> Option<Arc<RenderImage>> {
        self.want(url, width, NOW)
    }

    /// The poster if ready; otherwise requested once, `rank` giving its distance from the screen.
    pub fn want(&mut self, url: &str, width: u32, rank: u8) -> Option<Arc<RenderImage>> {
        if url.is_empty() {
            return None;
        }
        let key = (url.to_owned(), width);
        if let Some(kept) = self.images.get_mut(&key) {
            kept.used = self.frame;
            return Some(kept.image.clone());
        }
        if self.failed.contains(&key) {
            return None;
        }
        self.stamp += 1;
        let ticket = Ticket { frame: self.frame, rank, stamp: self.stamp };
        if self.shared.board().want(&key, ticket) {
            self.shared.disk_ready.notify_one();
        }
        None
    }

    /// A poster arrived; evicted images are returned to be released.
    pub fn arrived(&mut self, key: Key, image: Option<Arc<RenderImage>>) -> Vec<Arc<RenderImage>> {
        self.shared.board().done(&key);
        let Some(image) = image else {
            self.failed.insert(key);
            return Vec::new();
        };
        let mut gone = Vec::new();
        if let Some(old) = self.images.insert(key, Kept { image, used: self.frame }) {
            gone.push(old.image);
        }
        while self.images.len() > CAPACITY {
            let oldest = self.images.iter().filter(|(_, k)| k.used < self.frame).min_by_key(|(_, k)| k.used).map(|(key, _)| key.clone());
            let Some(oldest) = oldest else { break };
            gone.extend(self.images.remove(&oldest).map(|k| k.image));
        }
        gone
    }

    /// Failed posters are requested again when next drawn.
    pub fn forget_failures(&mut self) {
        self.failed.clear();
    }

    /// Drops requests not yet started: the page they were for is gone.
    pub fn cancel_waiting(&mut self) {
        self.shared.board().cancel();
    }

    /// Returns everything kept, to be released.
    pub fn clear(&mut self) -> Vec<Arc<RenderImage>> {
        self.failed.clear();
        self.images.drain().map(|(_, kept)| kept.image).collect()
    }
}

fn wait_for(shared: &Shared, ready: &Condvar, take: fn(&mut Board) -> Option<(Key, Ticket)>) -> (Key, Ticket) {
    let mut board = shared.board();
    loop {
        if let Some(job) = take(&mut *board) {
            return job;
        }
        board = ready.wait(board).unwrap_or_else(|e| e.into_inner());
    }
}

/// What the disk cache has for a URL.
enum Cached {
    Bytes(Vec<u8>),
    /// A remote URL not fetched yet.
    Missing(url::Url),
    None,
}

fn cached(address: &str) -> Cached {
    let parsed = url::Url::parse(address).ok().filter(|u| u.scheme() == "http" || u.scheme() == "https");
    let Some(parsed) = parsed else {
        return std::fs::read(address).ok().filter(|b| !b.is_empty()).map_or(Cached::None, Cached::Bytes);
    };
    match std::fs::read(cache_file(&cache_folder(), &parsed)) {
        Ok(bytes) if !bytes.is_empty() => Cached::Bytes(bytes),
        _ => Cached::Missing(parsed),
    }
}

fn read_cached(shared: Arc<Shared>, results: UnboundedSender<Arrival>) {
    loop {
        let (key, ticket) = wait_for(&shared, &shared.disk_ready, Board::take_disk);
        let image = match cached(&key.0) {
            Cached::Bytes(bytes) => decode(&bytes, key.1),
            Cached::Missing(_) => {
                shared.board().to_network(key, ticket);
                shared.net_ready.notify_one();
                continue;
            }
            Cached::None => None,
        };
        if results.unbounded_send((key, image)).is_err() {
            return;
        }
    }
}

fn fetch_new(shared: Arc<Shared>, results: UnboundedSender<Arrival>) {
    loop {
        let (key, _) = wait_for(&shared, &shared.net_ready, Board::take_net);
        // Another request for the same URL at another width may have filled the cache meanwhile.
        let bytes = match cached(&key.0) {
            Cached::Bytes(bytes) => Some(bytes),
            Cached::Missing(url) => fetch(&shared, &url),
            Cached::None => None,
        };
        let image = bytes.and_then(|bytes| decode(&bytes, key.1));
        if results.unbounded_send((key, image)).is_err() {
            return;
        }
    }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn cache_folder() -> PathBuf {
    data_folder::root().join("logo-cache").join("vod-posters")
}

/// The poster cache file for a URL: logo-cache/vod-posters/{sha256 of the URL}.image.
pub fn cache_file(folder: &std::path::Path, address: &url::Url) -> PathBuf {
    folder.join(format!("{}.image", hex(&Sha256::digest(address.as_str().as_bytes()))))
}

/// One keep-alive connection pool for every download.
fn agent() -> &'static ureq::Agent {
    static AGENT: OnceLock<ureq::Agent> = OnceLock::new();
    AGENT.get_or_init(|| {
        ureq::AgentBuilder::new()
            .timeout_connect(Duration::from_secs(5))
            .timeout(Duration::from_secs(15))
            .max_idle_connections(64)
            .max_idle_connections_per_host(FETCHERS)
            .user_agent(DEFAULT_USER_AGENT)
            .build()
    })
}

fn hosts(shared: &Shared) -> MutexGuard<'_, Hosts> {
    shared.hosts.lock().unwrap_or_else(|e| e.into_inner())
}

/// Downloads into the cache, writing to a staging name and moving it into place.
fn fetch(shared: &Shared, address: &url::Url) -> Option<Vec<u8>> {
    let host = address.host_str().unwrap_or_default().to_owned();
    for attempt in 0..ATTEMPTS {
        if hosts(shared).is_down(&host, Instant::now()) {
            return None;
        }
        if attempt > 0 {
            std::thread::sleep(Duration::from_millis(300 * u64::from(attempt)));
        }
        match download(agent(), address) {
            Ok(Some(bytes)) => {
                hosts(shared).worked(&host);
                let folder = cache_folder();
                let file = cache_file(&folder, address);
                if std::fs::create_dir_all(&folder).is_ok() {
                    let staging = folder.join(format!(
                        "{}.{}.{:?}.new",
                        file.file_name().and_then(|n| n.to_str()).unwrap_or("poster"),
                        std::process::id(),
                        std::thread::current().id()
                    ));
                    if std::fs::write(&staging, &bytes).is_ok() && std::fs::rename(&staging, &file).is_err() {
                        let _ = std::fs::remove_file(&staging);
                    }
                }
                return Some(bytes);
            }
            // Too large, empty or refused: retrying would not help.
            Ok(None) => return None,
            Err(e) => {
                hosts(shared).failed(&host, Instant::now());
                log::info!("remote picture {address} could not be cached: {e}");
            }
        }
    }
    None
}

fn download(agent: &ureq::Agent, address: &url::Url) -> Result<Option<Vec<u8>>, Box<ureq::Error>> {
    let response = match agent.get(address.as_str()).call() {
        Ok(response) => response,
        Err(ureq::Error::Status(..)) => return Ok(None),
        Err(e) => return Err(Box::new(e)),
    };
    if response.header("Content-Length").and_then(|l| l.parse::<u64>().ok()).is_some_and(|l| l > LARGEST) {
        return Ok(None);
    }
    let mut bytes = Vec::new();
    if response.into_reader().take(LARGEST + 1).read_to_end(&mut bytes).is_err() {
        return Ok(None);
    }
    Ok((!bytes.is_empty() && bytes.len() as u64 <= LARGEST).then_some(bytes))
}

/// Size a picture is scaled to so it still covers a 2:3 box `width` wide, never upscaled.
fn fitted(from: (u32, u32), width: u32) -> (u32, u32) {
    let (w, h) = (f64::from(from.0.max(1)), f64::from(from.1.max(1)));
    let factor = (f64::from(width) / w).max(f64::from(width) * 1.5 / h);
    if factor >= 1. {
        return from;
    }
    (((w * factor).round() as u32).max(1), ((h * factor).round() as u32).max(1))
}

/// Decoded and downscaled, in the window's pixel order.
fn decode(bytes: &[u8], width: u32) -> Option<Arc<RenderImage>> {
    let picture = match image::load_from_memory(bytes) {
        Ok(picture) => picture,
        Err(e) => {
            log::info!("vod: a poster could not be decoded: {e}");
            return None;
        }
    };
    let size = fitted((picture.width(), picture.height()), width);
    let picture = if size != (picture.width(), picture.height()) { picture.thumbnail_exact(size.0, size.1) } else { picture };
    let mut buffer = picture.into_rgba8();
    for pixel in buffer.as_chunks_mut::<4>().0 {
        pixel.swap(0, 2);
    }
    Some(Arc::new(RenderImage::new(vec![image::Frame::new(buffer)])))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn image() -> Option<Arc<RenderImage>> {
        Some(Arc::new(RenderImage::new(Vec::<image::Frame>::new())))
    }

    fn key(name: &str) -> Key {
        (name.to_owned(), 140)
    }

    #[test]
    fn least_recent_posters_make_room() {
        let mut posters = Posters::default();
        let mut gone = 0;
        for n in 0..CAPACITY {
            gone += posters.arrived(key(&format!("u{n}")), image()).len();
        }
        assert_eq!(gone, 0);
        // All drawn in the current frame: nothing can be evicted yet.
        assert!(posters.arrived(key("extra"), image()).is_empty());
        posters.next_frame(1.);
        for n in 1..CAPACITY {
            assert!(posters.get(&format!("u{n}"), 140).is_some());
        }
        posters.next_frame(1.);
        assert_eq!(posters.arrived(key("new"), image()).len(), 2);
        assert!(!posters.images.contains_key(&key("u0")));
        assert!(posters.images.contains_key(&key("u1")));
    }

    #[test]
    fn failures_are_kept_until_forgotten() {
        let mut posters = Posters::default();
        posters.get("bad", 140);
        let taken = posters.shared.board().take_disk();
        assert_eq!(taken.map(|t| t.0), Some(key("bad")));
        posters.arrived(key("bad"), None);
        assert!(posters.get("bad", 140).is_none());
        assert!(posters.shared.board().disk.is_empty());
        posters.forget_failures();
        posters.get("bad", 140);
        assert!(posters.shared.board().disk.contains_key(&key("bad")));
    }

    #[test]
    fn one_request_per_poster() {
        let mut posters = Posters::default();
        posters.get("a", 140);
        posters.get("a", 140);
        posters.want("a", 140, LATER);
        posters.get("a", 280);
        let mut board = posters.shared.board();
        assert_eq!(board.disk.len(), 2);
        let (taken, ticket) = board.take_disk().unwrap();
        board.to_network(taken.clone(), ticket);
        assert!(!board.want(&taken, ticket));
        let (taken, _) = board.take_net().unwrap();
        assert!(!board.want(&taken, ticket));
        assert_eq!(board.disk.len() + board.net.len(), 1);
        board.done(&taken);
        assert!(board.want(&taken, ticket));
    }

    #[test]
    fn latest_and_nearest_go_first() {
        let mut posters = Posters::default();
        posters.want("old", 140, NOW);
        posters.next_frame(1.);
        posters.want("later", 140, LATER);
        posters.want("soon", 140, SOON);
        posters.want("first", 140, NOW);
        posters.want("second", 140, NOW);
        // Drawn again, closer than before.
        posters.want("later", 140, NOW);
        let mut board = posters.shared.board();
        let order: Vec<String> = std::iter::from_fn(|| board.take_disk().map(|(k, _)| k.0)).collect();
        assert_eq!(order, ["later", "first", "second", "soon", "old"]);
    }

    #[test]
    fn requests_nobody_draws_again_are_dropped() {
        let mut posters = Posters::default();
        posters.get("gone", 140);
        for _ in 0..STALE_FRAMES / 2 {
            posters.next_frame(1.);
            posters.get("kept", 140);
        }
        posters.get("gone", 140);
        for _ in 0..STALE_FRAMES + 8 {
            posters.next_frame(1.);
            posters.get("kept", 140);
        }
        let board = posters.shared.board();
        assert!(board.disk.contains_key(&key("kept")));
        assert!(!board.disk.contains_key(&key("gone")));
    }

    #[test]
    fn dead_hosts_rest() {
        let mut hosts = Hosts::default();
        let now = Instant::now();
        for _ in 0..HOST_FAILURES {
            assert!(!hosts.is_down("h", now));
            hosts.failed("h", now);
        }
        assert!(hosts.is_down("h", now));
        assert!(!hosts.is_down("other", now));
        assert!(!hosts.is_down("h", now + HOST_REST));
        hosts.worked("h");
        assert!(!hosts.is_down("h", now));
    }

    #[test]
    fn nearness_by_place() {
        assert_eq!(nearness(10., 50., 0., 100.), NOW);
        assert_eq!(nearness(-40., 0., 0., 100.), NOW);
        assert_eq!(nearness(150., 200., 0., 100.), SOON);
        assert_eq!(nearness(-150., -90., 0., 100.), SOON);
        assert_eq!(nearness(-150., -120., 0., 100.), LATER);
        assert_eq!(nearness(250., 300., 0., 100.), LATER);
    }

    #[test]
    fn card_widths_follow_the_display() {
        assert_eq!(card_width(1.), 140);
        assert_eq!(card_width(1.25), 180);
        assert_eq!(card_width(2.), 280);
        assert_eq!(card_width(0.5), 140);
    }

    #[test]
    fn scaled_to_cover_and_swapped() {
        assert_eq!(fitted((480, 720), 240), (240, 360));
        assert_eq!(fitted((1000, 500), 240), (720, 360));
        assert_eq!(fitted((100, 150), 240), (100, 150));
        let mut picture = image::RgbaImage::new(480, 720);
        picture.put_pixel(0, 0, image::Rgba([10, 20, 30, 255]));
        let mut png = Vec::new();
        image::DynamicImage::ImageRgba8(picture)
            .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
            .unwrap();
        let decoded = decode(&png, 240).unwrap();
        let size = decoded.size(0);
        assert_eq!((size.width.0, size.height.0), (240, 360));
        assert!(decode(b"not a picture", 240).is_none());
    }

    #[test]
    fn cache_names_are_the_address_hash() {
        let address = url::Url::parse("http://example.com/a b.jpg").unwrap();
        let file = cache_file(std::path::Path::new("x"), &address);
        let name = file.file_name().unwrap().to_str().unwrap();
        assert_eq!(name, format!("{}.image", hex(&Sha256::digest(b"http://example.com/a%20b.jpg"))));
    }
}
