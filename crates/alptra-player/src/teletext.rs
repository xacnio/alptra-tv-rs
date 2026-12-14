//! Teletext pages from the broadcast TS, decoded with FFmpeg's zvbi decoder.
//!
//! TS datagrams are filtered by pid, reassembled into PES packets and fed to the decoders. Pages are cached
//! from channel start since each only arrives once per carousel cycle.
//!
//! The decoder does not report which page it produced, so each decoder is pinned to one page. Decoders are
//! cheap; a small pool rotates across the carousel, and decoded pages stay cached after their decoder moves on.

use std::collections::{HashMap, HashSet};
use std::ffi::CString;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::ptr::null_mut;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime};

use ffmpeg_sys_next as ff;

/// Max concurrent page decoders (requested pages plus prefetch).
const LIVE_PAGES: usize = 16;
const FIRST_PAGE: i32 = 100;
const LAST_PAGE: i32 = 899;
const FILE_VERSION: i32 = 1;
const FLUSH_EVERY: Duration = Duration::from_secs(15);
/// .NET ticks (100 ns since 0001-01-01) at the Unix epoch; the cache file stores time in ticks.
const UNIX_EPOCH_TICKS: i64 = 621_355_968_000_000_000;

/// Rendered page, straight-alpha BGRA.
#[derive(Clone, Debug, PartialEq)]
pub struct TeletextPage {
    pub number: i32,
    pub width: u32,
    pub height: u32,
    pub bgra: Vec<u8>,
}

type PageFn = Box<dyn Fn(TeletextPage) + Send + Sync>;
type FailFn = Box<dyn Fn(String) + Send + Sync>;

pub struct TeletextReader {
    shared: Arc<Shared>,
    sender: Mutex<Option<Sender<Vec<u8>>>>,
    worker: Option<JoinHandle<()>>,
}

struct Shared {
    pid: u16,
    state: Mutex<State>,
    on_page: PageFn,
    on_failed: FailFn,
    failed: AtomicBool,
    dirty: AtomicBool,
    path: Mutex<Option<PathBuf>>,
}

struct State {
    pages: HashMap<i32, PageDecoder>,
    /// Decoded pages, compressed.
    cache: HashMap<i32, CachedPage>,
    seen: HashSet<i32>,
    since: Instant,
    first: i32,
    turn: Option<Duration>,
}

impl TeletextReader {
    /// Starts collecting pid `pid`. Requested pages go to `on_page` on the reader thread;
    /// `on_failed` is called once if the decoder cannot be opened.
    pub fn new(
        pid: u16,
        on_page: impl Fn(TeletextPage) + Send + Sync + 'static,
        on_failed: impl Fn(String) + Send + Sync + 'static,
    ) -> Self {
        let shared = Arc::new(Shared {
            pid,
            state: Mutex::new(State {
                pages: HashMap::new(),
                cache: HashMap::new(),
                seen: HashSet::new(),
                since: Instant::now(),
                first: 0,
                turn: None,
            }),
            on_page: Box::new(on_page),
            on_failed: Box::new(on_failed),
            failed: AtomicBool::new(false),
            dirty: AtomicBool::new(false),
            path: Mutex::new(None),
        });
        let (sender, receiver) = mpsc::channel::<Vec<u8>>();
        let worker = {
            let shared = shared.clone();
            std::thread::Builder::new()
                .name("teletext".into())
                .spawn(move || {
                    let mut assembler = PesAssembler::new(shared.pid);
                    let mut flushed = Instant::now();
                    loop {
                        match receiver.recv_timeout(Duration::from_secs(1)) {
                            Ok(datagram) => {
                                for pes in assembler.push_datagram(&datagram) {
                                    shared.decode(&pes);
                                }
                            }
                            Err(RecvTimeoutError::Timeout) => {}
                            Err(RecvTimeoutError::Disconnected) => return,
                        }
                        if flushed.elapsed() >= FLUSH_EVERY {
                            flushed = Instant::now();
                            shared.flush();
                        }
                    }
                })
                .ok()
        };
        Self { shared, sender: Mutex::new(Some(sender)), worker }
    }

