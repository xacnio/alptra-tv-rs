//! Channel logos: a playlist's own picture (cached on disk), else the shipped pack. Decoded off the UI thread.

use std::collections::{HashMap, HashSet, VecDeque};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::{mpsc, Arc, Mutex, OnceLock};
use std::time::Duration;

use alptra_engine::catalog::logo_pack::LogoPack;
use alptra_engine::daemon::NativeLocation;
use alptra_engine::data_folder;
use alptra_engine::iptv::refresher::DEFAULT_USER_AGENT;
use futures::channel::mpsc::{unbounded, UnboundedReceiver, UnboundedSender};
use gpui::{Image, ImageFormat};
use sha2::{Digest, Sha256};

/// How many decoded logos are kept in memory.
const CAPACITY: usize = 400;
const LARGEST: u64 = 4 * 1024 * 1024;
const WORKERS: usize = 4;

pub struct Request {
    pub key: String,
    pub name: String,
    pub url: Option<String>,
}

pub struct Logos {
    images: HashMap<String, Option<Arc<Image>>>,
    order: VecDeque<String>,
    pending: HashSet<String>,
    requests: Option<mpsc::Sender<Request>>,
    results: Option<UnboundedReceiver<(String, Option<Arc<Image>>)>>,
}

impl Logos {
    pub fn new() -> Self {
        Self { images: HashMap::new(), order: VecDeque::new(), pending: HashSet::new(), requests: None, results: None }
    }

    /// Starts the readers; the results come back on the receiver handed out once.
    pub fn start(&mut self) -> Option<UnboundedReceiver<(String, Option<Arc<Image>>)>> {
        if self.requests.is_none() {
            let (requests, queue) = mpsc::channel::<Request>();
            let (results, receiver) = unbounded();
            let queue = Arc::new(Mutex::new(queue));
            for n in 0..WORKERS {
                let queue = queue.clone();
                let results = results.clone();
                crate::app::tv::detach(format!("logos-{n}"), move || serve(queue, results));
            }
            self.requests = Some(requests);
            self.results = Some(receiver);
        }
        self.results.take()
    }

    /// The logo when it is in memory; asked for once otherwise. None while it is coming or when there is none.
    pub fn get(&mut self, key: &str, name: &str, url: Option<&str>) -> Option<Arc<Image>> {
        if let Some(found) = self.images.get(key) {
            let found = found.clone();
            if found.is_some() {
                self.touch(key);
            }
            return found;
        }
        if self.pending.contains(key) {
            return None;
        }
        if let Some(requests) = &self.requests {
            self.pending.insert(key.to_owned());
            let url = url.filter(|u| !u.is_empty()).map(str::to_owned);
            let _ = requests.send(Request { key: key.to_owned(), name: name.to_owned(), url });
        }
        None
    }

    pub fn arrived(&mut self, key: String, image: Option<Arc<Image>>) {
        self.pending.remove(&key);
        let has = image.is_some();
        self.images.insert(key.clone(), image);
        if has {
            self.order.push_front(key);
            while self.order.len() > CAPACITY {
                if let Some(oldest) = self.order.pop_back() {
                    // Asked for again like one never read.
                    self.images.remove(&oldest);
                }
            }
        }
    }

    fn touch(&mut self, key: &str) {
        if let Some(at) = self.order.iter().position(|k| k == key) {
            if at > 0 {
                if let Some(k) = self.order.remove(at) {
                    self.order.push_front(k);
                }
            }
        }
    }
}

fn pack() -> Option<&'static LogoPack> {
    static PACK: OnceLock<Option<LogoPack>> = OnceLock::new();
    PACK.get_or_init(|| {
        let program = std::env::current_exe().ok().and_then(|p| p.parent().map(Path::to_path_buf));
        let bundled = Some(alptra_engine::daemon::native_location::program_files().join("Assets").join("logos.dat"));
        let path = match bundled.filter(|p| p.is_file()) {
            Some(path) => Some(path),
            None => {
                let given = crate::args::get().value("--native-dir").map(PathBuf::from);
                NativeLocation::locate(given.as_deref(), program.as_deref()).find(&["logos.dat", "assets/logos.dat"])
            }
        };
        let pack = path.as_deref().and_then(LogoPack::open);
        log::info!("logo pack: {}", path.map_or_else(|| "none".into(), |p| p.display().to_string()));
        pack
    })
    .as_ref()
}

