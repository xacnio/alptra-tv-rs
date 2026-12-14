//! A live MPEG-TS channel read here rather than by the player, so playback starts where the broadcast is now.
//!
//! A panel sends a new connection the last 12-20 s at once from a key frame, then real time; a player given the
//! address stays that far behind. Packets are kept with their key frames and audio/video progress, and the
//! player gets a reader from the first key frame for a quick picture, then from the newest one the audio covers.

use std::collections::{HashMap, VecDeque};
use std::io::{self, Read};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::Result;

use super::models::IptvError;
use super::yt_dlp::{sleep_unless, Cancelled, LogFn};

pub const PACKET_SIZE: usize = 188;

const BLOCK_PACKETS: i64 = 4096;
const BLOCK_BYTES: usize = BLOCK_PACKETS as usize * PACKET_SIZE;

/// At most this much is kept, whatever a reader still wants: about a minute and a half of HD.
const MAX_PACKETS: i64 = 96 * 1024 * 1024 / PACKET_SIZE as i64;

/// The recent past kept for an edge a little behind the newest.
const KEEP_SECONDS: f64 = 15.0;

/// A 33-bit PTS in seconds.
const WRAP: f64 = (1u64 << 33) as f64 / 90_000.0;

const NULL_PACKET: [u8; PACKET_SIZE] = {
    let mut packet = [0xFFu8; PACKET_SIZE];
    packet[0] = 0x47;
    packet[1] = 0x1F;
    packet[2] = 0xFF;
    packet[3] = 0x10;
    packet
};

/// A video key frame: where it starts in the stream, and when it is shown, in seconds.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LiveKeyframe {
    pub packet: i64,
    pub pts: f64,
}

/// The newest place a reader can start: a key frame the audio has already reached, so the sound starts
/// with the picture.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LiveEdge {
    pub keyframe: LiveKeyframe,
    pub newest_video: f64,
    pub newest_audio: f64,
}

impl LiveEdge {
    /// How far behind the newest video a reader from this key frame starts.
    pub fn behind(&self) -> f64 {
        self.newest_video - self.keyframe.pts
    }
}

/// Opens the transport stream of a protocol-specific follower; the flag is raised when it is to stop.
pub type StreamFactory = Box<dyn Fn(&AtomicBool) -> Result<Box<dyn Read + Send>> + Send + Sync>;

enum First {
    Pending,
    Done(Option<LiveKeyframe>),
    Failed(anyhow::Error),
    Cancelled,
}

struct State {
    blocks: VecDeque<Box<[u8]>>,
    keyframes: Vec<LiveKeyframe>,
    /// Where each attached reader is, in bytes.
    readers: HashMap<u64, i64>,
    progress: Vec<(f64, f64)>,
    arrivals: Vec<(f64, i64)>,
    bytes_in: i64,
    clocks: HashMap<i32, (f64, f64)>,
    carry: [u8; PACKET_SIZE],
    spare: Option<Box<[u8]>>,
    first: i64,
    count: i64,
    carry_length: usize,
    skipped_bytes: i64,
    /// Packets seen one after another in step, and whether enough have been to call this a transport
    /// stream. One byte in 256 of anything is 0x47, so a single one proves nothing.
    sync_run: i32,
    transport_stream: bool,
    pat: Option<Vec<u8>>,
    pmt: Option<Vec<u8>>,
    pmt_pid: i32,
    video_pid: i32,
    audio_pid: i32,
    video_type: i32,
    pmt_known: bool,
    newest_video: f64,
    newest_audio: f64,
    segment_start: i64,
    drop_until_video_after: f64,
    // The video frame being looked into for its first slice.
    unit_tail: [u8; 7],
    unit_packet: i64,
    unit_pts: f64,
    unit_scanned: usize,
    unit_tail_length: usize,
    unit_decided: bool,
    ended: bool,
    disposed: bool,
    first_keyframe: First,
}

impl State {
    fn new() -> Self {
        Self {
            blocks: VecDeque::new(),
            keyframes: Vec::new(),
            readers: HashMap::new(),
            progress: Vec::new(),
            arrivals: Vec::new(),
            bytes_in: 0,
            clocks: HashMap::new(),
            carry: [0; PACKET_SIZE],
            spare: None,
            first: 0,
            count: 0,
            carry_length: 0,
            skipped_bytes: 0,
            sync_run: 0,
            transport_stream: false,
            pat: None,
            pmt: None,
            pmt_pid: -1,
            video_pid: -1,
            audio_pid: -1,
            video_type: -1,
            pmt_known: false,
            newest_video: f64::NAN,
            newest_audio: f64::NAN,
            segment_start: 0,
            drop_until_video_after: f64::NAN,
            unit_tail: [0; 7],
            unit_packet: -1,
            unit_pts: f64::NAN,
            unit_scanned: 0,
            unit_tail_length: 0,
            unit_decided: true,
            ended: false,
            disposed: false,
            first_keyframe: First::Pending,
        }
    }

    fn set_first(&mut self, value: First) {
        if matches!(self.first_keyframe, First::Pending) {
            self.first_keyframe = value;
        }
    }
}

struct Inner {
    url: String,
    user_agent: String,
    referrer: String,
    factory: Option<StreamFactory>,
    log: Option<LogFn>,
    failed: Mutex<Vec<LogFn>>,
    state: Mutex<State>,
    changed: Condvar,
    stop: AtomicBool,
    clock: OnceLock<Instant>,
    next_reader: AtomicU64,
}

impl Inner {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn say(&self, line: &str) {
        if let Some(log) = &self.log {
            log(line);
        }
    }

    fn elapsed(&self) -> f64 {
        self.clock.get().map(|c| c.elapsed().as_secs_f64()).unwrap_or(0.0)
    }

    fn set_first(&self, value: First) {
        self.lock().set_first(value);
        self.changed.notify_all();
    }
}

pub struct LiveTransportStream {
    inner: Arc<Inner>,
}

