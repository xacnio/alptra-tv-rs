//! Subtitles: the selected stream decoded on its own thread, or external cues, each emitted when the clock
//! reaches it. Packets are decoded ahead of video and held until due, so they appear with their frame.

use std::ffi::CStr;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::Duration;

use ffmpeg_sys_next as ff;

use crate::ffi::{seconds, Decoder, Params};
use crate::player::{Event, Session};
use crate::queue::Item;

/// Default DVB subtitle canvas (EN 300 743).
pub const DEFAULT_CANVAS: (u32, u32) = (720, 576);
/// Duration for subtitles without a usable one ("until the next page").
const DEFAULT_SHOW_MS: u32 = 5_000;
const LONGEST_SHOW_MS: u32 = 60_000;
const SHORTEST_SHOW_MS: u32 = 100;
/// Larger bitmaps are rejected as bogus.
const MOST_PIXELS: u64 = 8_000_000;
/// Max decoded subtitles waiting for the clock.
const MOST_PENDING: usize = 256;

#[derive(Clone, Debug, PartialEq)]
pub struct SubtitleTrack {
    pub index: i32,
    pub language: Option<String>,
    pub title: Option<String>,
    pub codec: String,
}

/// Bitmap subtitle: straight-alpha BGRA positioned on the broadcast canvas.
#[derive(Clone, Debug, PartialEq)]
pub struct SubtitleBitmap {
    pub canvas_width: u32,
    pub canvas_height: u32,
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
    pub bgra: Vec<u8>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Subtitle {
    Bitmap(SubtitleBitmap),
    Text(String),
}

/// External subtitle cue, in seconds from the input start.
#[derive(Clone, Debug, PartialEq)]
pub struct Cue {
    pub start: f64,
    pub end: f64,
    pub text: String,
}

// --- timing ---

/// Subtitle on the clock timeline; `content: None` clears the display.
#[derive(Clone, Debug)]
pub(crate) struct Timed {
    pub id: u64,
    pub start: f64,
    pub end: f64,
    pub content: Option<Arc<Subtitle>>,
}

/// Decoded subtitles ordered by start time.
#[derive(Default)]
pub(crate) struct Timeline {
    items: Vec<Timed>,
    next_id: u64,
}

impl Timeline {
    pub fn push(&mut self, start: f64, end: f64, content: Option<Arc<Subtitle>>) {
        self.next_id += 1;
        let item = Timed { id: self.next_id, start, end, content };
        let at = self.items.partition_point(|t| t.start <= start);
        self.items.insert(at, item);
        if self.items.len() > MOST_PENDING {
            self.items.remove(0);
        }
    }

    pub fn clear(&mut self) {
        self.items.clear();
    }

    /// Latest started item at `now`, unless it has ended or is a clear.
    pub fn current(&mut self, now: f64) -> Option<&Timed> {
        let started = self.items.partition_point(|t| t.start <= now);
        // Drop items superseded by a later one.
        if started > 1 {
            self.items.drain(..started - 1);
        }
        let item = self.items.first().filter(|t| t.start <= now)?;
        (item.content.is_some() && now < item.end).then_some(item)
    }
}

/// Index of the latest started, not yet ended cue at `position` seconds.
pub fn cue_at(cues: &[Cue], position: f64) -> Option<usize> {
    let started = cues.partition_point(|c| c.start <= position);
    (0..started).rev().find(|&i| position < cues[i].end)
}

/// Display duration in ms: the subtitle's own if plausible, otherwise the default.
pub fn show_ms(start_display: u32, end_display: u32) -> u32 {
    let duration = end_display.saturating_sub(start_display);
    if end_display == 0 || duration == 0 || duration > LONGEST_SHOW_MS {
        DEFAULT_SHOW_MS
    } else {
        duration.clamp(SHORTEST_SHOW_MS, LONGEST_SHOW_MS)
    }
}

// --- decoder output ---

/// Decoded bitmap region: one palette index byte per pixel; `palette` entries are BGRA.
pub struct Region<'a> {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
    pub stride: usize,
    pub indices: &'a [u8],
    pub palette: &'a [u8],
}