    /// Queues a TS datagram; processing happens on the reader thread.
    pub fn feed(&self, datagram: &[u8]) {
        if let Some(sender) = self.sender.lock().unwrap().as_ref() {
            let _ = sender.send(datagram.to_vec());
        }
    }

    /// Requests a page: delivered immediately if cached, otherwise when broadcast.
    pub fn request(&self, page: i32) {
        let page = page.clamp(FIRST_PAGE, LAST_PAGE);
        let ready = {
            let mut state = self.shared.state.lock().unwrap();
            let ready = state.cache.get_mut(&page).map(|cached| {
                cached.used = Instant::now();
                cached.clone()
            });
            // Keep a decoder on the requested page so updates arrive.
            match state.pages.get_mut(&page) {
                Some(known) => {
                    known.used = Instant::now();
                    known.asked = true;
                }
                None => {
                    let mut decoder = PageDecoder::new(page);
                    decoder.asked = true;
                    state.pages.insert(page, decoder);
                    drop_oldest(&mut state.pages);
                }
            }
            ready
        };
        if let Some(cached) = ready {
            if let Some(shown) = cached.to_page(page) {
                (self.shared.on_page)(shown);
            }
        }
    }

    /// Whether a page is cached.
    pub fn has(&self, page: i32) -> bool {
        self.shared.state.lock().unwrap().cache.contains_key(&page)
    }

    /// Number of cached pages.
    pub fn count(&self) -> usize {
        self.shared.state.lock().unwrap().cache.len()
    }

    /// Persists pages to `path`: loads it now if newer than `keep_for`, then saves periodically.
    pub fn keep(&self, path: &Path, keep_for: Duration) {
        *self.shared.path.lock().unwrap() = Some(path.to_owned());
        self.load(path, keep_for);
    }

    /// Writes pages atomically (temp file, then rename).
    pub fn save(&self, path: &Path) {
        self.shared.save(path);
    }

    /// Loads cached pages from `path` unless older than `keep_for`.
    pub fn load(&self, path: &Path, keep_for: Duration) {
        let Ok(bytes) = std::fs::read(path) else { return };
        match read_pages(&bytes, keep_for, SystemTime::now()) {
            Ok(Some((pages, age))) => {
                let count = pages.len();
                self.shared.state.lock().unwrap().cache.extend(pages);
                log::info!("teletext: {count} pages from last time, {:.0} minutes old", age.as_secs_f64() / 60.0);
            }
            Ok(None) => log::info!("teletext: the pages kept are too old to use"),
            Err(e) => log::info!("teletext: kept pages not read: {e}"),
        }
    }

    /// Stops the reader thread and frees the decoders.
    pub fn stop(&mut self) {
        self.sender.lock().unwrap().take();
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
        self.shared.state.lock().unwrap().pages.clear();
    }
}

impl Drop for TeletextReader {
    fn drop(&mut self) {
        self.stop();
    }
}

impl Shared {
    fn flush(&self) {
        let path = self.path.lock().unwrap().clone();
        if let Some(path) = path {
            if self.dirty.swap(false, Ordering::SeqCst) {
                self.save(&path);
            }
        }
    }

    fn save(&self, path: &Path) {
        let pages: Vec<(i32, CachedPage)> =
            self.state.lock().unwrap().cache.iter().map(|(n, p)| (*n, p.clone())).collect();
        if pages.is_empty() {
            return;
        }
        let written = (|| -> std::io::Result<()> {
            if let Some(folder) = path.parent() {
                std::fs::create_dir_all(folder)?;
            }
            let working = path.with_extension("pages.part");
            std::fs::write(&working, write_pages(&pages, SystemTime::now()))?;
            std::fs::rename(&working, path)
        })();
        match written {
            Ok(()) => {
                let size = std::fs::metadata(path).map_or(0, |m| m.len() / 1024);
                log::info!("teletext: {} pages written, {size} KB", pages.len());
            }
            Err(e) => log::info!("teletext: pages not kept: {e}"),
        }
    }