impl LiveTransportStream {
    pub fn new(url: &str, user_agent: &str, referrer: &str, log: Option<LogFn>) -> Self {
        Self::build(url, user_agent, referrer, None, log)
    }

    /// Reads a transport stream supplied by a protocol-specific follower, identified by `url`.
    pub fn with_factory(url: &str, factory: StreamFactory, log: Option<LogFn>) -> Self {
        Self::build(url, "", "", Some(factory), log)
    }

    fn build(url: &str, user_agent: &str, referrer: &str, factory: Option<StreamFactory>, log: Option<LogFn>) -> Self {
        Self {
            inner: Arc::new(Inner {
                url: url.into(),
                user_agent: user_agent.into(),
                referrer: referrer.into(),
                factory,
                log,
                failed: Mutex::new(Vec::new()),
                state: Mutex::new(State::new()),
                changed: Condvar::new(),
                stop: AtomicBool::new(false),
                clock: OnceLock::new(),
                next_reader: AtomicU64::new(1),
            }),
        }
    }

    pub fn url(&self) -> &str {
        &self.inner.url
    }

    /// Called, on a worker thread, when the connection is lost for good.
    pub fn on_failed(&self, listener: impl Fn(&str) + Send + Sync + 'static) {
        self.inner.failed.lock().unwrap_or_else(|e| e.into_inner()).push(Arc::new(listener));
    }

    pub fn is_alive(&self) -> bool {
        let state = self.inner.lock();
        !state.disposed && !state.ended
    }

    pub fn newest_video(&self) -> f64 {
        self.inner.lock().newest_video
    }

    pub fn newest_audio(&self) -> f64 {
        self.inner.lock().newest_audio
    }

    /// Whether the backlog is in: over the last second the video has arrived no faster than it plays. A
    /// panel sends in bursts of most of a second, so a shorter look mistakes one for the backlog.
    pub fn settled(&self) -> bool {
        let state = self.inner.lock();
        let progress = &state.progress;
        if progress.len() < 2 {
            return false;
        }
        let (wall, pts) = progress[progress.len() - 1];
        for &(then_wall, then_pts) in progress[..progress.len() - 1].iter().rev() {
            if wall - then_wall >= 1.0 {
                return (pts - then_pts) - (wall - then_wall) < 0.35;
            }
        }
        false
    }

    /// The deepest the stream has fallen behind real time in the last ten seconds: how far the video's lead
    /// over the clock has dipped from its highest. Playback kept closer than this runs dry between bursts.
    pub fn arrival_jitter(&self) -> f64 {
        let state = self.inner.lock();
        if state.progress.len() < 2 {
            return 0.0;
        }
        let now = state.progress[state.progress.len() - 1].0;
        let (mut peak, mut deepest) = (f64::NEG_INFINITY, 0.0f64);
        for &(wall, pts) in &state.progress {
            if now - wall > 10.0 {
                continue;
            }
            let lead = pts - wall;
            peak = peak.max(lead);
            deepest = deepest.max(peak - lead);
        }
        deepest
    }

    /// Where the channel is live now, as a PTS in seconds: the furthest the video led the clock over the last ten
    /// seconds, carried on to now (the newest video alone jumps with each burst).
    pub fn estimated_live_pts(&self, now: Option<f64>) -> f64 {
        let state = self.inner.lock();
        let Some(&(latest, _)) = state.progress.last() else {
            return f64::NAN;
        };
        let peak = state
            .progress
            .iter()
            .filter(|(wall, _)| latest - wall <= 10.0)
            .map(|(wall, pts)| pts - wall)
            .fold(f64::NEG_INFINITY, f64::max);
        peak + now.unwrap_or_else(|| self.inner.elapsed())
    }

    /// The oldest key frame shown after `pts` whose audio has already arrived, less `audio_margin` seconds:
    /// where picture newer than a moment starts, once it is here. After a new timeline, the first on it.
    pub fn first_keyframe_after(&self, pts: f64, audio_margin: f64) -> Option<LiveKeyframe> {
        let state = self.inner.lock();
        if state.disposed || state.newest_video.is_nan() {
            return None;
        }
        let reach = reach(&state) - audio_margin;
        // The channel restarted on another clock: what came before means nothing.
        let restarted = state.newest_video < pts - 10.0;
        for frame in &state.keyframes {
            if frame.packet < state.first || frame.packet < state.segment_start {
                continue;
            }
            if frame.pts > reach {
                break;
            }
            if restarted || frame.pts > pts {
                return Some(*frame);
            }
        }
        None
    }

    /// What has arrived from the network over the last five seconds, in kilobits a second.
    pub fn received_kbps(&self) -> f64 {
        let state = self.inner.lock();
        if state.arrivals.len() < 2 {
            return 0.0;
        }
        let (first_wall, first_bytes) = state.arrivals[0];
        let (last_wall, last_bytes) = state.arrivals[state.arrivals.len() - 1];
        if last_wall - first_wall < 0.5 {
            0.0
        } else {
            (last_bytes - first_bytes) as f64 * 8.0 / 1000.0 / (last_wall - first_wall)
        }
    }

    pub fn first_packet(&self) -> i64 {
        self.inner.lock().first
    }

    pub fn packet_count(&self) -> i64 {
        self.inner.lock().count
    }

    pub fn oldest_keyframe(&self) -> Option<LiveKeyframe> {
        self.inner.lock().keyframes.first().copied()
    }

    /// The usual distance between the key frames kept, in seconds.
    pub fn keyframe_spacing(&self) -> f64 {
        let state = self.inner.lock();
        if state.keyframes.len() < 3 {
            return f64::NAN;
        }
        let mut gaps: Vec<f64> = state.keyframes.windows(2).map(|w| w[1].pts - w[0].pts).collect();
        gaps.sort_by(f64::total_cmp);
        gaps[gaps.len() / 2]
    }

