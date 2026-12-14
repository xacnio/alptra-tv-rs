//! Plays a source without audio and prints subtitles with the player position as they become due.
//!
//! subtitles <source> [seconds] [--track N] [--vtt <file>] [--teletext <ts file> <pid> <page>]

use std::time::{Duration, Instant};

use alptra_player::teletext::TeletextReader;
use alptra_player::{AudioOutput, Event, Options, Player, Subtitle};

fn main() -> anyhow::Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let flag = |name: &str, n: usize| args.iter().position(|a| a == name).and_then(|i| args.get(i + n)).cloned();
    if let (Some(file), Some(pid), Some(page)) = (flag("--teletext", 1), flag("--teletext", 2), flag("--teletext", 3)) {
        return teletext(&file, pid.parse()?, page.parse()?);
    }
    let url = args.first().expect("source").clone();
    let seconds: f64 = args.get(1).and_then(|s| s.parse().ok()).unwrap_or(10.0);
    let options = Options { audio: AudioOutput::Disabled, min_buffer: Duration::from_millis(300), ..Default::default() };
    let player = Player::open_with(&url, options);
    let events = player.events().expect("events");
    let started = Instant::now();
    while started.elapsed().as_secs_f64() < seconds {
        let Ok(event) = events.recv_timeout(Duration::from_millis(100)) else { continue };
        match event {
            Event::Opened(info) => {
                println!("opened: {} subtitle tracks {:?}", info.subtitles.len(), info.subtitles);
                let track = flag("--track", 1).and_then(|t| t.parse().ok()).or(info.subtitles.first().map(|t| t.index));
                if let Some(file) = flag("--vtt", 1) {
                    let cues = alptra_player::subtitle::parse_webvtt(&std::fs::read_to_string(file)?);
                    println!("{} cues from the file", cues.len());
                    player.set_external_subtitles(Some(cues));
                } else {
                    println!("track {track:?}: {}", player.set_subtitle_track(track));
                }
            }
            Event::Subtitle(subtitle) => {
                let at = player.position().unwrap_or(-1.0);
                match subtitle.as_deref() {
                    Some(Subtitle::Text(text)) => println!("{at:7.2}  text {text:?}"),
                    Some(Subtitle::Bitmap(b)) => println!(
                        "{at:7.2}  bitmap {}x{} at {},{} of {}x{}",
                        b.width, b.height, b.x, b.y, b.canvas_width, b.canvas_height
                    ),
                    None => println!("{at:7.2}  clear"),
                }
            }
            Event::State(state) => println!("state {state:?}"),
            _ => {}
        }
    }
    Ok(())
}

fn teletext(file: &str, pid: u16, page: i32) -> anyhow::Result<()> {
    let bytes = std::fs::read(file)?;
    let (tx, rx) = std::sync::mpsc::channel();
    let reader = TeletextReader::new(pid, move |p| { let _ = tx.send(p); }, |why| println!("failed: {why}"));
    reader.request(page);
    for chunk in bytes.chunks(188 * 7) {
        reader.feed(chunk);
    }
    let started = Instant::now();
    while started.elapsed() < Duration::from_secs(20) {
        if let Ok(shown) = rx.recv_timeout(Duration::from_millis(500)) {
            println!("page {} {}x{}, {} pages in hand", shown.number, shown.width, shown.height, reader.count());
            return Ok(());
        }
    }
    println!("page {page} did not come; {} pages in hand", reader.count());
    Ok(())
}
