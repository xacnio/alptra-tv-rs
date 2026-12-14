//! The Drive half of a sync: the list, the files that changed downloaded,
//! the merge (given), and this device's own file uploaded only when its records changed or it is missing.

use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::path::Path;
use std::sync::atomic::AtomicBool;

use anyhow::Result;
use chrono::{DateTime, NaiveDate, NaiveDateTime};
use serde_json::Value;

use super::drive_client::DriveFile;
use super::sync_format::{self, JsonObject, Records, SyncDevice, SyncRecord};

/// What a sync needs of Google Drive: the real client in the program, a fake in the tests.
pub trait SyncDrive {
    fn list(&self, cancel: &AtomicBool) -> Result<Vec<DriveFile>>;

    fn download(&self, id: &str, cancel: &AtomicBool) -> Result<String>;

    /// Makes a file in the application folder; its id.
    fn create(&self, name: &str, json: &str, cancel: &AtomicBool) -> Result<String>;

    /// Writes a file's content again. False when the file is gone.
    fn update(&self, id: &str, json: &str, cancel: &AtomicBool) -> Result<bool>;
}

/// A file of another device, as it was last downloaded.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RemoteFile {
    pub name: String,
    pub modified: String,
    pub content: String,
}

/// What sync keeps between runs besides `last`: its own file's id, the hash of the records it last uploaded, the
/// other files as last read, and how the last run went.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SyncState {
    pub own_file_id: Option<String>,
    /// SHA-256 of the records last uploaded (`sync_format::records_hash`); empty before the first upload.
    pub uploaded_hash: String,
    pub email: String,
    pub last_sync_ms: i64,
    pub last_error: String,
    pub files: BTreeMap<String, RemoteFile>,
}

impl SyncState {
    pub fn to_json(&self) -> String {
        let mut files = JsonObject::new();
        for (id, file) in &self.files {
            let mut item = JsonObject::new();
            item.insert("name".into(), Value::String(file.name.clone()));
            item.insert("modified".into(), Value::String(file.modified.clone()));
            item.insert("content".into(), Value::String(file.content.clone()));
            files.insert(id.clone(), Value::Object(item));
        }
        let mut json = JsonObject::new();
        json.insert("ownFileId".into(), self.own_file_id.clone().map_or(Value::Null, Value::String));
        json.insert("uploadedHash".into(), Value::String(self.uploaded_hash.clone()));
        json.insert("email".into(), Value::String(self.email.clone()));
        json.insert("lastSync".into(), Value::from(self.last_sync_ms));
        json.insert("lastError".into(), Value::String(self.last_error.clone()));
        json.insert("files".into(), Value::Object(files));
        sync_format::to_json_string(&Value::Object(json))
    }

    pub fn read(path: &Path) -> SyncState {
        match fs::read(path) {
            Ok(bytes) => Self::parse(String::from_utf8_lossy(&bytes).trim_start_matches('\u{feff}')),
            Err(_) => SyncState::default(),
        }
    }

    /// Lost, it is only read again: every file is downloaded once more, and this one's uploaded.
    pub fn parse(text: &str) -> SyncState {
        Self::try_parse(text).unwrap_or_default()
    }

    fn try_parse(text: &str) -> Option<SyncState> {
        let Value::Object(json) = serde_json::from_str::<Value>(text).ok()? else {
            return Some(SyncState::default());
        };
        let mut state = SyncState {
            own_file_id: optional_text(&json, "ownFileId")?,
            uploaded_hash: optional_text(&json, "uploadedHash")?.unwrap_or_default(),
            email: optional_text(&json, "email")?.unwrap_or_default(),
            last_sync_ms: match json.get("lastSync") {
                None | Some(Value::Null) => 0,
                Some(value) => value.as_i64()?,
            },
            last_error: optional_text(&json, "lastError")?.unwrap_or_default(),
            files: BTreeMap::new(),
        };
        if let Some(Value::Object(files)) = json.get("files") {
            for (id, file) in files {
                if let Value::Object(item) = file {
                    state.files.insert(
                        id.clone(),
                        RemoteFile {
                            name: optional_text(item, "name")?.unwrap_or_default(),
                            modified: optional_text(item, "modified")?.unwrap_or_default(),
                            content: optional_text(item, "content")?.unwrap_or_default(),
                        },
                    );
                }
            }
        }
        Some(state)
    }
}