    /// Connects and waits for the first key frame. None means the address does not carry a transport
    /// stream, and the player should be given the address.
    pub fn start(&self, timeout: Duration, cancel: &AtomicBool) -> Result<Option<LiveKeyframe>> {
        self.inner.clock.get_or_init(Instant::now);
        let inner = self.inner.clone();
        thread::spawn(move || run(&inner));

        let deadline = Instant::now() + timeout;
        let mut state = self.inner.lock();
        loop {
            match std::mem::replace(&mut state.first_keyframe, First::Pending) {
                First::Pending => {}
                First::Done(frame) => {
                    state.first_keyframe = First::Done(frame);
                    return Ok(frame);
                }
                First::Failed(error) => {
                    state.first_keyframe = First::Failed(anyhow::anyhow!("{error}"));
                    return Err(error);
                }
                First::Cancelled => {
                    state.first_keyframe = First::Cancelled;
                    return Err(Cancelled.into());
                }
            }
            if cancel.load(Ordering::SeqCst) {
                return Err(Cancelled.into());
            }
            let now = Instant::now();
            if now >= deadline {
                return Err(IptvError::new("The server did not answer in time.").into());
            }
            let wait = (deadline - now).min(Duration::from_millis(50));
            state = self.inner.changed.wait_timeout(state, wait).map(|(g, _)| g).unwrap_or_else(|e| e.into_inner().0);
        }
    }

    /// The newest key frame the audio has reached, less `margin` seconds. On some channels the audio is sent
    /// seconds after its picture, and a reader from the newest video would start without sound.
    pub fn find_edge(&self, margin: f64) -> Option<LiveEdge> {
        let state = self.inner.lock();
        if state.disposed || state.newest_video.is_nan() {
            return None;
        }
        let reach = reach(&state) - margin;
        for frame in state.keyframes.iter().rev() {
            if frame.packet < state.first || frame.packet < state.segment_start {
                break;
            }
            if frame.pts <= reach {
                return Some(LiveEdge {
                    keyframe: *frame,
                    newest_video: state.newest_video,
                    newest_audio: state.newest_audio,
                });
            }
        }
        None
    }

    /// The stream from a key frame on, the tables first, for as long as it runs.
    pub fn open_reader(&self, from: LiveKeyframe) -> LiveReader {
        let mut state = self.inner.lock();
        let mut header = state.pat.clone().unwrap_or_default();
        header.extend_from_slice(state.pmt.as_deref().unwrap_or_default());
        let id = self.inner.next_reader.fetch_add(1, Ordering::SeqCst);
        let at = from.packet * PACKET_SIZE as i64;
        if !state.disposed {
            state.readers.insert(id, at);
        }
        LiveReader {
            inner: self.inner.clone(),
            id,
            header,
            header_sent: 0,
            served: 0,
            at,
            start_pts: from.pts,
            detached: false,
        }
    }

    pub fn dispose(&self) {
        {
            let mut state = self.inner.lock();
            if state.disposed {
                return;
            }
            state.disposed = true;
            state.blocks.clear();
            state.spare = None;
            state.keyframes.clear();
            state.readers.clear();
            state.set_first(First::Cancelled);
        }
        self.inner.changed.notify_all();
        // The connection goes as soon as the reading thread wakes: a panel that allows one connection
        // refuses the next channel for as long as it still counts this one.
        self.inner.stop.store(true, Ordering::SeqCst);
    }

    /// A new connection sends the backlog again. Nothing is taken until a key frame newer than the newest
    /// video, so what is kept is not added twice.
    pub fn resume_after_reconnect(&self) {
        resume_after_reconnect(&self.inner);
    }

    /// Takes what arrived. False when it is plainly not a transport stream.
    pub fn ingest(&self, data: &[u8], wall: f64) -> bool {
        ingest(&self.inner, data, wall)
    }
}

impl Drop for LiveTransportStream {
    fn drop(&mut self) {
        self.dispose();
    }
}

fn reach(state: &State) -> f64 {
    if state.audio_pid >= 0 && !state.newest_audio.is_nan() {
        state.newest_audio.min(state.newest_video)
    } else {
        state.newest_video
    }
}

// --- network ---

fn http() -> &'static ureq::Agent {
    static AGENT: OnceLock<ureq::Agent> = OnceLock::new();
    // A read that waits ten seconds is a server that stopped sending without closing: asked again.
    AGENT.get_or_init(|| {
        ureq::AgentBuilder::new()
            .timeout_connect(Duration::from_secs(10))
            .timeout_read(Duration::from_secs(10))
            .timeout_write(Duration::from_secs(20))
            .build()
    })
}

fn run(inner: &Arc<Inner>) {
    let mut failures = 0;
    while !inner.stop.load(Ordering::SeqCst) {
        let before = inner.lock().bytes_in;
        match attempt(inner) {
            Ok(true) => {
                if inner.lock().bytes_in > before {
                    failures = 0;
                }
                if inner.lock().count == 0 {
                    inner.set_first(First::Done(None));
                    return;
                }
                inner.say("iptv live: the server closed the stream");
            }
            Ok(false) => return,
            Err(_) if inner.stop.load(Ordering::SeqCst) => return,
            Err(e) => {
                let known = e.downcast_ref::<IptvError>();
                inner.say(&format!("iptv live: {}", known.map(IptvError::spelled).unwrap_or_else(|| e.to_string())));
                // A 503 at the start is most often the account's one connection still counted for a player
                // just closed, which the panel lets go of after a few seconds: asked again for about eight.
                let tries = if known.is_some_and(|k| k.detail == "HTTP 503") { 6 } else { 2 };
                let mut state = inner.lock();
                if matches!(state.first_keyframe, First::Pending) && failures >= tries {
                    state.set_first(First::Failed(e));
                    drop(state);
                    inner.changed.notify_all();
                    return;
                }
            }
        }

        if inner.stop.load(Ordering::SeqCst) {
            return;
        }
        failures += 1;
        if failures > 5 {
            {
                let mut state = inner.lock();
                state.ended = true;
                state.set_first(First::Failed(IptvError::new("The stream ended").into()));
            }
            inner.changed.notify_all();
            let listeners: Vec<LogFn> = inner.failed.lock().map(|l| l.clone()).unwrap_or_default();
            for listener in listeners {
                listener("The stream ended");
            }
            return;
        }

        resume_after_reconnect(inner);
        // A refused stream (503) is usually the last connection not yet let go.
        let delay = if failures == 1 { 400 } else { 800 * (failures - 1) };
        if !sleep_unless(Duration::from_millis(delay as u64), &[&inner.stop]) {
            return;
        }
    }
}