    /// Strips the PES header and feeds the payload to every page decoder.
    fn decode(&self, pes: &[u8]) {
        let Some((pts, payload)) = split_pes(pes) else { return };
        let mut ready = Vec::new();
        let mut broken = false;
        {
            let mut state = self.state.lock().unwrap();
            collect(&mut state, payload);
            let numbers: Vec<i32> = state.pages.keys().copied().collect();
            for number in numbers {
                let Some(decoder) = state.pages.get_mut(&number) else { continue };
                let decoded = decoder.feed(payload, pts);
                broken |= decoder.broken;
                let Some((indices, palette, width, height)) = decoded else { continue };
                let asked = decoder.asked;
                let page = CachedPage::new(&indices, palette, width, height);
                let fresh = state.cache.insert(number, page.clone()).is_none();
                if fresh && state.cache.len() % 50 == 0 {
                    let bytes: usize = state.cache.values().map(CachedPage::bytes).sum();
                    log::info!("teletext: {} pages kept, {} KB, last {number}", state.cache.len(), bytes / 1024);
                }
                if asked {
                    ready.push((number, page));
                } else {
                    // Prefetched: keep the page, free the decoder slot for an uncached page.
                    state.pages.remove(&number);
                }
                self.dirty.store(true, Ordering::SeqCst);
            }
        }
        for (number, page) in ready {
            if let Some(shown) = page.to_page(number) {
                (self.on_page)(shown);
            }
        }
        if broken && !self.failed.swap(true, Ordering::SeqCst) {
            (self.on_failed)("the teletext decoder did not open".into());
        }
    }
}

/// Evicts least recently used decoders, preferring prefetch ones over requested ones.
fn drop_oldest(pages: &mut HashMap<i32, PageDecoder>) {
    while pages.len() > LIVE_PAGES {
        let Some(oldest) = pages.iter().min_by_key(|(_, d)| (d.asked, d.used)).map(|(n, _)| *n) else { return };
        pages.remove(&oldest);
    }
}

/// Starts decoders for page numbers seen in packet headers before their rows arrive, so after one
/// carousel cycle most pages are cached and open instantly.
fn collect(state: &mut State, payload: &[u8]) {
    for page in page_numbers(payload) {
        if state.seen.insert(page) {
            if state.seen.len() % 50 == 0 {
                log::info!(
                    "teletext: {} pages in the carousel after {:.0} s",
                    state.seen.len(),
                    state.since.elapsed().as_secs_f64()
                );
            }
        } else if page == state.first && state.turn.is_none() {
            let turn = state.since.elapsed();
            state.turn = Some(turn);
            log::info!("teletext: the carousel comes round in {:.0} s, {} pages", turn.as_secs_f64(), state.seen.len());
        }
        if state.first == 0 {
            state.first = page;
        }
        if state.pages.contains_key(&page) || state.cache.contains_key(&page) || state.pages.len() >= LIVE_PAGES {
            continue;
        }
        state.pages.insert(page, PageDecoder::new(page));
    }
}

/// Page numbers from header packets in a PES payload (data_identifier, then id/length/line data units).
pub fn page_numbers(payload: &[u8]) -> Vec<i32> {
    let mut pages = Vec::new();
    let mut at = 1;
    while at + 2 <= payload.len() {
        let unit = payload[at];
        let length = payload[at + 1] as usize;
        let from = at + 2;
        at = from + length;
        if at > payload.len() || length < 44 || !matches!(unit, 0x02 | 0x03) {
            continue;
        }
        // LSB first; the two bytes after the framing code carry magazine and packet number.
        let address = unham(payload[from + 2]) | (unham(payload[from + 3]) << 4);
        let magazine = address & 7;
        let packet = (address >> 3) & 0x1F;
        if packet != 0 {
            continue;
        }
        let units = unham(payload[from + 4]);
        let tens = unham(payload[from + 5]);
        if units > 9 || tens > 9 {
            continue;
        }
        pages.push(if magazine == 0 { 8 } else { magazine } * 100 + tens * 10 + units);
    }
    pages
}

/// Decodes a Hamming 8/4 byte (transmitted LSB first) to its four data bits.
pub fn unham(value: u8) -> i32 {
    let reversed = value.reverse_bits() as i32;
    // Data bits are at positions 2, 4, 6 and 8 of the code word.
    ((reversed >> 1) & 1) | (((reversed >> 3) & 1) << 1) | (((reversed >> 5) & 1) << 2) | (((reversed >> 7) & 1) << 3)
}

