//! Best-effort translation through Google's public, keyless endpoint. Not an official API: it may answer 429,
//! more often to requests without a browser's usual headers, hence the ones sent here.

use std::fmt;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use anyhow::{anyhow, Result};
use serde_json::Value;

use super::youtube::escape_data;
use super::yt_dlp::{sleep_unless, Cancelled};

/// The endpoint throttled this request: worth trying again shortly, not a real failure.
#[derive(Debug)]
pub struct TranslateThrottled;

impl fmt::Display for TranslateThrottled {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("translate endpoint answered 429 TooManyRequests")
    }
}

impl std::error::Error for TranslateThrottled {}

// A burst of retries chasing the same 429 looks more automated, not less: one spaced-out retry.
const RETRY_DELAYS: [Duration; 1] = [Duration::from_secs(4)];

// What a real Chrome tab sends this endpoint.
const BROWSER_USER_AGENT: &str =
    "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/128.0.0.0 Safari/537.36";

/// Fails on anything that is not a translation: a caller that only logged "no result" could not tell a
/// blocked request from an empty one.
pub fn translate(http: &ureq::Agent, text: &str, target_language: &str, cancel: &AtomicBool) -> Result<String> {
    if text.trim().is_empty() {
        return Ok(String::new());
    }
    let mut attempt = 0;
    loop {
        match request(http, text, target_language) {
            Err(e) if e.is::<TranslateThrottled>() && attempt < RETRY_DELAYS.len() => {
                if !sleep_unless(RETRY_DELAYS[attempt], &[cancel]) {
                    return Err(Cancelled.into());
                }
                attempt += 1;
            }
            result => return result,
        }
    }
}

fn request(http: &ureq::Agent, text: &str, target_language: &str) -> Result<String> {
    // sl=auto: a guide's synopsis is in whatever language the broadcaster sent it in.
    let url = format!(
        "https://translate.googleapis.com/translate_a/single?client=gtx&sl=auto&tl={}&dt=t&q={}",
        escape_data(target_language),
        escape_data(text)
    );
    let response = http
        .get(&url)
        .set("User-Agent", BROWSER_USER_AGENT)
        .set("Accept", "*/*")
        .set("Accept-Language", &format!("{target_language},en;q=0.9"))
        .set("Referer", "https://translate.google.com/")
        .call();
    let body = match response {
        Ok(response) => response.into_string()?,
        Err(ureq::Error::Status(429, _)) => return Err(TranslateThrottled.into()),
        Err(ureq::Error::Status(code, _)) => {
            return Err(anyhow!("translate endpoint answered {code} {}", status_name(code)));
        }
        Err(e) => return Err(e.into()),
    };
    parse(&body)
}

pub(crate) fn parse(json: &str) -> Result<String> {
    let root: Value = serde_json::from_str(json)?;
    let segments = match root.as_array() {
        Some(items) if !items.is_empty() => &items[0],
        _ => return Err(anyhow!("translate response was not the expected array shape")),
    };
    let segments = segments.as_array().ok_or_else(|| anyhow!("translate response had no segment list"))?;
    let result: String = segments
        .iter()
        .filter_map(|segment| segment.as_array()?.first()?.as_str())
        .collect();
    if result.is_empty() {
        return Err(anyhow!("translate response had no text in its segments"));
    }
    Ok(result)
}

/// The status names .NET gives the codes this endpoint answers with.
fn status_name(code: u16) -> String {
    match code {
        400 => "BadRequest",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "NotFound",
        408 => "RequestTimeout",
        500 => "InternalServerError",
        502 => "BadGateway",
        503 => "ServiceUnavailable",
        504 => "GatewayTimeout",
        _ => return code.to_string(),
    }
    .to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn joins_the_segments() {
        assert_eq!(parse(r#"[[["Hallo ","Hello "],["Welt","World"]],null,"en"]"#).unwrap(), "Hallo Welt");
        assert!(parse(r#"[[]]"#).is_err());
        assert!(parse(r#"{}"#).is_err());
    }
}