/// Composes all regions into one bitmap (multi-line subtitles often use one region per line).
pub fn compose_regions(regions: &[Region], canvas: (u32, u32)) -> Option<SubtitleBitmap> {
    let usable = || regions.iter().filter(|r| r.width > 0 && r.height > 0);
    let left = usable().map(|r| r.x).min()?;
    let top = usable().map(|r| r.y).min()?;
    let right = usable().map(|r| r.x + r.width).max()?;
    let bottom = usable().map(|r| r.y + r.height).max()?;
    if right <= left || bottom <= top {
        return None;
    }
    let (width, height) = ((right - left) as u32, (bottom - top) as u32);
    if u64::from(width) * u64::from(height) > MOST_PIXELS {
        return None;
    }
    let mut bgra = vec![0u8; width as usize * height as usize * 4];
    for region in usable() {
        let colours = region.palette.len() / 4;
        for y in 0..region.height as usize {
            let Some(row) = region.indices.get(y * region.stride..y * region.stride + region.width as usize) else {
                break;
            };
            let mut to = (((region.y - top) as usize + y) * width as usize + (region.x - left) as usize) * 4;
            for &colour in row {
                let colour = colour as usize;
                if colour < colours {
                    let entry = &region.palette[colour * 4..colour * 4 + 4];
                    if entry[3] != 0 {
                        bgra[to..to + 4].copy_from_slice(entry);
                    }
                }
                to += 4;
            }
        }
    }
    Some(SubtitleBitmap { canvas_width: canvas.0, canvas_height: canvas.1, x: left, y: top, width, height, bgra })
}

/// Plain text of an FFmpeg ASS dialogue line: text after the 8th field, override tags removed.
pub fn ass_text(dialogue: &str) -> String {
    let text = dialogue.splitn(9, ',').nth(8).unwrap_or(dialogue);
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    let mut in_tag = false;
    while let Some(ch) = chars.next() {
        match ch {
            '{' => in_tag = true,
            '}' if in_tag => in_tag = false,
            _ if in_tag => {}
            '\\' => match chars.peek() {
                Some('N') | Some('n') => {
                    chars.next();
                    out.push('\n');
                }
                Some('h') => {
                    chars.next();
                    out.push(' ');
                }
                _ => out.push(ch),
            },
            _ => out.push(ch),
        }
    }
    out.trim().to_owned()
}

/// Parses WebVTT cues, stripping markup and entities; non-cue blocks are skipped.
pub fn parse_webvtt(text: &str) -> Vec<Cue> {
    let text = text.trim_start_matches('\u{feff}').replace("\r\n", "\n").replace('\r', "\n");
    let mut cues = Vec::new();
    for block in text.split("\n\n") {
        let mut lines = block.lines().skip_while(|l| l.trim().is_empty());
        let Some(first) = lines.next() else { continue };
        let timing = if first.contains("-->") { first } else { lines.next().unwrap_or("") };
        let Some((from, rest)) = timing.split_once("-->") else { continue };
        let to = rest.split_whitespace().next().unwrap_or("");
        let (Some(start), Some(end)) = (vtt_time(from.trim()), vtt_time(to)) else { continue };
        let words: Vec<String> =
            lines.map(|l| strip_markup(l).trim().to_owned()).filter(|l| !l.is_empty()).collect();
        if words.is_empty() || end <= start {
            continue;
        }
        cues.push(Cue { start, end, text: words.join("\n") });
    }
    cues.sort_by(|a, b| a.start.total_cmp(&b.start));
    cues
}

/// "hh:mm:ss.ttt" or "mm:ss.ttt" in seconds.
fn vtt_time(text: &str) -> Option<f64> {
    let parts: Vec<&str> = text.split(':').collect();
    let (hours, minutes, seconds) = match parts.as_slice() {
        [h, m, s] => (h.parse::<f64>().ok()?, m.parse::<f64>().ok()?, s.replace(',', ".").parse::<f64>().ok()?),
        [m, s] => (0.0, m.parse::<f64>().ok()?, s.replace(',', ".").parse::<f64>().ok()?),
        _ => return None,
    };
    Some(hours * 3600.0 + minutes * 60.0 + seconds)
}

fn strip_markup(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    let mut in_tag = false;
    for ch in line.chars() {
        match ch {
            '<' => in_tag = true,
            '>' if in_tag => in_tag = false,
            _ if in_tag => {}
            _ => out.push(ch),
        }
    }
    out.replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&nbsp;", " ")
        .replace("&lrm;", "")
        .replace("&rlm;", "")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
}

// --- decode thread ---

pub(crate) struct SubtitleSource {
    pub index: i32,
    pub params: Params,
    pub time_base: ff::AVRational,
}

struct Open {
    index: i32,
    decoder: Decoder,
    time_base: ff::AVRational,
}

