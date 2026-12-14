//! Screenshot automation: a running window driven through a named pipe (--capture-pipe NAME).
//! One command per line; the reply is "ok ..." or "error ..." once the window has done it:
//!
//!   ready                      the channel lists are read
//!   play NAME | iptv NAME      a channel opened, and its picture (or sound) there
//!   step                       the next channel, without waiting for it
//!   list satellite|iptv|mixed
//!   pages                      every page, teletext and full screen closed
//!   channel-list | controls | fullscreen [off] | guide | manager | recordings | vod
//!   teletext PAGE | settings GROUP | setup [STEP] | tour [SLIDE] | whatsnew
//!   multiview on|off | tile same|NAME | focus N
//!   ambient on|off | pause | record | timeshift back|live
//!   quit                       closed, without asking anything
//!
//! --copyright-mode blurs the broadcast in them (see copyright.rs).

use std::cell::RefCell;
#[cfg(windows)]
use std::fs::File;
use std::io::{BufRead, BufReader, Write};
#[cfg(windows)]
use std::os::windows::io::FromRawHandle;
use std::rc::Rc;
use std::time::Duration;

use futures::channel::{mpsc, oneshot};
use futures::StreamExt;
use gpui::{App, AsyncApp, Context, Window};
#[cfg(windows)]
use windows::core::HSTRING;
#[cfg(windows)]
use windows::Win32::Storage::FileSystem::PIPE_ACCESS_DUPLEX;
#[cfg(windows)]
use windows::Win32::System::Pipes::{ConnectNamedPipe, CreateNamedPipeW, PIPE_READMODE_BYTE, PIPE_TYPE_BYTE, PIPE_WAIT};

use super::rows::{ListSource, Row};
use super::{shell, AlptraApp};

type Request = (String, oneshot::Sender<String>);

/// Opens the pipe when the program was started with --capture-pipe.
pub(super) fn start(cx: &mut App) {
    let Some(name) = crate::args::get().value("--capture-pipe").map(str::to_owned) else { return };
    let (requests, mut incoming) = mpsc::unbounded::<Request>();
    std::thread::spawn(move || {
        if let Err(e) = serve(&name, requests) {
            log::warn!("capture pipe {name}: {e:#}");
        }
    });
    cx.spawn(async move |cx| {
        while let Some((line, reply)) = incoming.next().await {
            log::info!("capture: {line}");
            let answer = run(&line, cx).await;
            let _ = reply.send(answer);
        }
    })
    .detach();
}

/// A Unix socket in the runtime folder stands for the pipe: `$XDG_RUNTIME_DIR/NAME`.
#[cfg(unix)]
fn serve(name: &str, requests: mpsc::UnboundedSender<Request>) -> anyhow::Result<()> {
    let path = alptra_engine::os::runtime_dir().join(name);
    let _ = std::fs::remove_file(&path);
    let listener = std::os::unix::net::UnixListener::bind(&path)?;
    let (stream, _) = listener.accept()?;
    log::info!("capture pipe {name}: connected");
    let writer = stream.try_clone()?;
    answer_lines(BufReader::new(stream), writer, requests)
}

#[cfg(windows)]
fn serve(name: &str, requests: mpsc::UnboundedSender<Request>) -> anyhow::Result<()> {
    let path = HSTRING::from(format!(r"\\.\pipe\{name}"));
    let handle = unsafe {
        CreateNamedPipeW(&path, PIPE_ACCESS_DUPLEX, PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT, 1, 4096, 4096, 0, None)
    };
    if handle.is_invalid() {
        anyhow::bail!("the pipe could not be made");
    }
    // A client that came before the wait is already connected; that answer is not a failure.
    let _ = unsafe { ConnectNamedPipe(handle, None) };
    log::info!("capture pipe {name}: connected");
    let pipe = unsafe { File::from_raw_handle(handle.0 as _) };
    let writer = pipe.try_clone()?;
    answer_lines(BufReader::new(pipe), writer, requests)
}

