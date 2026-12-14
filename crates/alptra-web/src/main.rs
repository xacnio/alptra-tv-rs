//! Out-of-process browser window for Linux and macOS, so the system web view (WebKitGTK, WKWebView) gets its own
//! event loop. Protocol is JSON lines. stdin: {"say":..}, {"close":true}, {"cookies":[sites]}.
//! stdout: {"ready":true}, {"navigated":{"url":..,"ok":..}}, {"cookies":[..]}, {"failed":..}, {"closed":true}.
//! Exits when the window or stdin closes.

#[cfg(windows)]
fn main() {
    eprintln!("alptra-web: on Windows the app's browser runs inside the app");
    std::process::exit(2);
}

#[cfg(not(windows))]
fn main() {
    imp::run();
}

#[cfg(not(windows))]
mod imp {
    use std::io::{BufRead, Write};
    use std::path::PathBuf;

    use serde_json::{json, Value};
    use tao::dpi::LogicalSize;
    use tao::event::{Event, WindowEvent};
    use tao::event_loop::{ControlFlow, EventLoopBuilder};
    use tao::window::{Theme, WindowBuilder};
    use wry::{NewWindowResponse, PageLoadEvent, WebContext, WebViewBuilder};

    #[derive(Debug)]
    enum Command {
        Say(String),
        Close,
        Cookies(Vec<String>),
        Open(String),
    }

    #[derive(Default)]
    struct Args {
        title: String,
        said: String,
        width: f64,
        height: f64,
        dark: bool,
        profile: Option<PathBuf>,
        url: String,
        fresh: bool,
    }

    fn read_args() -> Args {
        let mut args = Args { width: 560., height: 600., ..Default::default() };
        let mut all = std::env::args_os().skip(1);
        while let Some(name) = all.next() {
            let name = name.to_string_lossy().into_owned();
            match name.as_str() {
                "--dark" => args.dark = true,
                "--fresh" => args.fresh = true,
                "--profile" => args.profile = all.next().map(PathBuf::from),
                _ => {
                    let value = all.next().map(|v| v.to_string_lossy().into_owned()).unwrap_or_default();
                    match name.as_str() {
                        "--title" => args.title = value,
                        "--said" => args.said = value,
                        "--width" => args.width = value.parse().unwrap_or(args.width),
                        "--height" => args.height = value.parse().unwrap_or(args.height),
                        "--url" => args.url = value,
                        _ => {}
                    }
                }
            }
        }
        args
    }

    fn tell(value: Value) {
        let mut out = std::io::stdout().lock();
        let _ = writeln!(out, "{value}");
        let _ = out.flush();
    }

    fn fail(why: String) -> ! {
        tell(json!({ "failed": why }));
        std::process::exit(1);
    }

    /// Cookie in the app's yt-dlp format. The web view drops the leading dot, so every cookie except `__Host-`
    /// ones is treated as domain-wide (at worst it is also sent to subdomains).
    fn cookie_json(cookie: &wry::cookie::Cookie<'static>) -> Value {
        let domain = cookie.domain().unwrap_or_default();
        let domain = if domain.is_empty() || domain.starts_with('.') || cookie.name().starts_with("__Host-") {
            domain.to_owned()
        } else {
            format!(".{domain}")
        };
        let expires = cookie.expires_datetime().map(|at| at.unix_timestamp());
        json!({
            "name": cookie.name(),
            "value": cookie.value(),
            "domain": domain,
            "path": cookie.path().unwrap_or("/"),
            "expires": expires.unwrap_or(0),
            "http_only": cookie.http_only().unwrap_or(false),
            "secure": cookie.secure().unwrap_or(false),
            "session": expires.is_none(),
        })
    }