fn serve(queue: Arc<Mutex<mpsc::Receiver<Request>>>, results: UnboundedSender<(String, Option<Arc<Image>>)>) {
    loop {
        let request = match queue.lock() {
            Ok(queue) => queue.recv(),
            Err(_) => return,
        };
        let Ok(request) = request else { return };
        let bytes = match &request.url {
            Some(url) => remote(url),
            None => pack().and_then(|pack| pack.find(&request.name)),
        };
        let image = bytes.and_then(|bytes| format_of(&bytes).map(|format| Arc::new(Image::from_bytes(format, bytes))));
        if results.unbounded_send((request.key, image)).is_err() {
            return;
        }
    }
}

/// Disk cache at logo-cache/remote/{sha256 of the address}.image, fetched with the playlist user agent.
fn remote(address: &str) -> Option<Vec<u8>> {
    let parsed = url::Url::parse(address).ok()?;
    if parsed.scheme() != "http" && parsed.scheme() != "https" {
        return std::fs::read(address).ok().filter(|b| !b.is_empty());
    }
    let key = hex(&Sha256::digest(parsed.as_str().as_bytes()));
    let folder = data_folder::root().join("logo-cache").join("remote");
    let file = folder.join(format!("{key}.image"));
    if let Ok(bytes) = std::fs::read(&file) {
        if !bytes.is_empty() {
            return Some(bytes);
        }
    }
    let agent = ureq::AgentBuilder::new().timeout(Duration::from_secs(12)).user_agent(DEFAULT_USER_AGENT).build();
    let response = match agent.get(parsed.as_str()).call() {
        Ok(response) => response,
        Err(e) => {
            log::info!("remote picture {address} could not be cached: {e}");
            return None;
        }
    };
    if response.header("Content-Length").and_then(|l| l.parse::<u64>().ok()).is_some_and(|l| l > LARGEST) {
        return None;
    }
    let mut bytes = Vec::new();
    response.into_reader().take(LARGEST + 1).read_to_end(&mut bytes).ok()?;
    if bytes.is_empty() || bytes.len() as u64 > LARGEST {
        return None;
    }
    if std::fs::create_dir_all(&folder).is_ok() {
        let staging = folder.join(format!("{key}.image.{}.new", std::process::id()));
        if std::fs::write(&staging, &bytes).is_ok() && std::fs::rename(&staging, &file).is_err() {
            let _ = std::fs::remove_file(&staging);
        }
    }
    Some(bytes)
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// The picture format from its first bytes.
pub fn format_of(bytes: &[u8]) -> Option<ImageFormat> {
    if bytes.starts_with(&[0x89, b'P', b'N', b'G']) {
        Some(ImageFormat::Png)
    } else if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        Some(ImageFormat::Jpeg)
    } else if bytes.starts_with(b"GIF8") {
        Some(ImageFormat::Gif)
    } else if bytes.len() >= 12 && &bytes[..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        Some(ImageFormat::Webp)
    } else if bytes.starts_with(b"BM") {
        Some(ImageFormat::Bmp)
    } else if bytes.starts_with(b"II*\0") || bytes.starts_with(b"MM\0*") {
        Some(ImageFormat::Tiff)
    } else {
        let head = String::from_utf8_lossy(&bytes[..bytes.len().min(512)]).to_lowercase();
        (head.contains("<svg") || (head.trim_start().starts_with("<?xml") && head.contains("svg")))
            .then_some(ImageFormat::Svg)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_by_their_first_bytes() {
        assert_eq!(format_of(b"\x89PNG\r\n\x1a\n...."), Some(ImageFormat::Png));
        assert_eq!(format_of(&[0xFF, 0xD8, 0xFF, 0xE0]), Some(ImageFormat::Jpeg));
        assert_eq!(format_of(b"RIFF....WEBPVP8 "), Some(ImageFormat::Webp));
        assert_eq!(format_of(b"<?xml version=\"1.0\"?><svg></svg>"), Some(ImageFormat::Svg));
        assert_eq!(format_of(b"<html>"), None);
    }

    #[test]
    fn least_used_logos_go_first() {
        let mut logos = Logos::new();
        let image = || Some(Arc::new(Image::from_bytes(ImageFormat::Png, vec![1])));
        for n in 0..CAPACITY + 1 {
            logos.arrived(format!("k{n}"), image());
        }
        assert!(!logos.images.contains_key("k0"));
        assert!(logos.images.contains_key("k1"));
        logos.arrived("none".into(), None);
        assert_eq!(logos.get("none", "x", None), None);
        assert!(!logos.pending.contains("none"));
    }

    #[test]
    fn cache_names_are_the_address_hash() {
        assert_eq!(hex(&Sha256::digest(b"abc"))[..8], *"ba7816bf");
    }
}