/// Each command line handed to the window, and its answer written back.
fn answer_lines(reader: impl BufRead, mut writer: impl Write, requests: mpsc::UnboundedSender<Request>) -> anyhow::Result<()> {
    for line in reader.lines() {
        let line = line?.trim().to_owned();
        if line.is_empty() {
            continue;
        }
        let (reply, answer) = oneshot::channel();
        let quit = line == "quit";
        let text = if requests.unbounded_send((line, reply)).is_ok() {
            futures::executor::block_on(answer).unwrap_or_else(|_| "error the window is gone".into())
        } else {
            "error the window is gone".into()
        };
        writeln!(writer, "{text}")?;
        writer.flush()?;
        if quit {
            break;
        }
    }
    Ok(())
}

/// Work on the application, outside any update.
fn with_app<T: 'static>(cx: &mut AsyncApp, work: impl FnOnce(&mut AlptraApp, &mut Context<AlptraApp>) -> T) -> Option<T> {
    cx.update(|cx| shell::app().map(|app| app.update(cx, work))).ok().flatten()
}

/// Work on the application with its window.
fn with_window<T: 'static>(
    cx: &mut AsyncApp,
    work: impl FnOnce(&mut AlptraApp, &mut Window, &mut Context<AlptraApp>) -> T + 'static,
) -> Option<T> {
    let out = Rc::new(RefCell::new(None));
    let slot = out.clone();
    cx.update(|cx| shell::with_window(cx, move |app, window, cx| *slot.borrow_mut() = Some(work(app, window, cx)))).ok()?;
    out.take()
}

async fn sleep(cx: &mut AsyncApp, ms: u64) {
    cx.background_executor().timer(Duration::from_millis(ms)).await;
}

/// Polls `test` every tenth of a second for up to `tenths`; true once it held.
async fn wait_for(cx: &mut AsyncApp, tenths: u32, test: impl Fn(&AlptraApp) -> bool) -> bool {
    for _ in 0..tenths {
        if with_app(cx, |app, _| test(app)) == Some(true) {
            return true;
        }
        sleep(cx, 100).await;
    }
    false
}

/// The list on screen read, and showing `source`.
async fn list_shown(cx: &mut AsyncApp, source: ListSource) -> bool {
    with_app(cx, |app, cx| app.set_source(source, cx));
    wait_for(cx, 300, move |app| app.tv.loaded && app.tv.source == source && !app.tv.visible.is_empty()).await
}

fn find_row(app: &AlptraApp, name: &str) -> Option<Row> {
    let rows = app.tv.visible.iter();
    rows.clone()
        .find(|row| row.name.eq_ignore_ascii_case(name))
        .or_else(|| rows.clone().find(|row| row.name.to_lowercase().contains(&name.to_lowercase())))
        .cloned()
}

/// Whether a picture is on screen. A stream reports its size before its first frame, so the channel being open
/// is not enough; radio waits for sound, copyright mode for the blurred copy.
fn picture_drawn(app: &AlptraApp) -> bool {
    if app.tv.opening {
        return false;
    }
    let radio = app.tv.current.as_ref().is_some_and(|row| row.is_radio());
    if radio {
        return app.tv.picture_ready;
    }
    let surface = app.tv.player.as_ref().and_then(|p| p.player.surface());
    app.tv.picture_ready && surface.is_some_and(|info| !super::copyright::on() || app.copyright_has(info.id))
}

async fn open_named(cx: &mut AsyncApp, source: ListSource, name: &str) -> String {
    if !list_shown(cx, source).await {
        return "error the list was not read".into();
    }
    let name = name.to_owned();
    let Some(row) = with_app(cx, move |app, _| find_row(app, &name)).flatten() else {
        return "error no such channel".into();
    };
    let label = row.name.clone();
    with_app(cx, move |app, cx| app.open_channel(row, "capture", cx));
    if wait_for(cx, 300, picture_drawn).await {
        // A moment more, so the picture is the broadcast rather than its first frame easing in.
        sleep(cx, 700).await;
        format!("ok {label}")
    } else {
        "error the channel did not draw a picture".into()
    }
}