/// PES packet PTS (90 kHz) and payload.
pub fn split_pes(pes: &[u8]) -> Option<(i64, &[u8])> {
    if pes.len() < 9 || pes[0] != 0 || pes[1] != 0 || pes[2] != 1 {
        return None;
    }
    let payload = 9 + pes[8] as usize;
    if payload >= pes.len() {
        return None;
    }
    let mut pts = ff::AV_NOPTS_VALUE;
    if pes[7] & 0x80 != 0 && pes.len() > 13 {
        pts = (((pes[9] & 0x0E) as i64) << 29)
            | ((pes[10] as i64) << 22)
            | (((pes[11] & 0xFE) as i64) << 14)
            | ((pes[12] as i64) << 7)
            | ((pes[13] as i64) >> 1);
    }
    Some((pts, &pes[payload..]))
}

/// Reassembles PES packets of one pid from 188-byte TS packets.
pub struct PesAssembler {
    pid: u16,
    pes: Vec<u8>,
}

impl PesAssembler {
    pub fn new(pid: u16) -> Self {
        Self { pid, pes: Vec::with_capacity(4096) }
    }

    /// Returns PES packets completed by this datagram.
    pub fn push_datagram(&mut self, data: &[u8]) -> Vec<Vec<u8>> {
        let mut done = Vec::new();
        for packet in data.chunks_exact(188) {
            if packet[0] != 0x47 {
                continue;
            }
            let pid = (((packet[1] & 0x1F) as u16) << 8) | packet[2] as u16;
            if pid != self.pid {
                continue;
            }
            let start = packet[1] & 0x40 != 0;
            let control = (packet[3] >> 4) & 3;
            let mut from = 4;
            if control == 2 || control == 3 {
                from += packet[4] as usize + 1;
            }
            if control == 0 || control == 2 || from >= 188 {
                continue;
            }
            if start && !self.pes.is_empty() {
                done.push(std::mem::take(&mut self.pes));
            }
            self.pes.extend_from_slice(&packet[from..]);
        }
        done
    }
}

// --- page cache ---

/// Decoded page as deflate-compressed palette indices; pages are mostly flat colour, so a full carousel
/// takes a few megabytes.
#[derive(Clone)]
struct CachedPage {
    squeezed: Arc<Vec<u8>>,
    /// 0xAARRGGBB, 256 entries.
    palette: Arc<Vec<u32>>,
    width: u32,
    height: u32,
    used: Instant,
}

impl CachedPage {
    fn new(indices: &[u8], palette: Vec<u32>, width: u32, height: u32) -> Self {
        let mut squeeze = flate2::write::DeflateEncoder::new(Vec::new(), flate2::Compression::fast());
        let _ = squeeze.write_all(indices);
        let squeezed = squeeze.finish().unwrap_or_default();
        Self { squeezed: Arc::new(squeezed), palette: Arc::new(palette), width, height, used: Instant::now() }
    }

    fn bytes(&self) -> usize {
        self.squeezed.len() + self.palette.len() * 4
    }

    fn indices(&self) -> Vec<u8> {
        let mut indices = vec![0u8; self.width as usize * self.height as usize];
        let mut open = flate2::read::DeflateDecoder::new(self.squeezed.as_slice());
        let mut at = 0;
        while at < indices.len() {
            match open.read(&mut indices[at..]) {
                Ok(0) | Err(_) => break,
                Ok(read) => at += read,
            }
        }
        indices
    }

    fn to_page(&self, number: i32) -> Option<TeletextPage> {
        if self.width == 0 || self.height == 0 {
            return None;
        }
        let indices = self.indices();
        let mut bgra = Vec::with_capacity(indices.len() * 4);
        for index in indices {
            let colour = self.palette.get(index as usize).copied().unwrap_or(0);
            bgra.extend_from_slice(&colour.to_le_bytes());
        }
        Some(TeletextPage { number, width: self.width, height: self.height, bgra })
    }
}

fn ticks(at: SystemTime) -> i64 {
    match at.duration_since(SystemTime::UNIX_EPOCH) {
        Ok(since) => UNIX_EPOCH_TICKS + (since.as_nanos() / 100) as i64,
        Err(before) => UNIX_EPOCH_TICKS - (before.duration().as_nanos() / 100) as i64,
    }
}

