//! The channel logos shipped with the native application.
//!
//! A broadcast carries only a name, so logos live in one packed file and are
//! found by folding the service name into a key:
//!
//! ```text
//! "DTVLOGO1"       8 bytes
//! count            u32 LE
//! count entries    48 byte key, u32 LE offset, u32 LE length
//! the image blobs
//! ```
//!
//! Names rarely match a key first time (the broadcast writes TRT1 HD where the
//! archive filed trt-1), so the lookup tries the native series of rewrites.

use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

const MAGIC: &[u8; 8] = b"DTVLOGO1";
const KEY_SIZE: usize = 48;
const ENTRY_SIZE: usize = KEY_SIZE + 8;

const QUALITY_WORDS: [&str; 8] = ["hd", "sd", "fhd", "uhd", "4k", "hevc", "h265", "hq"];

pub struct LogoPack {
    path: PathBuf,
    entries: HashMap<String, (u32, u32)>,
}

impl LogoPack {
    /// The pack, or None when there is none or it is unreadable: the list then shows names only.
    pub fn open(path: &Path) -> Option<Self> {
        let mut file = File::open(path).ok()?;
        let file_length = file.metadata().ok()?.len();
        let mut heading = [0u8; 12];
        file.read_exact(&mut heading).ok()?;
        if &heading[..8] != MAGIC {
            return None;
        }
        let count = i32::from_le_bytes(heading[8..12].try_into().ok()?);
        if count < 0 || 12 + count as u64 * ENTRY_SIZE as u64 > file_length {
            return None;
        }

        let mut table = vec![0u8; count as usize * ENTRY_SIZE];
        file.read_exact(&mut table).ok()?;
        let mut entries = HashMap::with_capacity(count as usize);
        for entry in table.as_chunks::<ENTRY_SIZE>().0 {
            let key_length = entry[..KEY_SIZE].iter().position(|&b| b == 0).unwrap_or(KEY_SIZE);
            let key: String = entry[..key_length].iter().map(|&b| if b < 0x80 { b as char } else { '?' }).collect();
            let offset = i32::from_le_bytes(entry[KEY_SIZE..KEY_SIZE + 4].try_into().unwrap());
            let length = i32::from_le_bytes(entry[KEY_SIZE + 4..].try_into().unwrap());
            if !key.is_empty() && offset >= 0 && length > 0 && offset as u64 + length as u64 <= file_length {
                entries.insert(key, (offset as u32, length as u32));
            }
        }
        Some(Self { path: path.to_path_buf(), entries })
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// The logo for a service as a file under `cache_directory`, or None. A file, because decoding many images
    /// from memory at once made the imaging component fail at random.
    pub fn find_file(&self, service_name: &str, cache_directory: &Path) -> Option<PathBuf> {
        let path = cache_directory.join(format!("{}.png", key(service_name)));

        // An empty file is a failed earlier write; trusting it would leave the channel logo-less.
        if fs::metadata(&path).map(|m| m.is_file() && m.len() > 0).unwrap_or(false) {
            return Some(path);
        }

        let blob = self.find(service_name)?;
        fs::create_dir_all(cache_directory).ok()?;
        // Written aside and moved into place, so a torn write never leaves half an image.
        let mut staging = path.clone().into_os_string();
        staging.push(".part");
        let staging = PathBuf::from(staging);
        fs::write(&staging, &blob).ok()?;
        fs::rename(&staging, &path).ok()?;
        Some(path)
    }

    /// The encoded image for a service, or None when the set has none.
    pub fn find(&self, service_name: &str) -> Option<Vec<u8>> {
        let key = resolve(service_name, |k| self.entries.contains_key(k))?;
        let &(offset, length) = self.entries.get(&key)?;
        let mut file = File::open(&self.path).ok()?;
        file.seek(SeekFrom::Start(offset as u64)).ok()?;
        let mut blob = vec![0u8; length as usize];
        file.read_exact(&mut blob).ok()?;
        Some(blob)
    }
}

/// The key a service name is filed under, by the ladder of rewrites the pack
/// and the address list share; `has` says whether a key is in the set searched.
pub fn resolve(service_name: &str, has: impl Fn(&str) -> bool) -> Option<String> {
    let key = key(service_name);
    if key.is_empty() {
        return None;
    }

    let mut work = key;
    loop {
        if has(&work) {
            return Some(work);
        }

        let cut = work.rfind('-');
        let (prefix, last) = match cut {
            Some(cut) => (&work[..=cut], &work[cut + 1..]),
            None => ("", work.as_str()),
        };
        if last.is_empty() {
            return None;
        }

        // An archive often files the HD version of a plainly named channel: beIN GURME is bein-gurme-hd.
        let hd = format!("{work}-hd");
        if !is_quality_word(last) && has(&hd) {
            return Some(hd);
        }

        if last.bytes().all(|b| b.is_ascii_digit()) {
            // A trailing number written against the word before it: SINEMA TV 2 is sinema-tv2.
            if let Some(cut) = cut {
                let joined = format!("{}{last}", &work[..cut]);
                if has(&joined) {
                    return Some(joined);
                }
            }
        } else {
            // The other way round: TRT1 HD is filed as trt-1. Only letters then digits to the end split.
            let letters = last.bytes().take_while(u8::is_ascii_lowercase).count();
            if letters > 0 && letters < last.len() && last[letters..].bytes().all(|b| b.is_ascii_digit()) {
                let split = format!("{prefix}{}-{}", &last[..letters], &last[letters..]);
                if has(&split) {
                    return Some(split);
                }
            }
        }

        // Drop only a quality word or "tv", so FLASH HABER never ends up wearing the FLASH logo:
        // a wrong logo is worse than none.
        let cut = cut?;
        if !is_quality_word(last) && last != "tv" {
            return None;
        }
        work.truncate(cut);
    }
}

fn is_quality_word(word: &str) -> bool {
    QUALITY_WORDS.contains(&word)
}

/// Folds a service name to a key: accented and Turkish letters to ASCII, lower
/// case, anything but a letter or digit a separator, runs of separators collapsed.
pub fn key(name: &str) -> String {
    let mut key = String::with_capacity(name.len());
    for raw in name.chars() {
        if is_combining_mark(raw) {
            continue;
        }
        let ch = fold(raw);
        if ch.is_ascii_lowercase() || ch.is_ascii_digit() {
            key.push(ch);
        } else if !key.is_empty() && !key.ends_with('-') {
            key.push('-');
        }
    }
    let trimmed = key.trim_end_matches('-').len();
    key.truncate(trimmed);
    key
}

/// Combining marks of the Latin-script blocks: dropped, like the accent split off by canonical decomposition.
fn is_combining_mark(c: char) -> bool {
    matches!(c as u32,
        0x0300..=0x036F | 0x1AB0..=0x1ABD | 0x1DC0..=0x1DFF | 0x20D0..=0x20DC | 0x20E1 | 0x20E5..=0x20F0 | 0xFE20..=0xFE2F)
}

/// Letters whose canonical decomposition is an ASCII letter plus accents (Unicode 15.1),
/// by that letter; dotless i does not decompose and is named outright.
const FOLDS: [(char, &str); 26] = [
    ('a', "ÀÁÂÃÄÅàáâãäåĀāĂăĄąǍǎǞǟǠǡǺǻȀȁȂȃȦȧḀḁẠạẢảẤấẦầẨẩẪẫẬậẮắẰằẲẳẴẵẶặÅ"),
    ('b', "ḂḃḄḅḆḇ"),
    ('c', "ÇçĆćĈĉĊċČčḈḉ"),
    ('d', "ĎďḊḋḌḍḎḏḐḑḒḓ"),
    ('e', "ÈÉÊËèéêëĒēĔĕĖėĘęĚěȄȅȆȇȨȩḔḕḖḗḘḙḚḛḜḝẸẹẺẻẼẽẾếỀềỂểỄễỆệ"),
    ('f', "Ḟḟ"),
    ('g', "ĜĝĞğĠġĢģǦǧǴǵḠḡ"),
    ('h', "ĤĥȞȟḢḣḤḥḦḧḨḩḪḫẖ"),
    ('i', "ÌÍÎÏìíîïĨĩĪīĬĭĮįİǏǐȈȉȊȋḬḭḮḯỈỉỊịı"),
    ('j', "Ĵĵǰ"),
    ('k', "ĶķǨǩḰḱḲḳḴḵK"),
    ('l', "ĹĺĻļĽľḶḷḸḹḺḻḼḽ"),
    ('m', "ḾḿṀṁṂṃ"),
    ('n', "ÑñŃńŅņŇňǸǹṄṅṆṇṈṉṊṋ"),
    ('o', "ÒÓÔÕÖòóôõöŌōŎŏŐőƠơǑǒǪǫǬǭȌȍȎȏȪȫȬȭȮȯȰȱṌṍṎṏṐṑṒṓỌọỎỏỐốỒồỔổỖỗỘộỚớỜờỞởỠỡỢợ"),
    ('p', "ṔṕṖṗ"),
    ('q', ""),
    ('r', "ŔŕŖŗŘřȐȑȒȓṘṙṚṛṜṝṞṟ"),
    ('s', "ŚśŜŝŞşŠšȘșṠṡṢṣṤṥṦṧṨṩ"),
    ('t', "ŢţŤťȚțṪṫṬṭṮṯṰṱẗ"),
    ('u', "ÙÚÛÜùúûüŨũŪūŬŭŮůŰűŲųƯưǓǔǕǖǗǘǙǚǛǜȔȕȖȗṲṳṴṵṶṷṸṹṺṻỤụỦủỨứỪừỬửỮữỰự"),
    ('v', "ṼṽṾṿ"),
    ('w', "ŴŵẀẁẂẃẄẅẆẇẈẉẘ"),
    ('x', "ẊẋẌẍ"),
    ('y', "ÝýÿŶŷŸȲȳẎẏẙỲỳỴỵỶỷỸỹ"),
    ('z', "ŹźŻżŽžẐẑẒẓẔẕ"),
];

fn fold(c: char) -> char {
    if c.is_ascii() {
        return c.to_ascii_lowercase();
    }
    FOLDS.iter().find(|(_, from)| from.contains(c)).map(|&(to, _)| to).unwrap_or(c)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pack(dir: &Path, logos: &[(&str, &[u8])]) -> PathBuf {
        let mut table = Vec::new();
        let mut blobs = Vec::new();
        let base = 12 + logos.len() * ENTRY_SIZE;
        for (key, blob) in logos {
            let mut name = [0u8; KEY_SIZE];
            name[..key.len()].copy_from_slice(key.as_bytes());
            table.extend_from_slice(&name);
            table.extend_from_slice(&((base + blobs.len()) as u32).to_le_bytes());
            table.extend_from_slice(&(blob.len() as u32).to_le_bytes());
            blobs.extend_from_slice(blob);
        }
        let mut bytes = MAGIC.to_vec();
        bytes.extend_from_slice(&(logos.len() as u32).to_le_bytes());
        bytes.extend(table);
        bytes.extend(blobs);
        let path = dir.join("logos.dat");
        fs::write(&path, bytes).unwrap();
        path
    }

    #[test]
    fn folds_names() {
        assert_eq!(key("TRT 1 HD"), "trt-1-hd");
        assert_eq!(key("  Şok Çağrı İzle!! "), "sok-cagri-izle");
        assert_eq!(key("Cafe\u{301} TV"), "cafe-tv");
        assert_eq!(key("Ünlü & Öz"), "unlu-oz");
        assert_eq!(key("---"), "");
    }

    #[test]
    fn resolves_by_ladder() {
        let set = ["trt-1", "bein-gurme-hd", "sinema-tv2", "flash", "kanal-d"];
        let has = |k: &str| set.contains(&k);
        assert_eq!(resolve("TRT1 HD", has).as_deref(), Some("trt-1"));
        assert_eq!(resolve("beIN GURME", has).as_deref(), Some("bein-gurme-hd"));
        assert_eq!(resolve("SINEMA TV 2", has).as_deref(), Some("sinema-tv2"));
        assert_eq!(resolve("Kanal D HD", has).as_deref(), Some("kanal-d"));
        assert_eq!(resolve("FLASH HABER", has), None);
        assert_eq!(resolve("", has), None);
    }

    #[test]
    fn reads_pack_and_caches_files() {
        let dir = tempfile::tempdir().unwrap();
        let path = pack(dir.path(), &[("trt-1", b"png-one"), ("show-tv", b"png-two")]);
        let pack = LogoPack::open(&path).unwrap();
        assert_eq!(pack.len(), 2);
        assert_eq!(pack.find("TRT 1").as_deref(), Some(&b"png-one"[..]));
        assert_eq!(pack.find("Show TV HD").as_deref(), Some(&b"png-two"[..]));
        assert_eq!(pack.find("Unknown"), None);

        let cache = dir.path().join("cache");
        let file = pack.find_file("TRT1 HD", &cache).unwrap();
        assert_eq!(file, cache.join("trt1-hd.png"));
        assert_eq!(fs::read(&file).unwrap(), b"png-one");
        assert!(pack.find_file("Unknown", &cache).is_none());
    }

    #[test]
    fn rejects_bad_packs() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("bad.dat");
        fs::write(&path, b"DTVLOGO2\0\0\0\0").unwrap();
        assert!(LogoPack::open(&path).is_none());
        fs::write(&path, b"DTVLOGO1\x05\0\0\0").unwrap();
        assert!(LogoPack::open(&path).is_none());
        assert!(LogoPack::open(&dir.path().join("missing.dat")).is_none());
    }
}