async fn run(line: &str, cx: &mut AsyncApp) -> String {
    let (verb, argument) = match line.split_once(' ') {
        Some((verb, argument)) => (verb, argument.trim()),
        None => (line, ""),
    };
    let done = |result: Option<()>| if result.is_some() { "ok".to_owned() } else { "error the window is gone".to_owned() };
    match verb {
        "ready" => {
            if wait_for(cx, 300, |app| app.tv.loaded && !app.tv.visible.is_empty()).await {
                "ok".into()
            } else {
                "error no channels".into()
            }
        }
        "play" => open_named(cx, ListSource::Satellite, argument).await,
        "iptv" => open_named(cx, ListSource::Iptv, argument).await,
        "step" => done(with_app(cx, |app, cx| app.step_channel(1, cx))),
        "list" => {
            let source = match argument {
                "iptv" => ListSource::Iptv,
                "mixed" => ListSource::Mixed,
                _ => ListSource::Satellite,
            };
            if list_shown(cx, source).await { "ok".into() } else { "error the list was not read".into() }
        }
        "pages" => {
            let closed = with_window(cx, |app, window, cx| app.close_every_page(window, cx));
            sleep(cx, 300).await;
            done(closed)
        }
        "channel-list" => done(with_app(cx, |app, cx| {
            if !app.tv.sidebar_visible && !app.tv.was_fullscreen {
                app.toggle_sidebar(cx);
            }
        })),
        "controls" => done(with_app(cx, |app, cx| {
            app.show_controls(Some(Duration::from_secs(300)), cx);
            app.show_banner(cx);
        })),
        "fullscreen" => {
            let want = argument != "off";
            let result = with_window(cx, move |app, window, cx| {
                if window.is_fullscreen() != want {
                    app.toggle_fullscreen(window, cx);
                }
            });
            sleep(cx, 800).await;
            done(result)
        }
        "guide" => done(with_app(cx, |app, cx| app.set_guide_visible(true, cx))),
        "manager" => done(with_window(cx, |app, window, cx| {
            if app.manager.is_none() {
                app.open_manager(window, cx);
            }
        })),
        "recordings" => done(with_app(cx, |app, cx| app.set_recordings_page_visible(true, cx))),
        "vod" => done(with_app(cx, |app, cx| app.vod_set_page_visible(true, false, cx))),
        "teletext" => {
            let page = argument.parse::<i32>().ok().filter(|page| *page >= 100);
            done(with_app(cx, move |app, cx| {
                if !app.teletext.open {
                    app.toggle_teletext(cx);
                }
                if let Some(page) = page {
                    app.show_teletext_page(page, cx);
                }
            }))
        }
        "settings" => {
            let group = super::settings::group_named(argument);
            if !argument.is_empty() && group.is_none() {
                return format!("error no settings page {argument}");
            }
            done(with_app(cx, move |app, cx| app.open_settings_at(group, cx)))
        }
        "setup" => {
            let step = argument.to_owned();
            let shown = with_app(cx, move |app, cx| {
                if app.setup.is_none() {
                    app.open_setup(true, cx);
                }
                step.is_empty() || app.setup_show_step(&step, cx)
            });
            if shown == Some(false) {
                return format!("error no setup step {argument}");
            }
            sleep(cx, 500).await;
            if with_app(cx, |app, _| app.setup.is_some()) == Some(true) {
                "ok".into()
            } else {
                "error setup did not open".into()
            }
        }
        "tour" => {
            let start = (!argument.is_empty()).then(|| argument.to_owned());
            done(with_app(cx, move |app, cx| app.show_tour(Vec::new(), None, start.as_deref(), cx)))
        }
        "whatsnew" => done(with_app(cx, |app, cx| app.show_release_article(cx))),
        "multiview" => {
            let on = argument != "off";
            with_app(cx, move |app, cx| app.set_multiview(on, cx));
            if wait_for(cx, 50, move |app| app.multiview.on == on).await {
                "ok".into()
            } else {
                "error the tiles would not open".into()
            }
        }
        "tile" => tile(cx, argument).await,
        "focus" => {
            let index = argument.parse::<usize>().unwrap_or(0);
            done(with_app(cx, move |app, cx| app.focus_tile(index, cx)))
        }
        "ambient" => {
            let on = argument != "off";
            done(with_app(cx, move |app, cx| app.set_ambient_on(on, cx)))
        }
        "pause" => done(with_app(cx, |app, cx| app.toggle_pause(cx))),
        "record" => done(with_app(cx, |app, cx| app.toggle_recording(cx))),
        "timeshift" => match argument {
            "back" => {
                with_app(cx, |app, cx| app.step_timeshift_ten(true, cx));
                sleep(cx, 400).await;
                if wait_for(cx, 250, picture_drawn).await {
                    sleep(cx, 700).await;
                    "ok".into()
                } else {
                    "error the picture did not come back".into()
                }
            }
            "live" => done(with_app(cx, |app, cx| app.timeshift_go_live(cx))),
            _ => "error timeshift back or live".into(),
        },
        "quit" => done(with_app(cx, |app, cx| {
            app.quit_requested = true;
            cx.defer(shell::quit);
        })),
        _ => format!("error unknown command {verb}"),
    }
}