/// Cache file layout (little-endian): version, timestamp, count, then per page: number, width, height,
/// 256-entry palette, compressed length and data.
fn write_pages(pages: &[(i32, CachedPage)], now: SystemTime) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(&FILE_VERSION.to_le_bytes());
    out.extend_from_slice(&ticks(now).to_le_bytes());
    out.extend_from_slice(&(pages.len() as i32).to_le_bytes());
    for (number, page) in pages {
        out.extend_from_slice(&number.to_le_bytes());
        out.extend_from_slice(&(page.width as i32).to_le_bytes());
        out.extend_from_slice(&(page.height as i32).to_le_bytes());
        for i in 0..256 {
            out.extend_from_slice(&page.palette.get(i).copied().unwrap_or(0).to_le_bytes());
        }
        out.extend_from_slice(&(page.squeezed.len() as i32).to_le_bytes());
        out.extend_from_slice(&page.squeezed);
    }
    out
}

/// Parses a cache file; returns pages and age, or `None` if older than `keep_for`.
fn read_pages(bytes: &[u8], keep_for: Duration, now: SystemTime) -> Result<Option<(Vec<(i32, CachedPage)>, Duration)>, String> {
    let mut at = 0;
    let mut take = |n: usize| -> Result<&[u8], String> {
        let slice = bytes.get(at..at + n).ok_or("the file ends early")?;
        at += n;
        Ok(slice)
    };
    let int = |b: &[u8]| i32::from_le_bytes(b.try_into().unwrap_or_default());
    if int(take(4)?) != FILE_VERSION {
        return Err("another version".into());
    }
    let written = i64::from_le_bytes(take(8)?.try_into().unwrap_or_default());
    let age = Duration::from_nanos((ticks(now) - written).max(0) as u64 * 100);
    if age > keep_for {
        return Ok(None);
    }
    let count = int(take(4)?).max(0);
    let mut pages = Vec::with_capacity(count as usize);
    for _ in 0..count {
        let number = int(take(4)?);
        let width = int(take(4)?).max(0) as u32;
        let height = int(take(4)?).max(0) as u32;
        let palette: Vec<u32> = take(1024)?.chunks_exact(4).map(|c| u32::from_le_bytes(c.try_into().unwrap())).collect();
        let length = int(take(4)?).max(0) as usize;
        let squeezed = take(length)?.to_vec();
        let page = CachedPage {
            squeezed: Arc::new(squeezed),
            palette: Arc::new(palette),
            width,
            height,
            used: Instant::now(),
        };
        pages.push((number, page));
    }
    Ok(Some((pages, age)))
}

// --- per-page decoder ---

struct PageDecoder {
    page: i32,
    codec: *mut ff::AVCodecContext,
    tried: bool,
    broken: bool,
    used: Instant,
    /// Requested by the user rather than prefetched.
    asked: bool,
}

// SAFETY: only used under the reader's lock.
unsafe impl Send for PageDecoder {}

impl PageDecoder {
    fn new(page: i32) -> Self {
        Self { page, codec: null_mut(), tried: false, broken: false, used: Instant::now(), asked: false }
    }

    fn open(&mut self) -> bool {
        if !self.codec.is_null() {
            return true;
        }
        if self.tried {
            return false;
        }
        self.tried = true;
        unsafe {
            let codec = ff::avcodec_find_decoder_by_name(c"libzvbi_teletextdec".as_ptr());
            if codec.is_null() {
                self.broken = true;
                return false;
            }
            self.codec = ff::avcodec_alloc_context3(codec);
            if self.codec.is_null() {
                self.broken = true;
                return false;
            }
            (*self.codec).pkt_timebase = ff::AVRational { num: 1, den: 90_000 };
            let mut options: *mut ff::AVDictionary = null_mut();
            let page = CString::new(self.page.to_string()).unwrap_or_default();
            ff::av_dict_set(&mut options, c"txt_page".as_ptr(), page.as_ptr(), 0);
            ff::av_dict_set(&mut options, c"txt_format".as_ptr(), c"bitmap".as_ptr(), 0);
            // Opaque full page including the header row; shown standalone, not over video.
            ff::av_dict_set(&mut options, c"txt_transparent".as_ptr(), c"0".as_ptr(), 0);
            ff::av_dict_set(&mut options, c"txt_chop_top".as_ptr(), c"0".as_ptr(), 0);
            ff::av_dict_set(&mut options, c"txt_duration".as_ptr(), c"0".as_ptr(), 0);
            let opened = ff::avcodec_open2(self.codec, codec, &mut options);
            ff::av_dict_free(&mut options);
            if opened < 0 {
                self.broken = true;
                ff::avcodec_free_context(&mut self.codec);
                return false;
            }
        }
        true
    }