/// One connection read to its end. Ok(false): nothing more is to be done.
fn attempt(inner: &Arc<Inner>) -> Result<bool> {
    if let Some(factory) = &inner.factory {
        // A protocol follower may wait through a marked advert break, so it has no stall timeout.
        let body = factory(&inner.stop)?;
        return read_body(inner, body);
    }

    let response = connect(inner)?;
    let media_type = response
        .header("Content-Type")
        .map(|t| t.split(';').next().unwrap_or_default().trim().to_owned())
        .filter(|t| !t.is_empty());
    if inner.lock().count == 0 && !may_be_transport_stream(media_type.as_deref()) {
        inner.say(&format!("iptv live: {} is not a transport stream", media_type.unwrap_or_default()));
        inner.set_first(First::Done(None));
        return Ok(false);
    }
    read_body(inner, Box::new(response.into_reader()))
}

fn read_body(inner: &Arc<Inner>, mut body: Box<dyn Read + Send>) -> Result<bool> {
    let mut buffer = vec![0u8; 64 * 1024];
    loop {
        if inner.stop.load(Ordering::SeqCst) {
            return Err(Cancelled.into());
        }
        let read = body.read(&mut buffer)?;
        if read == 0 {
            return Ok(true);
        }
        if !ingest(inner, &buffer[..read], inner.elapsed()) {
            inner.say("iptv live: the answer is not a transport stream");
            inner.set_first(First::Done(None));
            return Ok(false);
        }
    }
}

fn connect(inner: &Inner) -> Result<ureq::Response> {
    let mut request = http().get(&inner.url).set("User-Agent", &inner.user_agent).set("Accept-Encoding", "identity");
    if !inner.referrer.is_empty() {
        request = request.set("Referer", &inner.referrer);
    }
    match request.call() {
        Ok(response) => Ok(response),
        Err(ureq::Error::Status(code, _)) => {
            Err(IptvError::with_detail("The server refused the request", format!("HTTP {code}")).into())
        }
        Err(e) => Err(e.into()),
    }
}

fn may_be_transport_stream(media_type: Option<&str>) -> bool {
    let Some(media_type) = media_type else {
        return true;
    };
    let lower = media_type.to_lowercase();
    !(lower.contains("mpegurl")
        || lower.starts_with("text/")
        || lower.contains("json")
        || lower.contains("mp4")
        || lower.contains("flv")
        || lower.contains("dash")
        || lower.contains("ogg")
        // A radio station: sound and nothing else. Only mp2t among the audio types is a transport stream.
        || lower.starts_with("audio/") && !lower.contains("mp2t"))
}

fn resume_after_reconnect(inner: &Inner) {
    let mut state = inner.lock();
    if !state.newest_video.is_nan() {
        state.drop_until_video_after = state.newest_video;
    }
    state.carry_length = 0;
}

// --- packets ---

fn ingest(inner: &Inner, mut data: &[u8], wall: f64) -> bool {
    {
        let mut guard = inner.lock();
        let state = &mut *guard;
        if state.disposed {
            return true;
        }
        state.bytes_in += data.len() as i64;
        while !data.is_empty() {
            if state.carry_length > 0 {
                let take = (PACKET_SIZE - state.carry_length).min(data.len());
                let at = state.carry_length;
                state.carry[at..at + take].copy_from_slice(&data[..take]);
                state.carry_length += take;
                data = &data[take..];
                if state.carry_length < PACKET_SIZE {
                    break;
                }
                state.carry_length = 0;
                if state.carry[0] == 0x47 {
                    let packet = state.carry;
                    on_packet(state, &packet);
                    note_in_step(state);
                }
                continue;
            }

            // In step: a sync byte here, and another a packet on where there is one.
            if data[0] != 0x47 || (data.len() > PACKET_SIZE && data[PACKET_SIZE] != 0x47) {
                let next = data[1..].iter().position(|&b| b == 0x47);
                state.skipped_bytes += next.map_or(data.len(), |n| n + 1) as i64;
                state.sync_run = 0;
                if !state.transport_stream && state.skipped_bytes > 16 * 1024 {
                    return false;
                }
                data = match next {
                    Some(n) => &data[n + 1..],
                    None => &[],
                };
                continue;
            }

            if data.len() < PACKET_SIZE {
                state.carry[..data.len()].copy_from_slice(data);
                state.carry_length = data.len();
                break;
            }

            on_packet(state, &data[..PACKET_SIZE]);
            note_in_step(state);
            data = &data[PACKET_SIZE..];
        }

        let bytes_in = state.bytes_in;
        state.arrivals.push((wall, bytes_in));
        if let Some(lately) = state.arrivals.iter().position(|s| wall - s.0 <= 5.0).filter(|&i| i > 0) {
            state.arrivals.drain(..lately);
        }
        if !state.newest_video.is_nan() {
            let newest = state.newest_video;
            state.progress.push((wall, newest));
            if let Some(kept) = state.progress.iter().position(|s| wall - s.0 <= 12.0).filter(|&i| i > 0) {
                state.progress.drain(..kept);
            }
        }
        trim(state);
    }
    inner.changed.notify_all();
    true
}