/// A channel into the next free tile, waited for until it has drawn.
async fn tile(cx: &mut AsyncApp, argument: &str) -> String {
    if with_app(cx, |app, _| app.multiview.on) != Some(true) {
        return "error the tiles are not open".into();
    }
    let (source, wanted) = match argument.strip_prefix("iptv ") {
        Some(name) => (Some(ListSource::Iptv), name.trim().to_owned()),
        None => (None, argument.to_owned()),
    };
    if let Some(source) = source {
        if !list_shown(cx, source).await {
            return "error the list was not read".into();
        }
    }
    let row = with_app(cx, move |app, _| {
        let taken = |row: &Row| app.multiview.tiles.iter().any(|t| t.row.as_ref().is_some_and(|r| r.key == row.key));
        if wanted == "same" {
            // The next satellite channel the tiles can have: one tuner locks one carrier.
            app.tv.visible.iter().find(|row| row.satellite.is_some() && app.multiview.accepts(row) && !taken(row)).cloned()
        } else {
            find_row(app, &wanted)
        }
    })
    .flatten();
    let Some(row) = row else { return "error no channel for a tile".into() };
    let (key, label) = (row.key.clone(), row.name.clone());
    with_app(cx, move |app, cx| app.place_in_multiview(row, cx));
    let drawn = wait_for(cx, 300, move |app| {
        app.multiview.tiles.iter().any(|tile| {
            let surface = tile.player.as_ref().and_then(|p| p.player.surface());
            tile.row.as_ref().is_some_and(|r| r.key == key)
                && tile.picture
                && surface.is_some_and(|info| !super::copyright::on() || app.copyright_has(info.id))
        })
    })
    .await;
    if drawn {
        sleep(cx, 700).await;
        format!("ok {label}")
    } else {
        let state = with_app(cx, |app, _| {
            app.multiview
                .tiles
                .iter()
                .map(|tile| {
                    let surface = tile.player.as_ref().and_then(|p| p.player.surface());
                    format!(
                        "[{} player={} picture={} surface={} blurred={}]",
                        tile.label,
                        tile.player.is_some(),
                        tile.picture,
                        surface.is_some(),
                        surface.is_some_and(|info| app.copyright_has(info.id))
                    )
                })
                .collect::<Vec<_>>()
                .join(" ")
        })
        .unwrap_or_default();
        format!("error {label} did not draw a picture {state}")
    }
}

impl AlptraApp {
    /// Every page, the teletext, the tiles and full screen closed: the window as it opens.
    fn close_every_page(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.settings_open() {
            self.close_settings(cx);
        }
        self.close_tour(cx);
        if self.setup.is_some() {
            self.close_setup(cx);
        }
        if self.teletext.open {
            self.close_teletext(cx);
        }
        if self.multiview.on {
            self.set_multiview(false, cx);
        }
        self.set_guide_visible(false, cx);
        self.close_manager(cx);
        self.set_recordings_page_visible(false, cx);
        self.vod_set_page_visible(false, false, cx);
        if self.shape.pip {
            self.set_pip(false, window, cx);
        }
        if window.is_fullscreen() {
            self.toggle_fullscreen(window, cx);
        }
        cx.notify();
    }
}