    pub fn run() {
        let args = read_args();
        if !args.url.starts_with("https://") {
            fail("only an https page is opened".into());
        }
        #[allow(unused_mut)]
        let mut event_loop = EventLoopBuilder::<Command>::with_user_event().build();
        // No separate Dock icon.
        #[cfg(target_os = "macos")]
        {
            use tao::platform::macos::{ActivationPolicy, EventLoopExtMacOS};
            event_loop.set_activation_policy(ActivationPolicy::Accessory);
        }

        // Linux shows the message in a label above the page; macOS puts it in the title.
        let line_height = if cfg!(target_os = "linux") { 44. } else { 0. };
        let title = if cfg!(target_os = "linux") || args.said.is_empty() {
            args.title.clone()
        } else {
            format!("{} — {}", args.title, args.said)
        };
        let window = WindowBuilder::new()
            .with_title(&title)
            .with_inner_size(LogicalSize::new(args.width, args.height + line_height))
            .with_theme(Some(if args.dark { Theme::Dark } else { Theme::Light }))
            .build(&event_loop)
            .unwrap_or_else(|e| fail(format!("no window: {e}")));
        window.set_focus();

        #[cfg(target_os = "linux")]
        let line = {
            use gtk::prelude::*;
            use tao::platform::unix::WindowExtUnix;
            let vbox = window.default_vbox().unwrap_or_else(|| fail("no box in the window".into()));
            let line = gtk::Label::new(Some(&args.said));
            line.set_line_wrap(true);
            line.set_xalign(0.);
            line.set_margin_start(16);
            line.set_margin_end(16);
            line.set_margin_top(10);
            line.set_margin_bottom(10);
            vbox.pack_start(&line, false, false, 0);
            line.show();
            line
        };

        let mut context = WebContext::new(args.profile.clone());
        let opener = std::sync::Mutex::new(event_loop.create_proxy());
        let mut builder = WebViewBuilder::new_with_web_context(&mut context)
            .with_on_page_load_handler(|event, url| {
                if matches!(event, PageLoadEvent::Finished) {
                    tell(json!({ "navigated": { "url": url, "ok": true } }));
                }
            })
            // Popups open in the same window.
            .with_new_window_req_handler(move |url, _| {
                if let Ok(proxy) = opener.lock() {
                    let _ = proxy.send_event(Command::Open(url));
                }
                NewWindowResponse::Deny
            });
        if !args.fresh {
            builder = builder.with_url(&args.url);
        }
        #[cfg(target_os = "linux")]
        let webview = {
            use tao::platform::unix::WindowExtUnix;
            use wry::WebViewBuilderExtUnix;
            let vbox = window.default_vbox().unwrap_or_else(|| fail("no box in the window".into()));
            builder.build_gtk(vbox)
        };
        #[cfg(not(target_os = "linux"))]
        let webview = builder.build(&window);
        let webview = webview.unwrap_or_else(|e| fail(format!("no web view: {e}")));
        if args.fresh {
            let _ = webview.clear_all_browsing_data();
            let _ = webview.load_url(&args.url);
        }
        tell(json!({ "ready": true }));

        // Read commands from stdin; EOF closes the window.
        let proxy = event_loop.create_proxy();
        std::thread::spawn(move || {
            for line in std::io::stdin().lock().lines() {
                let Ok(line) = line else { break };
                let Ok(value) = serde_json::from_str::<Value>(&line) else { continue };
                let command = if let Some(text) = value.get("say").and_then(Value::as_str) {
                    Command::Say(text.to_owned())
                } else if value.get("close").is_some() {
                    Command::Close
                } else if let Some(sites) = value.get("cookies").and_then(Value::as_array) {
                    Command::Cookies(sites.iter().filter_map(|site| site.as_str().map(str::to_owned)).collect())
                } else {
                    continue;
                };
                if proxy.send_event(command).is_err() {
                    return;
                }
            }
            let _ = proxy.send_event(Command::Close);
        });

        let mut closed = false;
        event_loop.run(move |event, _, control_flow| {
            *control_flow = ControlFlow::Wait;
            let _ = (&context, &window);
            match event {
                Event::WindowEvent { event: WindowEvent::CloseRequested, .. } | Event::UserEvent(Command::Close) => {
                    if !closed {
                        closed = true;
                        tell(json!({ "closed": true }));
                    }
                    *control_flow = ControlFlow::Exit;
                }
                Event::UserEvent(Command::Say(text)) => {
                    #[cfg(target_os = "linux")]
                    {
                        use gtk::prelude::LabelExt;
                        line.set_text(&text);
                    }
                    #[cfg(not(target_os = "linux"))]
                    window.set_title(&format!("{} — {text}", args.title));
                }
                Event::UserEvent(Command::Open(url)) => {
                    if url.starts_with("https://") {
                        let _ = webview.load_url(&url);
                    }
                }
                Event::UserEvent(Command::Cookies(sites)) => {
                    let mut seen = std::collections::HashSet::new();
                    let mut all = Vec::new();
                    for site in sites {
                        for cookie in webview.cookies_for_url(&site).unwrap_or_default() {
                            let value = cookie_json(&cookie);
                            let key = (value["name"].to_string(), value["domain"].to_string(), value["path"].to_string());
                            if seen.insert(key) {
                                all.push(value);
                            }
                        }
                    }
                    tell(json!({ "cookies": all }));
                }
                _ => {}
            }
        });
    }
}