    /// Returns the page if this payload completes it: indices, palette (0xAARRGGBB), width, height.
    fn feed(&mut self, payload: &[u8], pts: i64) -> Option<(Vec<u8>, Vec<u32>, u32, u32)> {
        if !self.open() {
            return None;
        }
        unsafe {
            // Use an owned packet buffer; the decoder may keep a reference past the call.
            let mut packet = ff::av_packet_alloc();
            if packet.is_null() {
                return None;
            }
            let result = (|| {
                if ff::av_new_packet(packet, payload.len() as i32) < 0 {
                    return None;
                }
                std::ptr::copy_nonoverlapping(payload.as_ptr(), (*packet).data, payload.len());
                (*packet).pts = pts;
                let mut subtitle: ff::AVSubtitle = std::mem::zeroed();
                let mut got = 0;
                if ff::avcodec_decode_subtitle2(self.codec, &mut subtitle, &mut got, packet) < 0 || got == 0 {
                    return None;
                }
                let read = read_page(&subtitle);
                ff::avsubtitle_free(&mut subtitle);
                read
            })();
            ff::av_packet_free(&mut packet);
            result
        }
    }
}

impl Drop for PageDecoder {
    fn drop(&mut self) {
        if !self.codec.is_null() {
            unsafe { ff::avcodec_free_context(&mut self.codec) };
        }
    }
}

