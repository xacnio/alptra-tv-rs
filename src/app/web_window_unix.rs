//! The browser window on Linux and macOS: alptra-web, beside the program, shows the system's web view in a
//! process of its own; this side starts it and talks to it in JSON lines (see that program).

use std::collections::VecDeque;
use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

use anyhow::Context as _;
use futures::channel::mpsc::UnboundedSender;
use serde_json::{json, Value};

use super::{Options, WebCookie, WebEvent};

type CookieAnswer = Box<dyn FnOnce(Vec<WebCookie>) + Send>;

struct Shared {
    input: Mutex<Option<ChildStdin>>,
    /// The cookie questions asked, answered in order.
    waiting: Mutex<VecDeque<CookieAnswer>>,
    open: AtomicBool,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// An open browser window; dropping the handle leaves it open, `close` closes it.
#[derive(Clone)]
pub struct WebWindow {
    shared: Arc<Shared>,
}

fn helper() -> anyhow::Result<PathBuf> {
    let program = std::env::current_exe()?;
    Ok(program.parent().context("no program folder")?.join("alptra-web"))
}

impl WebWindow {
    pub fn open(_owner: Option<()>, options: Options, events: UnboundedSender<WebEvent>) -> anyhow::Result<Self> {
        let _ = std::fs::create_dir_all(&options.profile);
        let mut command = Command::new(helper()?);
        command
            .args(["--title", options.title, "--said", options.said])
            .args(["--width", &options.width.to_string(), "--height", &options.height.to_string()])
            .arg("--profile")
            .arg(&options.profile)
            .args(["--url", &options.url])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit());
        if options.dark {
            command.arg("--dark");
        }
        if options.fresh {
            command.arg("--fresh");
        }
        let mut child = command.spawn().context("the browser did not start")?;
        let input = child.stdin.take();
        let output = child.stdout.take().context("no output from the browser")?;
        let shared = Arc::new(Shared { input: Mutex::new(input), waiting: Mutex::default(), open: AtomicBool::new(true) });
        let reader = shared.clone();
        std::thread::Builder::new().name("web-window".into()).spawn(move || listen(child, output, reader, events))?;
        Ok(Self { shared })
    }

    pub fn is_open(&self) -> bool {
        self.shared.open.load(Ordering::SeqCst)
    }

    /// The line above the page (the title on macOS).
    pub fn say(&self, text: &str) {
        self.send(&json!({ "say": text }));
    }

    pub fn close(&self) {
        self.send(&json!({ "close": true }));
    }

    /// The cookies the profile holds for each address. The answer comes on the reader's thread.
    pub fn cookies(&self, sites: Vec<String>, done: impl FnOnce(Vec<WebCookie>) + Send + 'static) {
        lock(&self.shared.waiting).push_back(Box::new(done));
        if !self.send(&json!({ "cookies": sites })) {
            let unanswered = lock(&self.shared.waiting).pop_back();
            if let Some(answer) = unanswered {
                answer(Vec::new());
            }
        }
    }

    fn send(&self, value: &Value) -> bool {
        let mut input = lock(&self.shared.input);
        let Some(input) = input.as_mut() else { return false };
        writeln!(input, "{value}").and_then(|()| input.flush()).is_ok()
    }
}

fn cookie_of(value: &Value) -> Option<WebCookie> {
    let text = |name: &str| value.get(name).and_then(Value::as_str).map(str::to_owned);
    let flag = |name: &str| value.get(name).and_then(Value::as_bool).unwrap_or(false);
    Some(WebCookie {
        name: text("name")?,
        value: text("value").unwrap_or_default(),
        domain: text("domain")?,
        path: text("path").unwrap_or_else(|| "/".into()),
        expires: value.get("expires").and_then(Value::as_f64).unwrap_or(0.),
        http_only: flag("http_only"),
        secure: flag("secure"),
        session: flag("session"),
    })
}

fn listen(mut child: Child, output: ChildStdout, shared: Arc<Shared>, events: UnboundedSender<WebEvent>) {
    let (mut ready, mut failed) = (false, false);
    for line in BufReader::new(output).lines() {
        let Ok(line) = line else { break };
        let Ok(value) = serde_json::from_str::<Value>(&line) else { continue };
        if value.get("ready").is_some() {
            ready = true;
        } else if let Some(page) = value.get("navigated") {
            let url = page.get("url").and_then(Value::as_str).unwrap_or_default().to_owned();
            let ok = page.get("ok").and_then(Value::as_bool).unwrap_or(true);
            let _ = events.unbounded_send(WebEvent::Navigated { url, ok });
        } else if let Some(list) = value.get("cookies").and_then(Value::as_array) {
            let cookies = list.iter().filter_map(cookie_of).collect();
            let answer = lock(&shared.waiting).pop_front();
            if let Some(answer) = answer {
                answer(cookies);
            }
        } else if let Some(why) = value.get("failed").and_then(Value::as_str) {
            failed = true;
            let _ = events.unbounded_send(WebEvent::Failed(why.to_owned()));
        } else if value.get("closed").is_some() {
            break;
        }
    }
    shared.open.store(false, Ordering::SeqCst);
    *lock(&shared.input) = None;
    let unanswered: Vec<CookieAnswer> = lock(&shared.waiting).drain(..).collect();
    for answer in unanswered {
        answer(Vec::new());
    }
    let status = child.wait();
    if !ready && !failed {
        let why = status.map_or_else(|e| e.to_string(), |status| format!("the browser ended before it opened ({status})"));
        let _ = events.unbounded_send(WebEvent::Failed(why));
    }
    let _ = events.unbounded_send(WebEvent::Closed);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cookies_are_read_from_the_browser() {
        let value = json!({"name":"SID","value":"v","domain":".google.com","path":"/","expires":1900000000,
            "http_only":true,"secure":true,"session":false});
        let cookie = cookie_of(&value).unwrap();
        assert_eq!((cookie.name.as_str(), cookie.domain.as_str(), cookie.expires), ("SID", ".google.com", 1_900_000_000.));
        assert!(cookie.http_only && cookie.secure && !cookie.session);
        assert!(cookie_of(&json!({"value":"x"})).is_none());
    }
}
