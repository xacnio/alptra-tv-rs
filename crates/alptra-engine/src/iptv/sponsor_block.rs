//! Reads SponsorBlock's segments for a video. The video is never named to the service: only the first four
//! characters of its id's SHA-256 are sent, and the video is picked out of the answer here.

use std::sync::OnceLock;
use std::time::Duration;

use anyhow::{bail, Result};
use serde_json::Value;
use sha2::{Digest, Sha256};

use super::youtube::escape_data;
use super::yt_dlp::hex;

const SERVER: &str = "https://sponsor.ajay.app";

/// A stretch of a video the community has marked, in seconds.
#[derive(Clone, Debug, PartialEq)]
pub struct SponsorSegment {
    pub id: String,
    pub category: String,
    pub start: f64,
    pub end: f64,
}

fn http() -> &'static ureq::Agent {
    static AGENT: OnceLock<ureq::Agent> = OnceLock::new();
    AGENT.get_or_init(|| {
        ureq::AgentBuilder::new()
            .timeout_connect(Duration::from_secs(10))
            .timeout(Duration::from_secs(20))
            .user_agent("AlptraTV/1.0")
            .build()
    })
}

/// The segments to skip in a video, earliest first; empty when there are none.
pub fn segments(video_id: &str, categories: &[&str]) -> Result<Vec<SponsorSegment>> {
    if categories.is_empty() {
        return Ok(Vec::new());
    }
    let prefix = &hex(&Sha256::digest(video_id.as_bytes()))[..4];
    let wanted: Vec<String> = categories.iter().map(|c| format!("\"{c}\"")).collect();
    let query = format!(
        "categories={}&actionTypes={}",
        escape_data(&format!("[{}]", wanted.join(","))),
        escape_data("[\"skip\"]")
    );
    let json = match http().get(&format!("{SERVER}/api/skipSegments/{prefix}?{query}")).call() {
        Ok(response) => response.into_string()?,
        Err(ureq::Error::Status(404, _)) => return Ok(Vec::new()),
        Err(ureq::Error::Status(code, response)) => {
            bail!("Response status code does not indicate success: {code} ({}).", response.status_text())
        }
        Err(e) => return Err(e.into()),
    };
    Ok(parse(video_id, &json)?)
}

pub(crate) fn parse(video_id: &str, json: &str) -> Result<Vec<SponsorSegment>, serde_json::Error> {
    let root: Value = serde_json::from_str(json)?;
    let Some(videos) = root.as_array() else {
        return Ok(Vec::new());
    };
    let mut segments = Vec::new();
    for video in videos {
        if video.get("videoID").and_then(Value::as_str) != Some(video_id) {
            continue;
        }
        let Some(list) = video.get("segments").and_then(Value::as_array) else {
            continue;
        };
        for segment in list {
            let Some(range) = segment.get("segment").and_then(Value::as_array).filter(|r| r.len() == 2) else {
                continue;
            };
            let (Some(start), Some(end)) = (range[0].as_f64(), range[1].as_f64()) else {
                continue;
            };
            if end - start < 0.5 {
                continue;
            }
            let category = segment.get("category").and_then(Value::as_str).unwrap_or_default().to_owned();
            let id = match segment.get("UUID") {
                Some(uuid) => uuid.as_str().unwrap_or_default().to_owned(),
                None => start.to_string(),
            };
            segments.push(SponsorSegment { id, category, start, end });
        }
    }
    segments.sort_by(|a, b| a.start.total_cmp(&b.start));
    Ok(segments)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn picks_the_video_out_of_the_answer() {
        let json = r#"[
            {"videoID":"other","segments":[{"segment":[1,9],"category":"sponsor","UUID":"o"}]},
            {"videoID":"mine","segments":[
                {"segment":[30,40],"category":"outro","UUID":"b"},
                {"segment":[5,5.2],"category":"sponsor","UUID":"short"},
                {"segment":[12.5,20],"category":"sponsor"}]}]"#;
        let found = parse("mine", json).unwrap();
        assert_eq!(found.len(), 2);
        assert_eq!(found[0], SponsorSegment { id: "12.5".into(), category: "sponsor".into(), start: 12.5, end: 20.0 });
        assert_eq!(found[1].id, "b");
        assert!(parse("mine", "{}").unwrap().is_empty());
    }
}