/// A text field: none when missing or null; the whole state is unreadable (outer none) when it is another type.
fn optional_text(json: &JsonObject, name: &str) -> Option<Option<String>> {
    match json.get(name) {
        None | Some(Value::Null) => Some(None),
        Some(Value::String(text)) => Some(Some(text.clone())),
        Some(_) => None,
    }
}

/// What one sync did with Drive.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SyncRoundResult {
    /// Sync files listed, this device's own included.
    pub files: usize,
    /// Other devices' files listed.
    pub peers: usize,
    /// The records of the merged state, as written (or as they would have been).
    pub records: Vec<SyncRecord>,
    /// Whether this device's own file was written.
    pub uploaded: bool,
    /// Other devices' files downloaded, because new or changed.
    pub downloaded: usize,
    /// The latest `modifiedTime` of another device's file; 0 for none.
    pub latest_peer_change_ms: i64,
    /// The latest `modifiedTime` of any file, this device's own included; 0 for none.
    pub latest_change_ms: i64,
}

pub fn run(
    drive: &dyn SyncDrive,
    state: &mut SyncState,
    device: &SyncDevice,
    merge: impl FnOnce(Vec<Records>) -> Result<Records>,
    now_ms: i64,
    cancel: &AtomicBool,
    reading: Option<&dyn Fn(usize, usize)>,
) -> Result<SyncRoundResult> {
    let own_name = sync_format::file_name(&device.id);

    // 1-2: the files there are, read again only where they changed.
    let files = drive.list(cancel)?;
    let mut remotes = Vec::new();
    let mut seen = HashSet::new();
    let mut own_listed = false;
    let mut downloaded = 0;
    let mut latest_peer = 0;
    let mut latest = 0;
    let peers = files.iter().filter(|file| file.name != own_name).count();
    let mut read = 0;
    for file in &files {
        let modified = modified_ms(&file.modified_time);
        latest = latest.max(modified);
        if file.name == own_name {
            own_listed = true;
            let known = state.own_file_id.as_ref().is_some_and(|own| files.iter().any(|other| &other.id == own));
            if !known {
                state.own_file_id = Some(file.id.clone());
            }
            continue;
        }

        latest_peer = latest_peer.max(modified);
        read += 1;
        if let Some(reading) = reading {
            reading(read, peers);
        }
        seen.insert(file.id.clone());
        let fresh = state.files.get(&file.id).is_none_or(|held| held.modified != file.modified_time);
        if fresh {
            let content = drive.download(&file.id, cancel)?;
            state.files.insert(
                file.id.clone(),
                RemoteFile { name: file.name.clone(), modified: file.modified_time.clone(), content },
            );
            downloaded += 1;
        }
        remotes.push(sync_format::parse_file(&state.files[&file.id].content));
    }

    state.files.retain(|id, _| seen.contains(id));

    // 3: local changes, the merge and what won: the caller's.
    let merged = merge(remotes)?;
    let records = sync_format::writable(merged.values(), now_ms);

    // 4: this device's own file, only when its records are not what was last uploaded.
    let hash = sync_format::records_hash(&records);
    let upload = needs_upload(&hash, Some(&state.uploaded_hash), own_listed);
    if upload {
        let json = sync_format::file_json(device, &records, now_ms);
        let updated = match &state.own_file_id {
            Some(own) => drive.update(own, &json, cancel)?,
            None => false,
        };
        if !updated {
            state.own_file_id = Some(drive.create(&own_name, &json, cancel)?);
        }
        state.uploaded_hash = hash;
        latest = latest.max(now_ms);
    }

    Ok(SyncRoundResult {
        files: files.len(),
        peers,
        records,
        uploaded: upload,
        downloaded,
        latest_peer_change_ms: latest_peer,
        latest_change_ms: latest,
    })
}