/// Decodes the selected stream and emits due subtitles until the session ends.
pub(crate) fn run(session: &Session) {
    let inner = session.inner;
    let mut open: Option<Open> = None;
    let mut timeline = Timeline::default();
    let mut shown: Option<u64> = None;
    let mut external_serial = u64::MAX;
    let mut external: Option<Arc<Vec<Cue>>> = None;

    while !session.quit() {
        let wanted = inner.subtitle_wanted.load(Ordering::SeqCst);
        if open.as_ref().map(|o| o.index) != Some(wanted).filter(|w| *w >= 0) {
            open = None;
            timeline.clear();
            if let Some(source) = session.subtitles.iter().find(|s| s.index == wanted) {
                match open_decoder(source) {
                    Ok(decoder) => open = Some(Open { index: wanted, decoder, time_base: source.time_base }),
                    Err(e) => inner.report(format!("subtitles: {e:#}")),
                }
            }
        }
        let now_serial = inner.external_serial.load(Ordering::SeqCst);
        if now_serial != external_serial {
            external_serial = now_serial;
            external = inner.external.lock().unwrap().clone();
        }

        let wait = if open.is_some() || external.is_some() { 20 } else { 50 };
        match session.subtitle_queue.pop(Duration::from_millis(wait)) {
            Some(Item::Packet(packet)) => {
                let index = unsafe { (*packet.as_ptr()).stream_index };
                if let Some(open) = open.as_mut().filter(|o| o.index == index) {
                    unsafe { decode(open, packet.as_ptr(), &mut timeline) };
                }
            }
            Some(Item::Flush { .. }) => {
                timeline.clear();
                if let Some(open) = &open {
                    unsafe { ff::avcodec_flush_buffers(open.decoder.0) };
                }
            }
            Some(Item::Eof) | None => {}
        }

        let Some(now) = inner.clock.get() else { continue };
        let due = match &external {
            Some(cues) => {
                let position = now - session.info.start.unwrap_or(0.0);
                cue_at(cues, position).map(|i| (i as u64 | 1 << 63, Some(Arc::new(Subtitle::Text(cues[i].text.clone())))))
            }
            None => timeline.current(now).map(|t| (t.id, t.content.clone())),
        };
        let id = due.as_ref().map(|(id, _)| *id);
        if id != shown {
            shown = id;
            inner.emit(Event::Subtitle(due.and_then(|(_, content)| content)));
        }
    }
}

fn open_decoder(source: &SubtitleSource) -> anyhow::Result<Decoder> {
    let time_base = source.time_base;
    Decoder::open(&source.params, |context| unsafe { (*context).pkt_timebase = time_base })
}

unsafe fn decode(open: &mut Open, packet: *mut ff::AVPacket, timeline: &mut Timeline) {
    let mut subtitle: ff::AVSubtitle = std::mem::zeroed();
    let mut got = 0;
    if ff::avcodec_decode_subtitle2(open.decoder.0, &mut subtitle, &mut got, packet) < 0 || got == 0 {
        return;
    }
    let base = if subtitle.pts != ff::AV_NOPTS_VALUE {
        seconds(subtitle.pts, ff::AVRational { num: 1, den: ff::AV_TIME_BASE })
    } else {
        seconds((*packet).pts, open.time_base)
    };
    if let Some(base) = base {
        let start = base + subtitle.start_display_time as f64 / 1000.0;
        let mut end_display = subtitle.end_display_time;
        let packet_ms = seconds((*packet).duration, open.time_base).map_or(0, |s| (s * 1000.0) as u32);
        if (end_display == 0 || end_display == u32::MAX) && packet_ms > 0 {
            end_display = subtitle.start_display_time + packet_ms;
        }
        let end = start + show_ms(subtitle.start_display_time, end_display) as f64 / 1000.0;
        let content = read(open, &subtitle).map(Arc::new);
        timeline.push(start, end, content);
    }
    ff::avsubtitle_free(&mut subtitle);
}

