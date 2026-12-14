//! Metadata that iptv-org keeps beside, rather than inside, its M3U playlists.

use std::collections::HashMap;
use std::fs;
use std::path::Path;
use std::sync::atomic::AtomicBool;
use std::time::{Duration, SystemTime};

use serde_json::Value;

use super::models::PlaylistEntry;
use super::refresher::{check, get, read_body};

const FEEDS_URL: &str = "https://iptv-org.github.io/api/feeds.json";
const CACHE_AGE: Duration = Duration::from_secs(20 * 60 * 60);

/// Adds the feed languages to the entries of an iptv-org playlist. Any other playlist, or a failure to
/// read the feeds, leaves the entries as they are; only a cancellation is an error.
pub fn add_languages(
    address: &str,
    entries: Vec<PlaylistEntry>,
    cache_directory: &Path,
    http: &ureq::Agent,
    cancel: &AtomicBool,
) -> anyhow::Result<Vec<PlaylistEntry>> {
    let ours = url::Url::parse(address).is_ok_and(|uri| {
        uri.host_str().is_some_and(|host| host.eq_ignore_ascii_case("iptv-org.github.io"))
            && uri.path().get(..6).is_some_and(|head| head.eq_ignore_ascii_case("/iptv/"))
    });
    if !ours {
        return Ok(entries);
    }

    let languages = match read_feeds(cache_directory, http, cancel).and_then(|json| read_languages(&json)) {
        Ok(languages) => languages,
        Err(_) => {
            // The playlist itself remains useful offline; the store keeps the languages it had.
            check(cancel)?;
            return Ok(entries);
        }
    };
    Ok(entries
        .into_iter()
        .map(|entry| match languages.get(&entry.tvg_id.to_lowercase()) {
            Some(codes) if entry.language_codes.is_empty() => PlaylistEntry { language_codes: codes.clone(), ..entry },
            _ => entry,
        })
        .collect())
}

fn read_feeds(cache_directory: &Path, http: &ureq::Agent, cancel: &AtomicBool) -> anyhow::Result<String> {
    fs::create_dir_all(cache_directory)?;
    let cache = cache_directory.join("iptv-org-feeds.json");
    let fresh = fs::metadata(&cache)
        .and_then(|meta| meta.modified())
        .is_ok_and(|modified| SystemTime::now().duration_since(modified).unwrap_or_default() < CACHE_AGE);
    if cache.is_file() && fresh {
        return Ok(fs::read_to_string(&cache)?);
    }

    let downloaded = (|| -> anyhow::Result<String> {
        let response = get(http, FEEDS_URL)?;
        let json = String::from_utf8(read_body(response.into_reader(), cancel)?)?;
        let temporary = cache.with_extension("json.new");
        fs::write(&temporary, &json)?;
        fs::rename(&temporary, &cache)?;
        Ok(json)
    })();
    match downloaded {
        Ok(json) => Ok(json),
        Err(error) => {
            check(cancel)?;
            if cache.is_file() {
                Ok(fs::read_to_string(&cache)?)
            } else {
                Err(error)
            }
        }
    }
}

/// Feed languages by "channel@feed" (and "channel" for a feed without an id), lower case.
fn read_languages(json: &str) -> anyhow::Result<HashMap<String, String>> {
    let document: Value = serde_json::from_str(json)?;
    let feeds = document.as_array().ok_or_else(|| anyhow::anyhow!("The feeds are not a list."))?;
    let string = |feed: &Value, name: &str| -> anyhow::Result<String> {
        match feed.get(name) {
            Some(Value::String(text)) => Ok(text.clone()),
            Some(Value::Null) => Ok(String::new()),
            _ => anyhow::bail!("A feed has no {name}."),
        }
    };

    let mut result = HashMap::new();
    for feed in feeds {
        let channel = string(feed, "channel")?;
        let id = string(feed, "id")?;
        if channel.is_empty() {
            continue;
        }
        let languages =
            feed.get("languages").and_then(Value::as_array).ok_or_else(|| anyhow::anyhow!("No languages."))?;
        let mut codes: Vec<String> = Vec::new();
        for language in languages {
            let code = match language {
                Value::String(code) => code.clone(),
                Value::Null => continue,
                _ => anyhow::bail!("A language is not text."),
            };
            if !code.trim().is_empty() && !codes.iter().any(|c| c.eq_ignore_ascii_case(&code)) {
                codes.push(code);
            }
        }
        if !codes.is_empty() {
            let key = if id.is_empty() { channel } else { format!("{channel}@{id}") };
            result.entry(key.to_lowercase()).or_insert_with(|| codes.join(";"));
        }
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn languages_by_feed() {
        let languages = read_languages(
            r#"[{"channel":"100NEWS.ua","id":"SD","languages":["rus","ukr","RUS"]},
                {"channel":"","id":"x","languages":["eng"]},
                {"channel":"Solo.tr","id":"","languages":[]},
                {"channel":"Two.tr","id":"HD","languages":["tur"]},
                {"channel":"Two.tr","id":"HD","languages":["eng"]}]"#,
        )
        .unwrap();
        assert_eq!(languages.get("100news.ua@sd").map(String::as_str), Some("rus;ukr"));
        assert_eq!(languages.get("two.tr@hd").map(String::as_str), Some("tur"));
        assert_eq!(languages.len(), 2);
        assert!(read_languages(r#"[{"id":"x"}]"#).is_err());
    }

    #[test]
    fn other_playlists_untouched() {
        let entries = vec![PlaylistEntry { tvg_id: "a".into(), ..Default::default() }];
        let folder = tempfile::tempdir().unwrap();
        let agent = ureq::AgentBuilder::new().build();
        let kept = add_languages(
            "https://example.com/iptv/x.m3u",
            entries.clone(),
            folder.path(),
            &agent,
            &AtomicBool::new(false),
        );
        assert_eq!(kept.unwrap(), entries);
    }

    #[test]
    fn cached_feeds_used() {
        let folder = tempfile::tempdir().unwrap();
        fs::write(folder.path().join("iptv-org-feeds.json"), r#"[{"channel":"A.tr","id":"SD","languages":["tur"]}]"#)
            .unwrap();
        let entries = vec![
            PlaylistEntry { tvg_id: "a.tr@sd".into(), ..Default::default() },
            PlaylistEntry { tvg_id: "A.tr@SD".into(), language_codes: "eng".into(), ..Default::default() },
        ];
        let agent = ureq::AgentBuilder::new().build();
        let read = add_languages(
            "https://iptv-org.github.io/iptv/countries/tr.m3u",
            entries,
            folder.path(),
            &agent,
            &AtomicBool::new(false),
        )
        .unwrap();
        assert_eq!(read[0].language_codes, "tur");
        assert_eq!(read[1].language_codes, "eng");
    }
}