/// A packet where the last one said there would be one; a few in a row is a transport stream.
fn note_in_step(state: &mut State) {
    if !state.transport_stream {
        state.sync_run += 1;
        if state.sync_run >= 8 {
            state.transport_stream = true;
        }
    }
}

fn on_packet(state: &mut State, packet: &[u8]) {
    let pid = (((packet[1] & 0x1F) as i32) << 8) | packet[2] as i32;
    let unit_start = packet[1] & 0x40 != 0;
    let control = (packet[3] >> 4) & 3;
    let mut offset = 4usize;
    let mut random_access = false;
    if control & 2 != 0 {
        let length = packet[4] as usize;
        random_access = length > 0 && packet[5] & 0x40 != 0;
        offset = 5 + length;
    }
    let payload: &[u8] = if control & 1 != 0 && offset < PACKET_SIZE { &packet[offset..] } else { &[] };

    // A table cut short comes round again.
    if unit_start && !payload.is_empty() {
        if pid == 0 {
            let _ = read_pat(state, payload);
            state.pat = Some(packet.to_vec());
        } else if pid == state.pmt_pid {
            let _ = read_pmt(state, payload);
            state.pmt = Some(packet.to_vec());
        }
    }

    let mut pts = f64::NAN;
    let mut video_unit_start = false;
    let mut elementary: &[u8] = &[];
    if unit_start && payload.len() >= 14 && payload[0] == 0 && payload[1] == 0 && payload[2] == 1 {
        if !state.pmt_known {
            // Before the table has been read the stream ids say which is which.
            if state.video_pid < 0 && (0xE0..=0xEF).contains(&payload[3]) {
                state.video_pid = pid;
            } else if state.audio_pid < 0 && (0xC0..=0xDF).contains(&payload[3]) {
                state.audio_pid = pid;
            }
        }
        if (pid == state.video_pid || pid == state.audio_pid) && payload[7] & 0x80 != 0 {
            pts = unwrap(state, pid, read_pts(&payload[9..14]));
            let header = 9 + payload[8] as usize;
            if pid == state.video_pid {
                video_unit_start = true;
                elementary = if header < payload.len() { &payload[header..] } else { &[] };
            }
        }
    } else if pid == state.video_pid && !unit_start {
        elementary = payload;
    }

    if !state.drop_until_video_after.is_nan() {
        // After a reconnection nothing is taken until the video is past what is kept.
        if !(video_unit_start && pts > state.drop_until_video_after) {
            return;
        }
        state.drop_until_video_after = f64::NAN;
    }

    append(state, packet);
    let index = state.count - 1;

    if video_unit_start {
        // More than ten seconds either way is a new timeline, and the key frames before it are no edge.
        if !state.newest_video.is_nan() && (pts - state.newest_video).abs() > 10.0 {
            state.segment_start = index;
            state.progress.clear();
            state.newest_video = pts;
            state.newest_audio = f64::NAN;
        } else {
            // B-frames come out of order; the newest is the furthest yet.
            state.newest_video = if state.newest_video.is_nan() { pts } else { state.newest_video.max(pts) };
        }
        state.unit_packet = index;
        state.unit_pts = pts;
        state.unit_scanned = 0;
        state.unit_tail_length = 0;
        state.unit_decided = false;
        if random_access {
            decide(state, true);
        }
    } else if pid == state.audio_pid && !pts.is_nan() {
        state.newest_audio =
            if !state.newest_video.is_nan() && (pts - state.newest_video).abs() > 10.0 { f64::NAN } else { pts };
    }

    if pid == state.video_pid && !state.unit_decided && state.unit_packet >= 0 && !elementary.is_empty() {
        scan_unit(state, elementary);
    }
}

fn decide(state: &mut State, key: bool) {
    state.unit_decided = true;
    if !key {
        return;
    }
    let frame = LiveKeyframe { packet: state.unit_packet, pts: state.unit_pts };
    state.keyframes.push(frame);
    state.set_first(First::Done(Some(frame)));
}

/// Looks into a video frame for its first slice, across packets if need be, to tell whether the frame can be
/// started from. Many channels set no random access flag, and many send I frames that are not IDR.
fn scan_unit(state: &mut State, data: &[u8]) {
    const TAIL: usize = 7;
    let mut window = Vec::with_capacity(state.unit_tail_length + data.len());
    window.extend_from_slice(&state.unit_tail[..state.unit_tail_length]);
    window.extend_from_slice(data);

    let mut at = 0;
    while at + TAIL < window.len() {
        if window[at] == 0 && window[at + 1] == 0 && window[at + 2] == 1 {
            if let Some(key) = slice_kind(state.video_type, &window[at + 3..]) {
                decide(state, key);
                return;
            }
            at += 2;
        }
        at += 1;
    }

    // A start code cut by the packet boundary is looked at again with the next packet.
    let keep = TAIL.min(window.len());
    state.unit_tail[..keep].copy_from_slice(&window[window.len() - keep..]);
    state.unit_tail_length = keep;

    state.unit_scanned += data.len();
    if state.unit_scanned > 8192 {
        decide(state, false);
    }
}

/// What a unit says of its frame: a key, not a key, or nothing yet (a parameter set, a delimiter).
fn slice_kind(video_type: i32, unit: &[u8]) -> Option<bool> {
    let header = unit[0];
    match video_type {
        0x24 => match (header >> 1) & 0x3F {
            16..=21 => Some(true),
            0..=9 => Some(false),
            _ => None,
        },
        // A picture start code, whose coding type is 1 for an I picture.
        0x01 | 0x02 => (header == 0x00).then(|| (unit[2] >> 3) & 7 == 1),
        _ => match header & 0x1F {
            5 => Some(true),
            1 => Some(matches!(slice_type(&unit[1..]), 2 | 4 | 7 | 9)),
            _ => None,
        },
    }
}

/// An H.264 slice header's type: first_mb_in_slice, then slice_type, both Exp-Golomb.
fn slice_type(data: &[u8]) -> i32 {
    let mut bit = 0;
    if read_exp_golomb(data, &mut bit) < 0 {
        -1
    } else {
        read_exp_golomb(data, &mut bit)
    }
}

