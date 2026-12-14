//! The Drive API v3 over plain HTTP, only as far as sync needs it: the hidden application folder (`appDataFolder`)
//! listed, a file read, made, written again and deleted.

use std::fmt;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use anyhow::Result;
use serde_json::Value;

use super::google_oauth::{random_bytes, GoogleOAuth};
use super::sync_format::{self, hex, segment, JsonObject, FILE_PREFIX};
use super::sync_round::SyncDrive;
use crate::iptv::refresher::Cancelled;

const API: &str = "https://www.googleapis.com/drive/v3";
const UPLOAD: &str = "https://www.googleapis.com/upload/drive/v3";

/// How long one request to Google may take.
pub const TIMEOUT: Duration = Duration::from_secs(60);

/// A file of the application's Drive folder, as the list gives it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DriveFile {
    pub id: String,
    pub name: String,
    pub modified_time: String,
}

/// Google Drive answered with an error status.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DriveError {
    pub status: u16,
    pub message: String,
}

impl fmt::Display for DriveError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for DriveError {}

/// The client sync talks to Google with: a minute per request, the files sent compressed when asked to (gzip, and
/// "gzip" in the user agent, as Google's APIs want it).
pub fn http_agent(app_version: &str) -> ureq::Agent {
    let version = if app_version.is_empty() { "1" } else { app_version };
    ureq::AgentBuilder::new().timeout(TIMEOUT).user_agent(&format!("AlptraTV/{version} (gzip)")).build()
}

pub struct DriveClient {
    http: ureq::Agent,
    auth: Arc<GoogleOAuth>,
}

enum Body<'a> {
    None,
    Json(&'a str),
    Related { boundary: String, body: String },
}

impl DriveClient {
    pub fn new(http: ureq::Agent, auth: Arc<GoogleOAuth>) -> Self {
        Self { http, auth }
    }

    pub fn delete(&self, id: &str, cancel: &AtomicBool) -> Result<()> {
        match self.send("DELETE", &format!("{API}/files/{}", segment(id)), &Body::None, cancel) {
            Err(error) if error.downcast_ref::<DriveError>().is_some_and(|error| error.status == 404) => Ok(()),
            other => other.map(|_| ()),
        }
    }

    /// The signed-in account's address, for the settings to show. Drive's own "about" answers with the appdata
    /// scope alone.
    pub fn account_email(&self, cancel: &AtomicBool) -> Result<String> {
        let url = format!("{API}/about?fields={}", segment("user(emailAddress)"));
        let about = parse(&self.send("GET", &url, &Body::None, cancel)?)?;
        Ok(about.get("user").and_then(Value::as_object).map(|user| field(user, "emailAddress")).unwrap_or_default())
    }

    /// Sends with the access token; once more with a renewed one if Google says it has lapsed.
    fn send(&self, method: &str, url: &str, body: &Body, cancel: &AtomicBool) -> Result<String> {
        for attempt in 0.. {
            if cancel.load(Ordering::Relaxed) {
                return Err(Cancelled.into());
            }
            let token = self.auth.access_token(attempt > 0, cancel)?;
            let request = self.http.request(method, url).set("Authorization", &format!("Bearer {token}"));
            let answer = match body {
                Body::None => request.call(),
                Body::Json(json) => request.set("Content-Type", "application/json; charset=utf-8").send_string(json),
                Body::Related { boundary, body } => request
                    .set("Content-Type", &format!("multipart/related; boundary=\"{boundary}\""))
                    .send_string(body),
            };
            match answer {
                Ok(response) => return Ok(response.into_string()?),
                Err(ureq::Error::Status(401, _)) if attempt == 0 => continue,
                Err(ureq::Error::Status(status, _)) => {
                    return Err(DriveError {
                        status,
                        message: format!("Google Drive refused the request (HTTP {status})."),
                    }
                    .into())
                }
                Err(error) => return Err(error.into()),
            }
        }
        unreachable!("the loop returns")
    }
}