/// Content of a decoded subtitle: regions as one bitmap, or text. `None` if empty.
unsafe fn read(open: &Open, subtitle: &ff::AVSubtitle) -> Option<Subtitle> {
    let rects = std::slice::from_raw_parts(subtitle.rects, subtitle.num_rects as usize);
    let mut regions = Vec::new();
    let mut words = Vec::new();
    for &rect in rects {
        let Some(rect) = rect.as_ref() else { continue };
        match rect.type_ {
            ff::AVSubtitleType::SUBTITLE_BITMAP => {
                if rect.w < 1 || rect.h < 1 || rect.data[0].is_null() || rect.data[1].is_null() {
                    continue;
                }
                let stride = rect.linesize[0].max(rect.w) as usize;
                let colours = rect.nb_colors.clamp(0, 256) as usize;
                regions.push(Region {
                    x: rect.x,
                    y: rect.y,
                    width: rect.w,
                    height: rect.h,
                    stride,
                    indices: std::slice::from_raw_parts(rect.data[0], stride * (rect.h as usize - 1) + rect.w as usize),
                    palette: std::slice::from_raw_parts(rect.data[1], colours * 4),
                });
            }
            ff::AVSubtitleType::SUBTITLE_ASS if !rect.ass.is_null() => {
                words.push(ass_text(&CStr::from_ptr(rect.ass).to_string_lossy()));
            }
            ff::AVSubtitleType::SUBTITLE_TEXT if !rect.text.is_null() => {
                words.push(CStr::from_ptr(rect.text).to_string_lossy().trim().to_owned());
            }
            _ => {}
        }
    }
    if !regions.is_empty() {
        let context = open.decoder.0;
        let canvas = if (*context).width > 0 && (*context).height > 0 {
            ((*context).width as u32, (*context).height as u32)
        } else {
            DEFAULT_CANVAS
        };
        return compose_regions(&regions, canvas).map(Subtitle::Bitmap);
    }
    let text = words.into_iter().filter(|w| !w.is_empty()).collect::<Vec<_>>().join("\n");
    (!text.is_empty()).then_some(Subtitle::Text(text))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(t: &Timed) -> String {
        match t.content.as_deref() {
            Some(Subtitle::Text(text)) => text.clone(),
            _ => String::new(),
        }
    }

    #[test]
    fn timeline_shows_replaces_and_ends() {
        let mut line = Timeline::default();
        let words = |s: &str| Some(Arc::new(Subtitle::Text(s.into())));
        line.push(10.0, 15.0, words("one"));
        line.push(12.0, 20.0, words("two"));
        line.push(14.0, 14.0, None);
        assert!(line.current(9.9).is_none());
        assert_eq!(text(line.current(10.0).unwrap()), "one");
        assert_eq!(text(line.current(12.5).unwrap()), "two");
        // A clear hides the current subtitle.
        assert!(line.current(14.5).is_none());
        line.push(30.0, 31.0, words("three"));
        assert!(line.current(29.0).is_none());
        assert_eq!(text(line.current(30.5).unwrap()), "three");
        assert!(line.current(31.0).is_none());
    }

    #[test]
    fn decoded_durations() {
        assert_eq!(show_ms(0, 3000), 3000);
        assert_eq!(show_ms(0, 0), 5000);
        assert_eq!(show_ms(0, u32::MAX), 5000);
        assert_eq!(show_ms(0, 50), 100);
        assert_eq!(show_ms(200, 1200), 1000);
    }

    #[test]
    fn regions_are_laid_out_together() {
        // Two one-row regions, palette 0 transparent, 1 white, 2 out of range.
        let palette = [0, 0, 0, 0, 255, 255, 255, 255];
        let top = Region { x: 10, y: 100, width: 3, height: 1, stride: 4, indices: &[1, 0, 1, 9], palette: &palette };
        let bottom = Region { x: 12, y: 102, width: 2, height: 1, stride: 2, indices: &[1, 2], palette: &palette };
        let bitmap = compose_regions(&[top, bottom], DEFAULT_CANVAS).unwrap();
        assert_eq!((bitmap.x, bitmap.y, bitmap.width, bitmap.height), (10, 100, 4, 3));
        let alpha = |x: usize, y: usize| bitmap.bgra[(y * 4 + x) * 4 + 3];
        assert_eq!([alpha(0, 0), alpha(1, 0), alpha(2, 0), alpha(3, 0)], [255, 0, 255, 0]);
        assert_eq!([alpha(2, 2), alpha(3, 2)], [255, 0]);
        assert_eq!(alpha(0, 1), 0);
        assert!(compose_regions(&[], DEFAULT_CANVAS).is_none());
    }

    #[test]
    fn ass_dialogue_words() {
        assert_eq!(ass_text("0,0,Default,,0,0,0,,{\\i1}Hello{\\i0}\\Nworld"), "Hello\nworld");
        assert_eq!(ass_text("1,0,Default,,0,0,0,,a, b\\hc"), "a, b c");
        assert_eq!(ass_text("plain"), "plain");
    }

    #[test]
    fn webvtt_cues() {
        let vtt = "WEBVTT\nKind: captions\n\nNOTE a note\n\n1\n00:00:01.000 --> 00:00:02.500 align:start\n<c.colorE5E5E5>Hello</c> &amp; <00:00:01.500><c>bye</c>\n\n00:01.000 --> 00:03.000\nsecond\nline\n\n00:00:05.000 --> 00:00:04.000\nbackwards\n";
        let cues = parse_webvtt(vtt);
        assert_eq!(cues.len(), 2);
        assert_eq!(cues[0], Cue { start: 1.0, end: 2.5, text: "Hello & bye".into() });
        assert_eq!(cues[1].text, "second\nline");
        assert_eq!(cue_at(&cues, 0.5), None);
        assert_eq!(cue_at(&cues, 2.0), Some(1));
        assert_eq!(cue_at(&cues, 2.7), Some(1));
        assert_eq!(cue_at(&cues, 3.0), None);
    }
}