fn read_exp_golomb(data: &[u8], bit: &mut usize) -> i32 {
    let mut zeros = 0;
    loop {
        if *bit >= data.len() * 8 || zeros > 16 {
            return -1;
        }
        if (data[*bit >> 3] >> (7 - (*bit & 7))) & 1 == 1 {
            break;
        }
        zeros += 1;
        *bit += 1;
    }
    *bit += 1;
    let mut value = 0i32;
    for _ in 0..zeros {
        if *bit >= data.len() * 8 {
            return -1;
        }
        value = (value << 1) | ((data[*bit >> 3] >> (7 - (*bit & 7))) & 1) as i32;
        *bit += 1;
    }
    (1 << zeros) - 1 + value
}

fn append(state: &mut State, packet: &[u8]) {
    let relative = state.count - state.first;
    let block = (relative / BLOCK_PACKETS) as usize;
    if block == state.blocks.len() {
        let fresh = state.spare.take().unwrap_or_else(|| vec![0u8; BLOCK_BYTES].into_boxed_slice());
        state.blocks.push_back(fresh);
    }
    let at = (relative % BLOCK_PACKETS) as usize * PACKET_SIZE;
    state.blocks[block][at..at + PACKET_SIZE].copy_from_slice(packet);
    state.count += 1;
}

/// Lets go of what no reader wants and is older than the recent past, and of anything beyond the ceiling
/// whatever a reader wants.
fn trim(state: &mut State) {
    let mut wanted = state.count;
    if !state.newest_video.is_nan() {
        if let Some(frame) = state
            .keyframes
            .iter()
            .find(|f| f.packet >= state.segment_start && f.pts >= state.newest_video - KEEP_SECONDS)
        {
            wanted = frame.packet;
        }
    }
    for &at in state.readers.values() {
        wanted = wanted.min(at / PACKET_SIZE as i64);
    }

    let trim_to = (state.count - MAX_PACKETS).max(wanted);
    while state.blocks.len() > 1 && state.first + BLOCK_PACKETS <= trim_to {
        state.spare = state.blocks.pop_front();
        state.first += BLOCK_PACKETS;
    }
    let first = state.first;
    match state.keyframes.iter().position(|f| f.packet >= first) {
        None => state.keyframes.clear(),
        Some(keep) => {
            state.keyframes.drain(..keep);
        }
    }
}

fn copy_out(state: &State, position: &mut i64, destination: &mut [u8]) -> usize {
    if state.disposed {
        return 0;
    }
    let first_byte = state.first * PACKET_SIZE as i64;
    if *position < first_byte {
        *position = first_byte;
    }
    let end = state.count * PACKET_SIZE as i64;
    let mut copied = 0;
    while copied < destination.len() && *position < end {
        let relative = *position - first_byte;
        let block = (relative / BLOCK_BYTES as i64) as usize;
        let at = (relative % BLOCK_BYTES as i64) as usize;
        let length = (destination.len() - copied).min(BLOCK_BYTES - at).min((end - *position) as usize);
        destination[copied..copied + length].copy_from_slice(&state.blocks[block][at..at + length]);
        copied += length;
        *position += length as i64;
    }
    copied
}

// --- tables and timestamps ---

fn read_pat(state: &mut State, payload: &[u8]) -> Option<()> {
    let section = payload.get(1 + *payload.first()? as usize..)?;
    if *section.first()? != 0x00 {
        return Some(());
    }
    let length = (((*section.get(1)? & 0x0F) as usize) << 8) | *section.get(2)? as usize;
    let mut at = 8;
    while at + 4 <= (3 + length).saturating_sub(4) {
        let number = ((*section.get(at)? as u16) << 8) | *section.get(at + 1)? as u16;
        if number != 0 {
            state.pmt_pid = (((*section.get(at + 2)? & 0x1F) as i32) << 8) | *section.get(at + 3)? as i32;
            return Some(());
        }
        at += 4;
    }
    Some(())
}

fn read_pmt(state: &mut State, payload: &[u8]) -> Option<()> {
    if state.pmt_known {
        return Some(());
    }
    let section = payload.get(1 + *payload.first()? as usize..)?;
    if *section.first()? != 0x02 {
        return Some(());
    }
    let length = (((*section.get(1)? & 0x0F) as usize) << 8) | *section.get(2)? as usize;
    let end = ((3 + length) as i64 - 4).min(section.len() as i64);
    let mut at = 12 + ((((*section.get(10)? & 0x0F) as usize) << 8) | *section.get(11)? as usize);
    let (mut video, mut audio, mut video_type) = (-1i32, -1i32, -1i32);
    while (at + 5) as i64 <= end {
        let stream_type = *section.get(at)?;
        let pid = (((*section.get(at + 1)? & 0x1F) as i32) << 8) | *section.get(at + 2)? as i32;
        let info_length = (((*section.get(at + 3)? & 0x0F) as usize) << 8) | *section.get(at + 4)? as usize;
        let room = (end - at as i64 - 5).max(0) as usize;
        let descriptors = section.get(at + 5..at + 5 + info_length.min(room))?;

        if video < 0 && matches!(stream_type, 0x01 | 0x02 | 0x10 | 0x1B | 0x24) {
            video = pid;
            video_type = stream_type as i32;
        } else if audio < 0
            && (matches!(stream_type, 0x03 | 0x04 | 0x0F | 0x11 | 0x81 | 0x87)
                || stream_type == 0x06 && has_audio_descriptor(descriptors))
        {
            audio = pid;
        }
        at += 5 + info_length;
    }

    if video < 0 && audio < 0 {
        return Some(());
    }
    state.video_pid = video;
    state.audio_pid = audio;
    state.video_type = video_type;
    state.pmt_known = true;
    Some(())
}