unsafe fn read_page(subtitle: &ff::AVSubtitle) -> Option<(Vec<u8>, Vec<u32>, u32, u32)> {
    if subtitle.num_rects == 0 || subtitle.rects.is_null() {
        return None;
    }
    let rect = (*subtitle.rects).as_ref()?;
    if rect.w <= 0 || rect.h <= 0 || rect.data[0].is_null() || rect.data[1].is_null() {
        return None;
    }
    let (width, height) = (rect.w as usize, rect.h as usize);
    let stride = rect.linesize[0] as usize;
    let mut indices = vec![0u8; width * height];
    for y in 0..height {
        let row = std::slice::from_raw_parts(rect.data[0].add(y * stride), width);
        indices[y * width..(y + 1) * width].copy_from_slice(row);
    }
    // Copy only `nb_colors` entries; the source palette may be shorter than 256.
    let mut palette = vec![0u32; 256];
    let count = rect.nb_colors.clamp(0, 256) as usize;
    let table = std::slice::from_raw_parts(rect.data[1] as *const u32, count);
    palette[..count].copy_from_slice(table);
    Some((indices, palette, width as u32, height as u32))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Hamming 8/4 encoding as carried in a DVB data unit (bit-reversed).
    fn ham(data: i32) -> u8 {
        let d = |i: i32| (data >> i) & 1;
        let (d1, d2, d3, d4) = (d(0), d(1), d(2), d(3));
        let p1 = 1 ^ d1 ^ d3 ^ d4;
        let p2 = 1 ^ d1 ^ d2 ^ d4;
        let p3 = 1 ^ d1 ^ d2 ^ d3;
        let p4 = 1 ^ p1 ^ d1 ^ p2 ^ d2 ^ p3 ^ d3 ^ d4;
        let bits = [p1, d1, p2, d2, p3, d3, p4, d4];
        let line = bits.iter().enumerate().fold(0u8, |byte, (i, b)| byte | ((*b as u8) << i));
        line.reverse_bits()
    }

    fn unit(magazine: i32, packet: i32, page: i32) -> Vec<u8> {
        let address = (magazine & 7) | (packet << 3);
        let mut line = vec![0u8; 44];
        line[0] = 0xE4;
        line[1] = 0xE4;
        line[2] = ham(address & 0xF);
        line[3] = ham(address >> 4);
        line[4] = ham(page % 10);
        line[5] = ham(page / 10 % 10);
        let mut unit = vec![0x02, 44];
        unit.extend(line);
        unit
    }

    #[test]
    fn hamming_reads_back() {
        for data in 0..16 {
            assert_eq!(unham(ham(data)), data, "{data}");
        }
    }

    #[test]
    fn page_numbers_from_headers() {
        let mut payload = vec![0x10];
        payload.extend(unit(1, 0, 0));
        payload.extend(unit(0, 0, 99));
        payload.extend(unit(3, 0, 42));
        // A row packet (not a header) and a unit too short to be a line.
        payload.extend(unit(2, 1, 0));
        payload.extend([0x02, 3, 0, 0, 0]);
        assert_eq!(page_numbers(&payload), vec![100, 899, 342]);
    }

    #[test]
    fn pes_is_put_back_together() {
        let pid = 0x0123u16;
        let packet = |start: bool, fill: u8| {
            let mut p = vec![0x47, ((pid >> 8) as u8) | if start { 0x40 } else { 0 }, pid as u8, 0x10];
            p.resize(188, fill);
            p
        };
        let mut other = packet(true, 9);
        other[2] = 0x55;
        let mut assembler = PesAssembler::new(pid);
        let mut datagram = packet(true, 1);
        datagram.extend(other);
        datagram.extend(packet(false, 2));
        assert!(assembler.push_datagram(&datagram).is_empty());
        let done = assembler.push_datagram(&packet(true, 3));
        assert_eq!(done.len(), 1);
        assert_eq!(done[0].len(), 2 * 184);
        assert!(done[0][..184].iter().all(|b| *b == 1) && done[0][184..].iter().all(|b| *b == 2));
    }

    #[test]
    fn pes_header_and_time() {
        let pts: i64 = 0x1_2345_6789;
        let mut pes = vec![0, 0, 1, 0xBD, 0, 0, 0x80, 0x80, 5];
        pes.push(0x21 | (((pts >> 30) as u8 & 7) << 1));
        pes.push((pts >> 22) as u8);
        pes.push((((pts >> 15) as u8) << 1) | 1);
        pes.push((pts >> 7) as u8);
        pes.push(((pts as u8) << 1) | 1);
        pes.extend([0x10, 0xAA]);
        let (read, payload) = split_pes(&pes).unwrap();
        assert_eq!(read, pts);
        assert_eq!(payload, &[0x10, 0xAA]);
        assert!(split_pes(&[0, 0, 2, 0, 0, 0, 0, 0, 0, 0]).is_none());
    }

    #[test]
    fn pages_squeeze_and_file_round_trip() {
        let (width, height) = (8u32, 4u32);
        let indices: Vec<u8> = (0..width * height).map(|i| (i % 3) as u8).collect();
        let mut palette = vec![0u32; 256];
        palette[1] = 0xFF11_2233;
        palette[2] = 0x8044_5566;
        let page = CachedPage::new(&indices, palette, width, height);
        assert_eq!(page.indices(), indices);
        let shown = page.to_page(100).unwrap();
        assert_eq!(&shown.bgra[4..8], &[0x33, 0x22, 0x11, 0xFF]);
        assert_eq!(&shown.bgra[8..12], &[0x66, 0x55, 0x44, 0x80]);

        let now = SystemTime::now();
        let bytes = write_pages(&[(100, page.clone()), (101, page)], now);
        let later = now + Duration::from_secs(60);
        let (pages, age) = read_pages(&bytes, Duration::from_secs(3600), later).unwrap().unwrap();
        assert_eq!(pages.len(), 2);
        assert!((age.as_secs_f64() - 60.0).abs() < 1.0);
        assert_eq!(pages[1].1.to_page(101).unwrap().bgra, shown.bgra);
        assert!(read_pages(&bytes, Duration::from_secs(30), later).unwrap().is_none());
        assert!(read_pages(&bytes[..20], Duration::from_secs(3600), later).is_err());
        // .NET ticks: 2001-01-01 is 631139040000000000.
        let y2001 = SystemTime::UNIX_EPOCH + Duration::from_secs(978_307_200);
        assert_eq!(ticks(y2001), 631_139_040_000_000_000);
    }
}
