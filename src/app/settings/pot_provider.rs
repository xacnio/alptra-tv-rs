//! PO token provider on the YouTube page: status, installation and disabling.

use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex, Once};

use alptra_engine::iptv::pot_provider::{self as provider, PotProviderState};
use alptra_engine::iptv::store::IptvStore;
use alptra_engine::iptv::yt_dlp::LogFn;
use futures::channel::mpsc::UnboundedSender;
use futures::StreamExt;
use gpui::{div, prelude::*, px, Context};

use super::iptv::iptv_text;
use super::widgets;
use super::{SettingsView, YOUTUBE_GROUP};
use crate::i18n::{f, t};
use crate::theme::Palette;

/// Receiver of provider state changes: the page currently listening.
static LISTENER: Mutex<Option<UnboundedSender<()>>> = Mutex::new(None);
static REGISTERED: Once = Once::new();

#[derive(Default)]
pub(super) struct PotView {
    read: bool,
    state: Option<PotProviderState>,
    installed: bool,
    enabled: bool,
    error: Option<String>,
}

struct PotRead {
    state: PotProviderState,
    installed: bool,
    enabled: bool,
    error: Option<String>,
}

fn read() -> PotRead {
    let enabled = IptvStore::open(None)
        .and_then(|store| store.get_int(provider::ENABLED_SETTING_KEY, 1))
        .map_or_else(|_| provider::enabled(), |on| on != 0);
    PotRead { state: provider::state(), installed: provider::is_installed(), enabled, error: provider::last_error() }
}

fn log_fn() -> LogFn {
    Arc::new(|line: &str| log::info!("{line}"))
}

impl SettingsView {
    /// The page redraws whenever the provider state changes.
    pub(super) fn watch_pot(&mut self, cx: &mut Context<Self>) {
        REGISTERED.call_once(|| {
            provider::on_state_changed(|| {
                if let Some(sink) = LISTENER.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
                    let _ = sink.unbounded_send(());
                }
            });
        });
        let (sink, mut heard) = futures::channel::mpsc::unbounded();
        // The previously listening page stops: its sender is dropped.
        *LISTENER.lock().unwrap_or_else(|e| e.into_inner()) = Some(sink);
        cx.spawn(async move |this, cx| {
            while heard.next().await.is_some() {
                let alive = this.update(cx, |view, cx| {
                    if view.group() == YOUTUBE_GROUP {
                        view.read_pot(cx);
                    }
                });
                if alive.is_err() {
                    break;
                }
            }
        })
        .detach();
    }

    pub(super) fn read_pot(&mut self, cx: &mut Context<Self>) {
        self.work(cx, read, |view, read, cx| {
            let pot = &mut view.youtube.pot;
            pot.read = true;
            pot.state = Some(read.state);
            pot.installed = read.installed;
            pot.enabled = read.enabled;
            pot.error = read.error;
            cx.notify();
        });
    }

    fn install_pot(&mut self, cx: &mut Context<Self>) {
        self.work(
            cx,
            || provider::install(Some(&log_fn()), &AtomicBool::new(false)).unwrap_or(false),
            |view, installed, cx| {
                log::info!("pot provider install finished: {installed}");
                view.read_pot(cx);
            },
        );
    }

    fn start_pot(&mut self, cx: &mut Context<Self>) {
        self.work(
            cx,
            || provider::start(Some(&log_fn()), &AtomicBool::new(false)).unwrap_or(false),
            |view, started, cx| {
                log::info!("pot provider start finished: {started}");
                view.read_pot(cx);
            },
        );
    }

    pub(super) fn render_pot_provider(&mut self, out: &mut widgets::Cards, palette: &Palette, cx: &mut Context<Self>) {
        out.heading(t("PO token"));
        out.push(
            widgets::note(
                t("YouTube's own player proves with a token that it is one, and YouTube refuses streams (403) to yt-dlp without it, most of all when signed in. The BgUtils POT Provider makes these tokens on this computer; it needs Node.js, and is downloaded from GitHub and built when installed (about 200 MB)."),
                palette,
            )
            .into_any_element(),
        );
        let pot = &self.youtube.pot;
        let Some(state) = pot.state.filter(|_| pot.read) else { return };
        let (installed, enabled) = (pot.installed, pot.enabled);
        let saying = match state {
            PotProviderState::NoNode => t("Node.js was not found. Install it from nodejs.org, then open this page again.").to_owned(),
            PotProviderState::NotInstalled => t("Not installed.").to_owned(),
            PotProviderState::Installing => t("Installing... This takes a minute or two.").to_owned(),
            PotProviderState::Starting => t("Starting...").to_owned(),
            PotProviderState::Running => f("Running, version {0}.", &[&provider::VERSION]),
            PotProviderState::Failed => f("It did not work: {0}", &[&iptv_text(pot.error.as_deref().unwrap_or_default())]),
            PotProviderState::Stopped if enabled => t("Installed, not running.").to_owned(),
            PotProviderState::Stopped => t("Installed, turned off.").to_owned(),
        };

        let mut buttons = div().flex().items_center().gap(px(6.));
        if matches!(state, PotProviderState::Installing | PotProviderState::Starting) {
            buttons = buttons.child(widgets::progress_ring("pot-ring", palette));
        } else if state != PotProviderState::NoNode {
            buttons = buttons.child(widgets::button(
                "pot-install",
                t(if installed { "Install again" } else { "Install" }),
                true,
                palette,
                cx,
                |view, _, cx| view.install_pot(cx),
            ));
            if installed && enabled && state != PotProviderState::Running {
                buttons = buttons.child(widgets::button("pot-start", t("Start"), true, palette, cx, |view, _, cx| view.start_pot(cx)));
            }
        }
        out.row(widgets::entry(widgets::label(t("PO token provider"), saying, palette), buttons, palette).into_any_element());

        if installed {
            out.row(self.toggle_row(
                "pot-enabled",
                t("Use the PO token provider"),
                t("Runs in the background while the application is open and gives yt-dlp a token for every video."),
                enabled,
                palette,
                cx,
                |view, on, cx| {
                    view.youtube.pot.enabled = on;
                    cx.notify();
                    view.work(
                        cx,
                        move || -> anyhow::Result<()> {
                            IptvStore::open(None)?.set_int(provider::ENABLED_SETTING_KEY, i32::from(on))?;
                            provider::set_enabled(on);
                            if on {
                                let _ = provider::start(Some(&log_fn()), &AtomicBool::new(false));
                            } else {
                                provider::stop();
                            }
                            Ok(())
                        },
                        |view, saved, cx| {
                            if let Err(e) = saved {
                                log::warn!("settings: po token provider setting not saved: {e}");
                            }
                            view.read_pot(cx);
                        },
                    );
                },
            ));
        }
    }
}