/// AC-3, E-AC-3, AAC or an extension (AC-4) descriptor on a private stream.
fn has_audio_descriptor(descriptors: &[u8]) -> bool {
    let mut at = 0;
    while at + 2 <= descriptors.len() {
        if matches!(descriptors[at], 0x6A | 0x7A | 0x7C | 0x7F) {
            return true;
        }
        at += 2 + descriptors[at + 1] as usize;
    }
    false
}

fn read_pts(b: &[u8]) -> f64 {
    let value = (((b[0] as i64 >> 1) & 7) << 30)
        | ((b[1] as i64) << 22)
        | ((b[2] as i64 >> 1) << 15)
        | ((b[3] as i64) << 7)
        | (b[4] as i64 >> 1);
    value as f64 / 90_000.0
}

fn unwrap(state: &mut State, pid: i32, raw: f64) -> f64 {
    let (last, mut offset) = state.clocks.get(&pid).copied().unwrap_or((raw, 0.0));
    if raw < last - WRAP / 2.0 {
        offset += WRAP;
    } else if raw > last + WRAP / 2.0 {
        offset -= WRAP;
    }
    state.clocks.insert(pid, (raw, offset));
    raw + offset
}

/// One view of the stream, from a key frame on, as the player reads it.
///
/// Never ends while the channel runs and never fails: after a quarter second with nothing new it hands over a
/// null packet so the demuxer comes back. Once closed or released, it ends when drained.
pub struct LiveReader {
    inner: Arc<Inner>,
    id: u64,
    header: Vec<u8>,
    header_sent: usize,
    served: u64,
    at: i64,
    start_pts: f64,
    detached: bool,
}

impl LiveReader {
    /// When the key frame it starts at is shown, in seconds.
    pub fn start_pts(&self) -> f64 {
        self.start_pts
    }

    /// How much it has handed over.
    pub fn position(&self) -> u64 {
        self.served
    }

    /// Stops holding the stream's past in memory; reading goes on until the player lets go.
    pub fn detach(&mut self) {
        let mut state = self.inner.lock();
        self.detached = true;
        state.readers.remove(&self.id);
    }
}

impl Read for LiveReader {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        if buffer.is_empty() {
            return Ok(0);
        }
        let mut state = self.inner.lock();
        loop {
            if self.header_sent < self.header.len() {
                let length = buffer.len().min(self.header.len() - self.header_sent);
                buffer[..length].copy_from_slice(&self.header[self.header_sent..self.header_sent + length]);
                self.header_sent += length;
                self.served += length as u64;
                return Ok(length);
            }

            let attached = !self.detached && state.readers.contains_key(&self.id);
            let mut at = if attached { state.readers[&self.id] } else { self.at };
            let copied = copy_out(&state, &mut at, buffer);
            self.at = at;
            if attached {
                state.readers.insert(self.id, at);
            }
            if copied > 0 {
                self.served += copied as u64;
                return Ok(copied);
            }

            // Ended, released or replaced, and drained: end so the demuxer stops. Null packets would keep it reading
            // forever, and closing the window would wait on that read.
            if state.ended || state.disposed || !attached {
                return Ok(0);
            }

            let (guard, waited) = self
                .inner
                .changed
                .wait_timeout(state, Duration::from_millis(250))
                .unwrap_or_else(|e| e.into_inner());
            state = guard;
            if waited.timed_out() && buffer.len() >= PACKET_SIZE && self.at % PACKET_SIZE as i64 == 0 {
                buffer[..PACKET_SIZE].copy_from_slice(&NULL_PACKET);
                self.served += PACKET_SIZE as u64;
                return Ok(PACKET_SIZE);
            }
        }
    }
}