/// The own file is written when its records differ from the last upload's, or it is not in the list.
pub fn needs_upload(records_hash: &str, uploaded_hash: Option<&str>, own_listed: bool) -> bool {
    !own_listed || uploaded_hash != Some(records_hash)
}

/// Drive's RFC 3339 `modifiedTime` as Unix milliseconds; 0 when unreadable. A time without a zone is UTC.
pub fn modified_ms(modified_time: &str) -> i64 {
    let text = modified_time.trim();
    if let Ok(time) = DateTime::parse_from_rfc3339(text) {
        return time.timestamp_millis();
    }
    for format in ["%Y-%m-%dT%H:%M:%S%.f", "%Y-%m-%d %H:%M:%S%.f", "%Y-%m-%dT%H:%M", "%Y-%m-%d %H:%M"] {
        if let Ok(time) = NaiveDateTime::parse_from_str(text, format) {
            return time.and_utc().timestamp_millis();
        }
    }
    if let Ok(date) = NaiveDate::parse_from_str(text, "%Y-%m-%d") {
        return date.and_hms_opt(0, 0, 0).map_or(0, |time| time.and_utc().timestamp_millis());
    }
    0
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use super::*;

    #[derive(Default)]
    struct FakeDrive {
        files: RefCell<Vec<(DriveFile, String)>>,
        downloads: RefCell<usize>,
        writes: RefCell<usize>,
    }

    impl FakeDrive {
        fn put(&self, id: &str, name: &str, modified: &str, content: &str) {
            let mut files = self.files.borrow_mut();
            files.retain(|(file, _)| file.id != id);
            files
                .push((DriveFile { id: id.into(), name: name.into(), modified_time: modified.into() }, content.into()));
        }
    }

    impl SyncDrive for FakeDrive {
        fn list(&self, _: &AtomicBool) -> Result<Vec<DriveFile>> {
            Ok(self.files.borrow().iter().map(|(file, _)| file.clone()).collect())
        }

        fn download(&self, id: &str, _: &AtomicBool) -> Result<String> {
            *self.downloads.borrow_mut() += 1;
            Ok(self.files.borrow().iter().find(|(file, _)| file.id == id).map(|(_, c)| c.clone()).unwrap_or_default())
        }

        fn create(&self, name: &str, json: &str, _: &AtomicBool) -> Result<String> {
            *self.writes.borrow_mut() += 1;
            let id = format!("id-{name}");
            self.put(&id, name, "2026-01-01T00:00:00.000Z", json);
            Ok(id)
        }

        fn update(&self, id: &str, json: &str, _: &AtomicBool) -> Result<bool> {
            *self.writes.borrow_mut() += 1;
            let Some(name) = self.files.borrow().iter().find(|(file, _)| file.id == id).map(|(f, _)| f.name.clone())
            else {
                return Ok(false);
            };
            self.put(id, &name, "2026-01-01T00:00:01.000Z", json);
            Ok(true)
        }
    }

    fn device(id: &str) -> SyncDevice {
        SyncDevice { id: id.into(), name: "PC".into(), platform: "windows".into(), app: "2.0.0".into() }
    }

    fn peer_file(time: i64) -> String {
        let records = [SyncRecord::new("profile/x", time, "peer", Some(JsonObject::new()))];
        sync_format::file_json(&device("peer"), &records, time)
    }

    #[test]
    fn downloads_only_what_changed_and_uploads_only_new_records() {
        let drive = FakeDrive::default();
        drive.put("p1", &sync_format::file_name("peer"), "2026-01-01T10:00:00.000Z", &peer_file(5));
        drive.put("junk", "other.json", "2026-01-01T10:00:00.000Z", "{}");
        let cancel = AtomicBool::new(false);
        let mut state = SyncState::default();
        let me = device("me");
        let pass = |remotes: Vec<Records>| Ok(sync_format::merge(&remotes));

        let first = run(&drive, &mut state, &me, pass, 100, &cancel, None).unwrap();
        assert_eq!((first.files, first.peers, first.downloaded), (2, 2, 2));
        assert!(first.uploaded);
        assert_eq!(first.records.len(), 1);
        assert_eq!(state.own_file_id.as_deref(), Some("id-alptra-sync-v1-me.json"));
        assert_eq!(first.latest_peer_change_ms, modified_ms("2026-01-01T10:00:00Z"));

        let second = run(&drive, &mut state, &me, pass, 200, &cancel, None).unwrap();
        assert_eq!(second.downloaded, 0);
        assert!(!second.uploaded);
        assert_eq!(*drive.writes.borrow(), 1);

        // The peer writes again; its file is read again, and the merged records change, so this one is written.
        drive.put("p1", &sync_format::file_name("peer"), "2026-01-01T11:00:00.000Z", &peer_file(7));
        let third = run(&drive, &mut state, &me, pass, 300, &cancel, None).unwrap();
        assert_eq!(third.downloaded, 1);
        assert!(third.uploaded);
        assert_eq!(*drive.writes.borrow(), 2);

        // A file gone from the list is forgotten.
        drive.files.borrow_mut().retain(|(file, _)| file.id != "junk");
        run(&drive, &mut state, &me, pass, 400, &cancel, None).unwrap();
        assert!(!state.files.contains_key("junk"));
        assert!(state.files.contains_key("p1"));
    }

    #[test]
    fn missing_own_file_is_written_again() {
        assert!(needs_upload("a", Some("a"), false));
        assert!(needs_upload("a", Some("b"), true));
        assert!(!needs_upload("a", Some("a"), true));
        assert!(needs_upload("a", None, true));
    }

    #[test]
    fn modified_times() {
        assert_eq!(modified_ms("2024-01-01T00:00:00.000Z"), 1_704_067_200_000);
        assert_eq!(modified_ms("2024-01-01T03:00:00.500+03:00"), 1_704_067_200_500);
        assert_eq!(modified_ms("2024-01-01T00:00:00"), 1_704_067_200_000);
        assert_eq!(modified_ms("garbage"), 0);
    }

    #[test]
    fn state_round_trips_and_survives_damage() {
        let mut state = SyncState {
            own_file_id: Some("own".into()),
            uploaded_hash: "abc".into(),
            email: "a@b.example".into(),
            last_sync_ms: 1_730_000_000_000,
            last_error: String::new(),
            files: BTreeMap::new(),
        };
        state.files.insert(
            "f1".into(),
            RemoteFile { name: "alptra-sync-v1-x.json".into(), modified: "m".into(), content: r#"{"a":"<b>"}"#.into() },
        );
        let text = state.to_json();
        assert_eq!(
            text,
            concat!(
                r#"{"ownFileId":"own","uploadedHash":"abc","email":"a@b.example","lastSync":1730000000000,"lastError":"","#,
                r#""files":{"f1":{"name":"alptra-sync-v1-x.json","modified":"m","content":"{\u0022a\u0022:\u0022\u003Cb\u003E\u0022}"}}}"#
            )
        );
        assert_eq!(SyncState::parse(&text), state);
        assert_eq!(SyncState::parse(r#"{"ownFileId":null}"#), SyncState::default());
        assert_eq!(SyncState::parse(r#"{"ownFileId":5,"email":"x"}"#), SyncState::default());
        assert_eq!(SyncState::parse("broken"), SyncState::default());
    }
}