impl SyncDrive for DriveClient {
    /// Every sync file in the folder, every device's.
    fn list(&self, cancel: &AtomicBool) -> Result<Vec<DriveFile>> {
        let mut files = Vec::new();
        let mut page: Option<String> = None;
        loop {
            let url = list_url(page.as_deref());
            let list = parse(&self.send("GET", &url, &Body::None, cancel)?)?;
            if let Some(Value::Array(items)) = list.get("files") {
                for item in items.iter().filter_map(Value::as_object) {
                    let name = field(item, "name");
                    // "contains" matches anywhere in the name; only a name that starts so is a sync file.
                    if name.starts_with(FILE_PREFIX) {
                        files.push(DriveFile {
                            id: field(item, "id"),
                            name,
                            modified_time: field(item, "modifiedTime"),
                        });
                    }
                }
            }
            page = list.get("nextPageToken").and_then(Value::as_str).map(str::to_owned);
            if page.as_deref().is_none_or(str::is_empty) {
                return Ok(files);
            }
        }
    }

    fn download(&self, id: &str, cancel: &AtomicBool) -> Result<String> {
        self.send("GET", &format!("{API}/files/{}?alt=media", segment(id)), &Body::None, cancel)
    }

    fn create(&self, name: &str, json: &str, cancel: &AtomicBool) -> Result<String> {
        let boundary = hex(&random_bytes(16)?);
        let body = Body::Related { body: related_body(&boundary, name, json), boundary };
        let created =
            parse(&self.send("POST", &format!("{UPLOAD}/files?uploadType=multipart&fields=id"), &body, cancel)?)?;
        Ok(field(&created, "id"))
    }

    fn update(&self, id: &str, json: &str, cancel: &AtomicBool) -> Result<bool> {
        let url = format!("{UPLOAD}/files/{}?uploadType=media&fields=id", segment(id));
        match self.send("PATCH", &url, &Body::Json(json), cancel) {
            Ok(_) => Ok(true),
            Err(error) if error.downcast_ref::<DriveError>().is_some_and(|error| error.status == 404) => Ok(false),
            Err(error) => Err(error),
        }
    }
}

fn list_url(page: Option<&str>) -> String {
    let mut url = format!(
        "{API}/files?spaces=appDataFolder&pageSize=1000&q={}&fields={}",
        segment(&format!("name contains '{FILE_PREFIX}' and trashed = false")),
        segment("nextPageToken,files(id,name,modifiedTime)"),
    );
    if let Some(page) = page {
        url.push_str("&pageToken=");
        url.push_str(&segment(page));
    }
    url
}

/// The metadata and the content of a new file, as one multipart/related body.
fn related_body(boundary: &str, name: &str, json: &str) -> String {
    let mut metadata = JsonObject::new();
    metadata.insert("name".into(), Value::String(name.to_owned()));
    metadata.insert("parents".into(), Value::Array(vec![Value::String("appDataFolder".into())]));
    let metadata = sync_format::to_json_string(&Value::Object(metadata));
    let part = "Content-Type: application/json; charset=utf-8";
    format!("--{boundary}\r\n{part}\r\n\r\n{metadata}\r\n--{boundary}\r\n{part}\r\n\r\n{json}\r\n--{boundary}--\r\n")
}

fn parse(text: &str) -> Result<JsonObject> {
    match serde_json::from_str::<Value>(text)? {
        Value::Object(object) => Ok(object),
        _ => Err(anyhow::anyhow!("Google Drive sent an answer that is not an object.")),
    }
}

fn field(item: &JsonObject, name: &str) -> String {
    item.get(name).and_then(Value::as_str).unwrap_or_default().to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requests_as_drive_wants_them() {
        assert_eq!(
            list_url(None),
            "https://www.googleapis.com/drive/v3/files?spaces=appDataFolder&pageSize=1000\
             &q=name%20contains%20%27alptra-sync-v1-%27%20and%20trashed%20%3D%20false\
             &fields=nextPageToken%2Cfiles%28id%2Cname%2CmodifiedTime%29"
        );
        assert!(list_url(Some("a/b")).ends_with("&pageToken=a%2Fb"));
        assert_eq!(
            related_body("B", "alptra-sync-v1-x.json", "{}"),
            "--B\r\nContent-Type: application/json; charset=utf-8\r\n\r\n\
             {\"name\":\"alptra-sync-v1-x.json\",\"parents\":[\"appDataFolder\"]}\r\n\
             --B\r\nContent-Type: application/json; charset=utf-8\r\n\r\n{}\r\n--B--\r\n"
        );
    }
}