impl Drop for LiveReader {
    fn drop(&mut self) {
        self.detach();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn packet(pid: u16, unit_start: bool, adaptation: Option<u8>, payload: &[u8]) -> Vec<u8> {
        let mut p = vec![0x47, ((pid >> 8) as u8 & 0x1F) | if unit_start { 0x40 } else { 0 }, pid as u8, 0x10];
        let mut room = PACKET_SIZE - 4;
        if let Some(flags) = adaptation {
            p[3] = 0x30;
            let stuffing = room - 2 - payload.len().min(room - 2);
            p.push((1 + stuffing) as u8);
            p.push(flags);
            p.extend(std::iter::repeat_n(0xFF, stuffing));
            room = PACKET_SIZE - p.len();
        } else if payload.len() < room {
            // Stuffing through an adaptation field so the payload ends the packet.
            p[3] = 0x30;
            let stuffing = room - payload.len();
            p.push((stuffing - 1) as u8);
            if stuffing > 1 {
                p.push(0);
                p.extend(std::iter::repeat_n(0xFF, stuffing - 2));
            }
            room = PACKET_SIZE - p.len();
        }
        p.extend_from_slice(&payload[..payload.len().min(room)]);
        assert_eq!(p.len(), PACKET_SIZE);
        p
    }

    fn pat() -> Vec<u8> {
        packet(0, true, None, &[0, 0x00, 0xB0, 13, 0, 1, 0xC1, 0, 0, 0, 1, 0xE1, 0x00, 0, 0, 0, 0])
    }

    fn pmt() -> Vec<u8> {
        packet(
            0x100,
            true,
            None,
            &[
                0, 0x02, 0xB0, 23, 0, 1, 0xC1, 0, 0, 0xE2, 0x00, 0xF0, 0, // header
                0x1B, 0xE2, 0x00, 0xF0, 0, 0x0F, 0xE2, 0x01, 0xF0, 0, // video and audio
                0, 0, 0, 0,
            ],
        )
    }

    fn pes(stream: u8, pts: f64, data: &[u8]) -> Vec<u8> {
        let ticks = (pts * 90_000.0) as u64;
        let mut p = vec![0, 0, 1, stream, 0, 0, 0x80, 0x80, 5];
        p.push(0x21 | (((ticks >> 30) & 7) << 1) as u8);
        p.push((ticks >> 22) as u8);
        p.push(((ticks >> 14) as u8) | 1);
        p.push((ticks >> 7) as u8);
        p.push(((ticks << 1) as u8) | 1);
        p.extend_from_slice(data);
        p
    }

    fn frame(pts: f64, key: bool) -> Vec<u8> {
        // An access unit delimiter, then an IDR slice or a P slice (first_mb 0, slice_type 0).
        let slice = if key { [0x65, 0x88, 0x84] } else { [0x41, 0xC0, 0x84] };
        let mut nal = vec![0, 0, 0, 1, 0x09, 0xF0, 0, 0, 0, 1];
        nal.extend_from_slice(&slice);
        nal.extend_from_slice(&[0x21, 0x22, 0x23, 0x24, 0x25, 0x26, 0x27, 0x28]);
        packet(0x200, true, None, &pes(0xE0, pts, &nal))
    }

    fn audio(pts: f64) -> Vec<u8> {
        packet(0x201, true, None, &pes(0xC0, pts, &[0xFF, 0xF1, 0, 0]))
    }

    #[test]
    fn finds_key_frames_and_the_edge() {
        let stream = LiveTransportStream::new("http://x", "UA", "", None);
        let mut data = Vec::new();
        data.extend(pat());
        data.extend(pmt());
        data.extend(frame(10.0, true));
        data.extend(audio(10.0));
        data.extend(frame(10.5, false));
        data.extend(audio(11.0));
        data.extend(frame(11.0, true));
        data.extend(audio(11.5));
        // Delivered in awkward pieces.
        for piece in data.chunks(100) {
            assert!(stream.ingest(piece, 0.0));
        }
        assert_eq!(stream.packet_count(), 8);
        assert_eq!(stream.newest_video(), 11.0);
        assert_eq!(stream.newest_audio(), 11.5);
        let edge = stream.find_edge(0.0).unwrap();
        assert_eq!(edge.keyframe, LiveKeyframe { packet: 6, pts: 11.0 });
        assert_eq!(edge.behind(), 0.0);
        assert_eq!(stream.find_edge(0.6).unwrap().keyframe.packet, 2);
        assert_eq!(stream.first_keyframe_after(10.0, 0.0).unwrap().packet, 6);
        assert_eq!(stream.oldest_keyframe().unwrap().packet, 2);

        let mut reader = stream.open_reader(edge.keyframe);
        let mut got = vec![0u8; 4 * PACKET_SIZE];
        reader.read_exact(&mut got).unwrap();
        assert_eq!(&got[..PACKET_SIZE], &pat()[..]);
        assert_eq!(&got[PACKET_SIZE..2 * PACKET_SIZE], &pmt()[..]);
        assert_eq!(&got[2 * PACKET_SIZE..3 * PACKET_SIZE], &frame(11.0, true)[..]);
        assert_eq!(&got[3 * PACKET_SIZE..], &audio(11.5)[..]);

        // Nothing new: a null packet keeps the demuxer coming back.
        let mut more = vec![0u8; PACKET_SIZE];
        assert_eq!(reader.read(&mut more).unwrap(), PACKET_SIZE);
        assert_eq!(more, NULL_PACKET);

        stream.dispose();
        assert_eq!(reader.read(&mut more).unwrap(), 0);
        assert!(!stream.is_alive());
    }

    #[test]
    fn a_random_access_flag_is_enough() {
        let stream = LiveTransportStream::new("http://x", "UA", "", None);
        let mut data = pat();
        data.extend(pmt());
        data.extend(packet(0x200, true, Some(0x40), &pes(0xE0, 5.0, &[0, 0, 1, 0x09])));
        assert!(stream.ingest(&data, 0.0));
        assert_eq!(stream.oldest_keyframe().unwrap().pts, 5.0);
    }

    #[test]
    fn after_a_reconnection_the_backlog_is_not_kept_twice() {
        let stream = LiveTransportStream::new("http://x", "UA", "", None);
        let mut data = pat();
        data.extend(pmt());
        data.extend(frame(1.0, true));
        data.extend(frame(2.0, true));
        stream.ingest(&data, 0.0);
        stream.resume_after_reconnect();
        let mut again = pat();
        again.extend(frame(1.0, true));
        again.extend(frame(2.0, true));
        again.extend(frame(3.0, true));
        stream.ingest(&again, 1.0);
        assert_eq!(stream.packet_count(), 5);
        assert_eq!(stream.find_edge(0.0).unwrap().keyframe.pts, 3.0);
    }

    #[test]
    fn refuses_what_is_not_a_transport_stream() {
        let stream = LiveTransportStream::new("http://x", "UA", "", None);
        let noise: Vec<u8> = (0..20_000u32).map(|i| (i.wrapping_mul(7919) % 251) as u8 | 1).collect();
        assert!(!stream.ingest(&noise, 0.0));
        assert!(may_be_transport_stream(None));
        assert!(may_be_transport_stream(Some("video/mp2t")));
        assert!(!may_be_transport_stream(Some("application/vnd.apple.mpegurl")));
        assert!(!may_be_transport_stream(Some("audio/aac")));
        assert!(may_be_transport_stream(Some("audio/mp2t")));
    }

    #[test]
    fn reads_slice_types_and_timestamps() {
        // first_mb_in_slice 0 ("1"), slice_type 7 ("0001000").
        assert_eq!(slice_type(&[0b1000_1000]), 7);
        assert_eq!(slice_kind(0x1B, &[0x65]), Some(true));
        assert_eq!(slice_kind(0x24, &[19 << 1]), Some(true));
        assert_eq!(slice_kind(0x24, &[1 << 1]), Some(false));
        let mut state = State::new();
        let near_wrap = unwrap(&mut state, 1, WRAP - 1.0);
        assert_eq!(unwrap(&mut state, 1, 1.0), WRAP + 1.0);
        assert_eq!(near_wrap, WRAP - 1.0);
    }
}
