//! Receiver sharing (lending this PC's receiver to paired devices) and Network receivers (using another
//! device's), with the SAT>IP servers at the top of the latter.

use std::rc::Rc;
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use alptra_engine::share::share_client::{share_discovery, share_pairing, DiscoveredServer, ShareFailure};
use alptra_engine::share::share_networks::{network_adapters, network_classifier, AdapterInfo, AdapterKind, ShareNetworkSettings};
use alptra_engine::share::share_protocol::{self, DISCOVERY_PORT};
use alptra_engine::share::share_stores::{
    client_store_file, server_store_file, PairedClient, PairedServer, ShareClientStore, ShareCloseAction, ShareSealing,
    ShareServerStore,
};
use alptra_engine::share::share_networks::PeerNetwork;
use alptra_engine::share::share_server::{PairingPrompt, ShareServer};
use alptra_engine::share::{Cancel, Log};
use chrono::{DateTime, Local, NaiveDateTime};
use futures::StreamExt;
use gpui::{div, prelude::*, px, AnyElement, Context, FontWeight, SharedString, Window};

use super::sat_ip::SatIpState;
use super::widgets::{self, ComboItem, DialogButton, Severity};
use super::{Dialog, DialogBody, SettingsView, NETWORK_RECEIVERS_GROUP, SHARING_GROUP};

use crate::autostart::{self, StartupState};
use crate::i18n::{f, t};
use crate::theme::Palette;

const ADDRESS_INPUT: &str = "share-address";

#[derive(Default)]
pub struct SharingState {
    server: Option<ServerView>,
    servers: Option<Vec<PairedServer>>,
    adapters: Option<Vec<AdapterInfo>>,
    startup: Option<StartupState>,
    discovering: bool,
    discovered: Option<Vec<DiscoveredServer>>,
    address_error: bool,
    pairing: Option<Pairing>,
    pairings: u64,
    pub satip: SatIpState,
    /// The Add device dialog, while open.
    adding: Option<AddDevice>,
    /// Currently connected paired devices: id, what they watch, dropped frames.
    sessions: Vec<(String, Option<String>, i64)>,
    /// Bumped on each visit to the page, so only the latest one keeps reading the connections.
    visits: u64,
    /// The network receiver in use, and those connected.
    receivers_now: (Option<String>, Vec<String>),
}

/// The Add device dialog: the two-minute window, and the request awaiting an answer.
struct AddDevice {
    server: Arc<ShareServer>,
    prompt: Option<Arc<PairingPrompt>>,
    /// When the shown request appeared: a tap meant for one that just timed out must not allow the next.
    shown: Instant,
    paired: Option<String>,
}

/// The server store as last read.
#[derive(Clone)]
struct ServerView {
    sharing_on: bool,
    close_action: ShareCloseAction,
    networks: ShareNetworkSettings,
    max_viewers: i32,
    clients: Vec<PairedClient>,
}

/// Pairing dialog state while open.
struct Pairing {
    serial: u64,
    name: String,
    title: String,
    code: Option<String>,
    hint: String,
    ring: bool,
    finished: bool,
    cancel: Cancel,
}

enum PairNews {
    Fingerprint(String),
    Code(String),
    Done(Result<String, ShareFailure>),
}

/// Dialog title, the code to compare, the hint below it, and whether it is still waiting.
fn add_device_text(adding: &AddDevice) -> (String, Option<String>, String, bool) {
    if let Some(name) = &adding.paired {
        return (f("{0} is paired. It can use this receiver now.", &[name]), None, String::new(), false);
    }
    if let Some(prompt) = &adding.prompt {
        let from = if prompt.network() == PeerNetwork::Internet { t("internet").to_owned() } else { prompt.via().to_owned() };
        let title = format!(
            "{}\n{}",
            f("{0} wants to use this satellite receiver.", &[&prompt.client_name()]),
            f("From {0} ({1})", &[&prompt.address(), &from])
        );
        return (title, Some(prompt.code_text()), t("Allow only if the other device shows the same code.").to_owned(), false);
    }
    let left = adding.server.pairing_until().map(|until| (until - chrono::Utc::now()).num_seconds()).unwrap_or(0);
    if left <= 0 {
        return (t("The two minutes are over. Open Add a device again to pair another device.").to_owned(), None, String::new(), false);
    }
    let clock = format!("{}:{:02}", left / 60, left % 60);
    (
        f("On the other device, open Settings › Network receivers and choose {0}.", &[&share_device_name()]),
        None,
        f("Waiting for a pairing request · {0:m\\:ss} left", &[&clock]),
        true,
    )
}

fn share_log() -> Log {
    Arc::new(|line: &str| log::info!("{line}"))
}

/// The program's single server store, created on first use (it reads and writes its file).
pub(in crate::app) fn share_server_store() -> Arc<ShareServerStore> {
    static STORE: OnceLock<Arc<ShareServerStore>> = OnceLock::new();
    STORE
        .get_or_init(|| Arc::new(ShareServerStore::new(server_store_file(), ShareSealing::user(), Some(share_log()))))
        .clone()
}

/// The program's single client store, created on first use (it reads and writes its file).
pub(in crate::app) fn share_client_store() -> Arc<ShareClientStore> {
    static STORE: OnceLock<Arc<ShareClientStore>> = OnceLock::new();
    STORE
        .get_or_init(|| Arc::new(ShareClientStore::new(client_store_file(), ShareSealing::user(), Some(share_log()))))
        .clone()
}

/// This PC as the other devices see it.
pub(in crate::app) fn share_device_name() -> String {
    share_protocol::clean_name(&std::env::var("COMPUTERNAME").unwrap_or_default())
}

fn server_view(store: &ShareServerStore) -> ServerView {
    ServerView {
        sharing_on: store.sharing_on(),
        close_action: store.close_action(),
        networks: store.networks(),
        max_viewers: store.max_viewers(),
        clients: store.clients(),
    }
}

/// Adapters in the "Share on" list: Wi-Fi, then Ethernet, then virtual, each by name.
fn listed_adapters(all: Vec<AdapterInfo>) -> Vec<AdapterInfo> {
    let rank = |kind: AdapterKind| match kind {
        AdapterKind::WiFi => 0,
        AdapterKind::Ethernet => 1,
        _ => 2,
    };
    let mut listed: Vec<AdapterInfo> =
        all.into_iter().filter(|a| matches!(a.kind, AdapterKind::WiFi | AdapterKind::Ethernet | AdapterKind::Virtual)).collect();
    listed.sort_by(|a, b| rank(a.kind).cmp(&rank(b.kind)).then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase())));
    listed
}

/// Date and time in the culture's short format (.NET's "g").
pub(super) fn short_date_time(at: NaiveDateTime, culture: &str) -> String {
    match culture {
        "en-GB" => at.format("%d/%m/%Y %H:%M"),
        "de-DE" => at.format("%d.%m.%Y %H:%M"),
        _ => at.format("%-d.%m.%Y %H:%M"),
    }
    .to_string()
}

/// A moment in the user's time zone and culture.
pub(super) fn local_time(at: DateTime<chrono::Utc>) -> String {
    short_date_time(at.with_timezone(&Local).naive_local(), crate::i18n::culture())
}

/// The certificate's first sixteen characters in groups of four.
fn fingerprint_groups(fingerprint: &str) -> String {
    let chars: Vec<char> = fingerprint.chars().take(16).collect();
    chars.chunks(4).map(|c| c.iter().collect::<String>()).collect::<Vec<_>>().join(" ")
}

impl SettingsView {
    pub(super) fn enter_sharing(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        if self.group() == NETWORK_RECEIVERS_GROUP {
            self.enter_sat_ip(cx);
            self.read_share_servers(cx);
            self.watch_share_sessions(cx);
        } else if self.group() == SHARING_GROUP {
            self.read_share_server(cx);
            self.watch_share_sessions(cx);
            self.work(cx, || listed_adapters(network_adapters::current()), |view, adapters, cx| {
                view.sharing.adapters = Some(adapters);
                cx.notify();
            });
            if self.sharing.startup.is_none() {
                self.work(cx, autostart::state, |view, state, cx| {
                    view.sharing.startup = Some(state);
                    cx.notify();
                });
            }
        }
    }

    /// While the page is open, connections are refreshed every two seconds.
    fn watch_share_sessions(&mut self, cx: &mut Context<Self>) {
        self.sharing.visits += 1;
        let visit = self.sharing.visits;
        cx.spawn(async move |this, cx| loop {
            let open = this.update(cx, |view, cx| {
                if view.sharing.visits != visit || !matches!(view.group(), SHARING_GROUP | NETWORK_RECEIVERS_GROUP) {
                    return false;
                }
                view.host_call(
                    cx,
                    |app, _| (app.share_sessions_named(), app.share_receiver_states()),
                    |view, (sessions, receivers), cx| {
                        if view.sharing.sessions != sessions || view.sharing.receivers_now != receivers {
                            view.sharing.sessions = sessions;
                            view.sharing.receivers_now = receivers;
                            cx.notify();
                        }
                    },
                );
                true
            });
            if !matches!(open, Ok(true)) {
                return;
            }
            cx.background_executor().timer(Duration::from_secs(2)).await;
        })
        .detach();
    }

    /// Add device: accepts pairing requests for two minutes, each shown with its code to allow or deny.
    fn add_device(&mut self, cx: &mut Context<Self>) {
        if self.dialog.is_some() || self.sharing.adding.is_some() {
            return;
        }
        let Some(server) = crate::app::share::running_server() else { return };
        let mut heard = crate::app::share::listen_for_pairing();
        server.open_pairing_window();
        self.sharing.adding = Some(AddDevice { server, prompt: None, shown: Instant::now(), paired: None });
        self.open_dialog(self.add_device_dialog(), cx);
        cx.spawn(async move |this, cx| {
            while let Some(news) = heard.next().await {
                let open = this.update(cx, |view, cx| {
                    let Some(adding) = view.sharing.adding.as_mut() else { return false };
                    match news {
                        crate::app::share::ServerPairing::Request(prompt) => {
                            if let Some(old) = adding.prompt.replace(prompt) {
                                old.deny();
                            }
                            adding.shown = Instant::now();
                        }
                        crate::app::share::ServerPairing::Paired(name) => {
                            adding.prompt = None;
                            adding.paired = Some(name);
                            view.read_share_server(cx);
                        }
                    }
                    view.refresh_add_device(cx);
                    true
                });
                if !matches!(open, Ok(true)) {
                    return;
                }
            }
        })
        .detach();
        cx.spawn(async move |this, cx| loop {
            cx.background_executor().timer(Duration::from_secs(1)).await;
            let open = this.update(cx, |view, cx| {
                let Some(adding) = view.sharing.adding.as_mut() else { return false };
                // A request that ended on its own (timed out, device left): waiting again.
                if adding.prompt.as_ref().is_some_and(|p| !p.is_open()) {
                    adding.prompt = None;
                }
                view.refresh_add_device(cx);
                true
            });
            if !matches!(open, Ok(true)) {
                return;
            }
        })
        .detach();
    }

    /// Redraws the dialog from the pairing state.
    fn refresh_add_device(&mut self, cx: &mut Context<Self>) {
        if self.sharing.adding.is_some() && self.dialog.as_ref().is_some_and(|d| d.title == t("Add a device")) {
            self.dialog = Some(self.add_device_dialog());
            cx.notify();
        }
    }

    fn add_device_dialog(&self) -> Dialog {
        let asking = self.sharing.adding.as_ref().is_some_and(|a| a.prompt.is_some() && a.paired.is_none());
        let content: super::DialogContent = Rc::new(|view, palette, _, _| {
            let Some(adding) = view.sharing.adding.as_ref() else { return div().into_any_element() };
            let (title, code, hint, ring) = add_device_text(adding);
            div()
                .flex()
                .flex_col()
                .gap(px(12.))
                .child(widgets::line(title, palette))
                .when(ring, |s| s.child(div().size(px(28.)).child(widgets::progress_ring("share-add-ring", palette))))
                .when_some(code, |s, code| {
                    s.child(
                        div()
                            .w_full()
                            .flex()
                            .justify_center()
                            .text_size(px(40.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(palette.text)
                            .child(code),
                    )
                })
                .when(!hint.is_empty(), |s| s.child(div().text_size(px(12.)).text_color(palette.text_secondary).child(hint)))
                .into_any_element()
        });
        let answer: super::AnswerHandler = Rc::new(|view, button, _, cx| {
            let Some(adding) = view.sharing.adding.as_mut() else { return };
            match button {
                DialogButton::Primary => {
                    if let Some(prompt) = adding.prompt.clone() {
                        if adding.shown.elapsed() >= Duration::from_secs(1) && !prompt.allow() {
                            adding.prompt = None;
                        }
                    }
                }
                DialogButton::Secondary => {
                    if let Some(prompt) = adding.prompt.take() {
                        prompt.deny();
                    }
                }
                DialogButton::Close => {
                    view.end_add_device(cx);
                    return;
                }
            }
            // Allow and Deny keep the dialog open.
            view.open_dialog(view.add_device_dialog(), cx);
        });
        Dialog {
            title: t("Add a device").to_owned(),
            body: DialogBody::Custom(content),
            primary: asking.then(|| t("Allow").to_owned()),
            secondary: asking.then(|| t("Deny").to_owned()),
            close: Some(t("Close").to_owned()),
            default: DialogButton::Close,
            primary_enabled: true,
            width: 420.,
            answer,
        }
    }

    fn end_add_device(&mut self, cx: &mut Context<Self>) {
        crate::app::share::stop_listening_for_pairing();
        if let Some(adding) = self.sharing.adding.take() {
            if let Some(prompt) = adding.prompt {
                prompt.deny();
            }
            adding.server.close_pairing_window();
        }
        self.read_share_server(cx);
        cx.notify();
    }

    pub(super) fn leave_sharing(&mut self, cx: &mut Context<Self>) {
        if self.sharing.adding.is_some() {
            self.dialog = None;
            self.end_add_device(cx);
        }
        if let Some(pairing) = self.sharing.pairing.take() {
            pairing.cancel.cancel();
        }
        self.sharing.address_error = false;
    }

    fn read_share_server(&mut self, cx: &mut Context<Self>) {
        self.work(cx, || server_view(&share_server_store()), |view, server, cx| {
            view.sharing.server = Some(server);
            cx.notify();
        });
    }

    fn read_share_servers(&mut self, cx: &mut Context<Self>) {
        self.work(cx, || share_client_store().servers(), |view, servers, cx| {
            view.sharing.servers = Some(servers);
            cx.notify();
        });
    }

    /// Changes the server store off the UI thread, then redraws.
    fn change_share_server(&mut self, cx: &mut Context<Self>, change: impl FnOnce(&ShareServerStore) + Send + 'static) {
        self.work(
            cx,
            move || {
                let store = share_server_store();
                change(&store);
                server_view(&store)
            },
            |view, server, cx| {
                view.sharing.server = Some(server);
                cx.notify();
            },
        );
    }

    /// Changes the client store off the UI thread, then redraws and notifies the window.
    fn change_share_servers(&mut self, cx: &mut Context<Self>, change: impl FnOnce(&ShareClientStore) + Send + 'static) {
        self.work(
            cx,
            move || {
                let store = share_client_store();
                change(&store);
                store.servers()
            },
            |view, servers, cx| {
                view.sharing.servers = Some(servers);
                view.tell_host(cx, |app, cx| app.sharing_receivers_changed(cx));
                cx.notify();
            },
        );
    }

    // --- sharing this PC's receiver ---

    pub(super) fn render_sharing(&mut self, palette: &Palette, _: &mut Window, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let mut out = widgets::Cards::new(palette);
        let Some(server) = self.sharing.server.clone() else {
            out.push(widgets::progress_ring("share-reading", palette));
            return out.finish();
        };
        out.row(
            widgets::entry(
                widgets::label(
                    t("Share this satellite receiver"),
                    if cfg!(windows) {
                        t("Devices you pair can watch this PC's satellite channels. The first time, Windows Firewall asks whether Alptra TV may use the network: tick Private networks, and Public networks only if you share on public networks or the internet. Alptra TV also checks every connection itself.")
                    } else {
                        t("Devices you pair can watch this computer's satellite channels. Alptra TV checks every connection itself.")
                    },
                    palette,
                ),
                widgets::toggle("share-on", server.sharing_on, true, palette, cx, |view, on, _, cx| {
                    view.change_share_server(cx, move |store| {
                        store.set_sharing(on);
                        log::info!("share: sharing turned {}", if on { "on" } else { "off" });
                    });
                    view.tell_host(cx, |app, cx| app.sharing_server_changed(cx));
                }),
                palette,
            )
            .into_any_element(),
        );

        out.extend(self.render_share_on(&server, palette, cx));

        let close_items = ["Ask", "Keep in background", "Quit"].map(|text| ComboItem::new(t(text))).to_vec();
        out.row(
            widgets::entry(
                widgets::label(
                    t("When closing"),
                    t("While sharing, closing the window can keep Alptra TV in the notification area so the receiver stays shared (quit from the icon's menu), or quit and stop sharing."),
                    palette,
                ),
                widgets::combo(self, "share-close", close_items, Some(server.close_action as usize), 200., true, palette, cx, |view, choice, _, cx| {
                    let action = [ShareCloseAction::Ask, ShareCloseAction::KeepInBackground, ShareCloseAction::Quit][choice.min(2)];
                    view.change_share_server(cx, move |store| store.set_close_action(action));
                }),
                palette,
            )
            .into_any_element(),
        );

        out.extend(self.render_startup(palette, cx));

        let running = crate::app::share::running_server().is_some();
        out.row(
            widgets::entry(
                widgets::label(
                    t("Add a device"),
                    t("For two minutes this PC accepts a pairing request. You compare a six-digit code on both screens and allow it here."),
                    palette,
                ),
                widgets::button("share-add", t("Add a device..."), running, palette, cx, |view, _, cx| view.add_device(cx)),
                palette,
            )
            .into_any_element(),
        );

        out.heading(t("Paired devices"));
        if server.clients.is_empty() {
            out.row(
                widgets::entry(
                    widgets::label(
                        t("No device is paired yet."),
                        t("Use Add a device, then pair from the other device's Network receivers page."),
                        palette,
                    ),
                    div(),
                    palette,
                )
                .into_any_element(),
            );
        }
        let mut clients = server.clients.clone();
        clients.sort_by_key(|c| c.name.to_lowercase());
        for (index, client) in clients.into_iter().enumerate() {
            let seen = DateTime::from_timestamp(client.last_seen, 0).map(local_time).unwrap_or_default();
            let session = self.sharing.sessions.iter().find(|(id, _, _)| *id == client.id);
            let mut line = match session {
                Some((_, Some(watching), _)) => f("Connected now, watching {0}", &[watching]),
                Some(_) => t("Connected now").to_owned(),
                None => f("Last seen {0}", &[&seen]),
            };
            if let Some((_, _, dropped)) = session.filter(|(_, _, dropped)| *dropped > 0) {
                line += " · ";
                line += &f("{0} frames dropped (slow network)", &[dropped]);
            }
            let mut side = div().flex().items_center().gap(px(8.));
            if server.networks.internet {
                let id = client.id.clone();
                side = side.child(widgets::checkbox(
                    SharedString::from(format!("share-outside-{index}")),
                    client.allow_outside,
                    t("May connect from outside (internet)"),
                    true,
                    palette,
                    cx,
                    move |view, allow, _, cx| {
                        let id = id.clone();
                        view.change_share_server(cx, move |store| {
                            store.set_allow_outside(&id, allow);
                            log::info!("share: a paired device may {} connect from outside", if allow { "now" } else { "no longer" });
                        });
                    },
                ));
            }
            let removed = client.clone();
            side = side.child(widgets::button(SharedString::from(format!("share-remove-{index}")), t("Remove"), true, palette, cx, move |view, _, cx| {
                view.remove_share_client(removed.clone(), cx)
            }));
            out.row(widgets::entry(widgets::label(client.name.clone(), line, palette), side, palette).into_any_element());
        }
        out.finish()
    }

    fn render_share_on(&mut self, server: &ServerView, palette: &Palette, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let networks = server.networks.clone();
        let mut out = widgets::Cards::new(palette);
        out.heading(t("Share on"));
        out.push(widgets::line(
            if cfg!(windows) {
                t("The networks this PC is on now. A device is accepted when it comes in on a network that is on and is part of it. A new virtual or VPN adapter is off until you turn it on; a network Windows calls Public too.")
            } else {
                t("The networks this computer is on now. A device is accepted when it comes in on a network that is on and is part of it. A new virtual or VPN adapter is off until you turn it on.")
            },
            palette,
        ));
        let adapters = self.sharing.adapters.clone().unwrap_or_default();
        if self.sharing.adapters.is_some() && adapters.is_empty() {
            out.row(widgets::entry(widgets::label(t("No network is connected."), "", palette), div(), palette).into_any_element());
        }
        for (index, adapter) in adapters.into_iter().enumerate() {
            let kind = match adapter.kind {
                AdapterKind::WiFi => t("Wi-Fi"),
                // A Mac's ports are known by name only: en0 may be its Wi-Fi.
                AdapterKind::Ethernet if cfg!(target_os = "macos") => t("Wi-Fi or Ethernet"),
                AdapterKind::Ethernet => t("Ethernet"),
                _ => t("Virtual or VPN adapter"),
            };
            // Only Windows sorts networks into Public and Private.
            let profile = match (cfg!(windows), adapter.public_profile) {
                (false, _) => "",
                (true, true) => t("Public network"),
                (true, false) => t("Private network"),
            };
            let prefix = adapter.prefix();
            let network = if adapter.network_name != adapter.name { adapter.network_name.as_str() } else { "" };
            let line = [kind, prefix.as_str(), network, profile].into_iter().filter(|p| !p.is_empty()).collect::<Vec<_>>().join(" · ");
            let on = networks.is_on(&adapter);
            let name = adapter.name.clone();
            out.row(
                widgets::entry(
                    widgets::label(name, line, palette),
                    widgets::toggle(SharedString::from(format!("share-net-{index}")), on, true, palette, cx, move |view, on, _, cx| {
                        let adapter = adapter.clone();
                        view.change_share_server(cx, move |store| {
                            store.set_networks(store.networks().with(&adapter, on));
                            log::info!("share: share on {} {}", network_classifier::label(&adapter), if on { "on" } else { "off" });
                        });
                    }),
                    palette,
                )
                .into_any_element(),
            );
        }

        out.row(
            widgets::entry(
                widgets::label(
                    t("Internet"),
                    t("Any other address, for a port opened on your router. Nothing can pair from there: only devices paired at home and marked \"May connect from outside\"."),
                    palette,
                ),
                widgets::toggle("share-internet", networks.internet, true, palette, cx, |view, on, _, cx| {
                    view.change_share_server(cx, move |store| {
                        store.set_networks(ShareNetworkSettings { internet: on, ..store.networks() });
                        log::info!("share: share on the internet {}", if on { "on" } else { "off" });
                    });
                    view.tell_host(cx, |app, cx| app.sharing_networks_changed(cx));
                }),
                palette,
            )
            .into_any_element(),
        );
        if networks.internet {
            out.push(
                widgets::info_bar(
                    Severity::Warning,
                    Some(t("The receiver is open to the internet")),
                    t("With the port opened on your router, anyone can reach it. Without a paired device's token nothing can be watched or paired, and attempts are limited and banned. A VPN between your own devices is safer."),
                    palette,
                )
                .into_any_element(),
            );
        }

        let viewers: Vec<ComboItem> = (1..=9).map(|n| ComboItem::new(n.to_string())).collect();
        let selected = usize::try_from(server.max_viewers - 1).ok();
        out.row(
            widgets::entry(
                widgets::label(t("Devices watching at once"), t("A further device asking to watch is told the receiver is in use."), palette),
                widgets::combo(self, "share-viewers", viewers, selected, 120., true, palette, cx, |view, choice, _, cx| {
                    let viewers = choice as i32 + 1;
                    view.change_share_server(cx, move |store| store.set_max_viewers(viewers));
                }),
                palette,
            )
            .into_any_element(),
        );
        out.finish()
    }

    fn render_startup(&mut self, palette: &Palette, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let Some(state) = self.sharing.startup else {
            return vec![widgets::row(
                widgets::label(t("Start with Windows"), t("Reading..."), palette),
                widgets::progress_ring("share-startup-reading", palette),
                palette,
            )
            .into_any_element()];
        };
        // Only the user (Task Manager) or policy can change these; the switch only shows the state.
        let fixed = matches!(state, StartupState::DisabledByUser | StartupState::ByPolicy | StartupState::Unavailable);
        let mut out = widgets::Cards::new(palette);
        out.row(widgets::entry(
            widgets::label(
                t("Start with Windows"),
                t("Alptra TV starts in the notification area when you sign in, ready to share the receiver."),
                palette,
            ),
            widgets::toggle("share-startup", state == StartupState::On, !fixed, palette, cx, |view, on, _, cx| {
                view.work(cx, move || autostart::set(on), |view, state, cx| {
                    view.sharing.startup = Some(state);
                    cx.notify();
                });
            }),
            palette,
        ));
        let why = match state {
            StartupState::DisabledByUser => Some(t("Starting with Windows was turned off in Task Manager. Turn Alptra TV on again there, under Startup apps.")),
            StartupState::ByPolicy => Some(t("Starting with Windows is set by your organisation's policy.")),
            StartupState::Unavailable => Some(t("Starting with Windows is not available for this copy of Alptra TV.")),
            _ => None,
        };
        if let Some(why) = why {
            out.push(widgets::info_bar(Severity::Informational, None, why, palette).into_any_element());
        }
        out.finish()
    }

    fn remove_share_client(&mut self, client: PairedClient, cx: &mut Context<Self>) {
        let dialog = Dialog::ask(
            t("Remove the device?"),
            f("{0} can no longer use this receiver until it is paired again. If it is watching now, it stops at once.", &[&client.name]),
            t("Remove"),
            move |view, button, _, cx| {
                if button == DialogButton::Primary {
                    // Without a running server, only the store forgets it.
                    let id = client.id.clone();
                    view.change_share_server(cx, move |store| {
                        store.remove(&id);
                    });
                }
            },
        );
        self.open_dialog(dialog, cx);
    }

    // --- using another device's receiver ---

    pub(super) fn render_network_receivers(&mut self, palette: &Palette, window: &mut Window, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let mut out = widgets::Cards::new(palette);
        out.extend(self.render_sat_ip(palette, cx));
        out.push(
            div()
                .mb(px(8.))
                .px(px(4.))
                .text_size(px(12.5))
                .line_height(px(18.))
                .text_color(palette.text_secondary)
                .child(t("Use the satellite receivers of other devices at home that share them (a PC or an Android device with Alptra TV). This PC's own receiver, when one is plugged in, is always used first; then the receiver already in use, then the others that are on, in this order. Without a satellite list of its own, this PC shows the first reachable receiver's list."))
                .into_any_element(),
        );

        out.heading(t("Paired network receivers"));
        let servers = self.sharing.servers.clone().unwrap_or_default();
        if self.sharing.servers.is_some() && servers.is_empty() {
            out.row(
                widgets::entry(widgets::label(t("None yet."), t("Search the network below and pair with a receiver."), palette), div(), palette)
                    .into_any_element(),
            );
        }
        let count = servers.len();
        for (index, server) in servers.iter().enumerate() {
            let id = server.id.clone();
            let enabled = server.enabled;
            let toggle = {
                let id = id.clone();
                widgets::toggle(SharedString::from(format!("receiver-on-{index}")), enabled, true, palette, cx, move |view, on, _, cx| {
                    if on == enabled {
                        return;
                    }
                    let id = id.clone();
                    view.change_share_servers(cx, move |store| store.set_enabled(&id, on));
                })
                .tooltip(crate::app::ui::tip(t("Use this receiver").to_owned(), *palette))
            };
            let mover = |by: i32, glyph: &'static str, tip: &'static str, on: bool, cx: &mut Context<Self>| {
                let id = id.clone();
                widgets::icon_button(SharedString::from(format!("receiver-move-{index}-{by}")), glyph, t(tip), on, palette, cx, move |view, _, cx| {
                    let id = id.clone();
                    view.change_share_servers(cx, move |store| store.move_by(&id, by));
                })
            };
            let up = mover(-1, "chevron-up", "Move up", index > 0, cx);
            let down = mover(1, "chevron-down", "Move down", index + 1 < count, cx);
            let forgotten = server.clone();
            let forget = widgets::button(SharedString::from(format!("receiver-forget-{index}")), t("Forget"), true, palette, cx, move |view, _, cx| {
                view.forget_share_server(forgotten.clone(), cx)
            });
            let (active, connected) = &self.sharing.receivers_now;
            let state = if !enabled {
                t("off")
            } else if active.as_deref() == Some(id.as_str()) {
                t("in use now")
            } else if connected.contains(&id) {
                t("connected")
            } else {
                t("not connected")
            };
            let line = format!("{}. {} · {}", index + 1, f("At {0}", &[&server.host]), state);
            let side = div().flex().items_center().gap(px(8.)).child(toggle).child(up).child(down).child(forget);
            out.row(widgets::entry(widgets::label(server.name.clone(), line, palette), side, palette).into_any_element());
        }

        out.heading(t("Find a receiver"));
        let discovering = self.sharing.discovering;
        out.row(
            widgets::entry(
                widgets::label(
                    t("Receivers on this network"),
                    t("Devices with sharing turned on answer. Their own screen asks before anything is paired."),
                    palette,
                ),
                widgets::button(
                    "receiver-search",
                    if discovering { t("Searching...") } else { t("Search the network") },
                    !discovering,
                    palette,
                    cx,
                    |view, _, cx| view.discover_share_servers(cx),
                ),
                palette,
            )
            .into_any_element(),
        );
        for (index, found) in self.sharing.discovered.clone().unwrap_or_default().into_iter().enumerate() {
            let known = servers.iter().any(|s| s.id == found.id);
            let mut line = found.host.clone();
            if found.busy {
                line += &format!(" · {}", t("in use now"));
            }
            if known {
                line += &format!(" · {}", t("paired"));
            }
            let (host, port, name) = (found.host.clone(), found.port, found.name.clone());
            out.row(
                widgets::entry(
                    widgets::label(found.name.clone(), line, palette),
                    widgets::button(
                        SharedString::from(format!("receiver-pair-{index}")),
                        if known { t("Pair again...") } else { t("Pair...") },
                        true,
                        palette,
                        cx,
                        move |view, _, cx| view.pair_share_server(host.clone(), port, name.clone(), false, cx),
                    ),
                    palette,
                )
                .into_any_element(),
            );
        }
        if self.sharing.discovered.as_ref().is_some_and(Vec::is_empty) {
            out.row(
                widgets::entry(
                    widgets::label(
                        t("No receiver answered."),
                        t("Check that sharing is on there and that both devices are on the same network. You can also enter its address."),
                        palette,
                    ),
                    div(),
                    palette,
                )
                .into_any_element(),
            );
        }

        let address = self.text_box(
            ADDRESS_INPUT,
            260.,
            palette,
            window,
            cx,
            |input| input.with_placeholder("192.168.1.20  ·  tv.home:47471"),
            |_, _, _, _, _| {},
        );
        let pair = widgets::button("receiver-pair-address", t("Pair..."), true, palette, cx, |view, _, cx| {
            let text = view.existing_input(ADDRESS_INPUT).map(|e| e.read(cx).text().to_owned()).unwrap_or_default();
            // An address or host name, port 47471 unless given.
            match share_protocol::try_endpoint(&text) {
                Some((host, port)) => {
                    view.sharing.address_error = false;
                    view.pair_share_server(host.clone(), port, host, true, cx);
                }
                None => {
                    view.sharing.address_error = true;
                    cx.notify();
                }
            }
        });
        let mut by_address = div().flex().flex_col().gap(px(4.));
        if self.sharing.address_error {
            by_address = by_address.child(widgets::line(
                t("An address or a name, such as 192.168.1.20 or tv.home, with :port if not 47471"),
                palette,
            ));
        }
        by_address = by_address.child(div().flex().items_center().gap(px(8.)).child(address).child(pair));
        out.row(
            widgets::entry(
                widgets::label(
                    t("Add by address"),
                    t("Where the search finds nothing, or over a VPN between your devices: the other device's address or name. Its certificate's first characters are shown before pairing."),
                    palette,
                ),
                by_address,
                palette,
            )
            .into_any_element(),
        );
        out.finish()
    }

    fn discover_share_servers(&mut self, cx: &mut Context<Self>) {
        if self.sharing.discovering {
            return;
        }
        self.sharing.discovering = true;
        cx.notify();
        self.work(
            cx,
            || {
                let found = share_discovery::discover(Duration::from_millis(1500), DISCOVERY_PORT, &[], None);
                log::info!("share: {} receiver(s) answered", found.len());
                // A paired receiver found at another address is used there once its pinned certificate answers there:
                // anyone can answer discovery in its name.
                let store = share_client_store();
                for server in &found {
                    if let Some(known) = store.find(&server.id) {
                        if known.fingerprint.starts_with(&server.fingerprint_prefix)
                            && (known.host != server.host || known.port != server.port)
                            && share_discovery::confirm(&known, &server.host, server.port, None)
                        {
                            store.update_address(&server.id, &server.host, server.port, None);
                        }
                    }
                }
                (found, store.servers())
            },
            |view, (found, servers), cx| {
                view.sharing.discovered = Some(found);
                view.sharing.servers = Some(servers);
                view.sharing.discovering = false;
                cx.notify();
            },
        );
    }

    /// Pairs with a server: the code is shown here while its user compares and allows it there.
    fn pair_share_server(&mut self, host: String, port: u16, name: String, typed: bool, cx: &mut Context<Self>) {
        if self.dialog.is_some() || self.sharing.pairing.is_some() {
            return;
        }
        self.sharing.pairings += 1;
        let serial = self.sharing.pairings;
        let cancel = Cancel::new();
        self.sharing.pairing = Some(Pairing {
            serial,
            name: name.clone(),
            title: f("Connecting to {0}...", &[&name]),
            code: None,
            hint: String::new(),
            ring: true,
            finished: false,
            cancel: cancel.clone(),
        });
        let dialog = self.pair_dialog();
        self.open_dialog(dialog, cx);

        let (news, mut heard) = futures::channel::mpsc::unbounded::<PairNews>();
        let spawned = std::thread::Builder::new().name("share-pairing".into()).spawn(move || {
            let store = share_client_store();
            let code_news = news.clone();
            let print_news = news.clone();
            let show_print = move |print: &str| {
                let _ = print_news.unbounded_send(PairNews::Fingerprint(print.to_owned()));
            };
            let result = share_pairing::pair(
                &host,
                port,
                store.client_id(),
                &share_device_name(),
                move |code| {
                    let _ = code_news.unbounded_send(PairNews::Code(code.to_owned()));
                },
                Some(&cancel),
                Some(&show_print),
            );
            let done = result.map(|server| {
                let name = server.name.clone();
                let id = server.id.clone();
                store.add(server);
                if typed {
                    store.add_typed_address(&id, &host, port);
                }
                log::info!("share: paired with the network receiver {name}");
                name
            });
            let _ = news.unbounded_send(PairNews::Done(done));
        });
        if let Err(e) = spawned {
            log::warn!("share: pairing not started: {e}");
        }
        cx.spawn(async move |this, cx| {
            while let Some(item) = heard.next().await {
                if this.update(cx, |view, cx| view.pair_news(serial, item, cx)).is_err() {
                    break;
                }
            }
        })
        .detach();
    }

    fn pair_news(&mut self, serial: u64, news: PairNews, cx: &mut Context<Self>) {
        let Some(pairing) = self.sharing.pairing.as_mut().filter(|p| p.serial == serial) else {
            // Closed: a pairing that still completed is shown in the list.
            if matches!(news, PairNews::Done(Ok(_))) {
                self.read_share_servers(cx);
                self.tell_host(cx, |app, cx| app.sharing_receivers_changed(cx));
            }
            return;
        };
        let name = pairing.name.clone();
        match news {
            PairNews::Fingerprint(print) => {
                pairing.title = f("Connected to {0}. Its certificate begins {1}.", &[&name, &fingerprint_groups(&print)]);
            }
            PairNews::Code(code) => {
                pairing.title = f("Allow this PC on {0} if it shows the same code:", &[&name]);
                pairing.code = Some(code);
                pairing.hint = t("If the codes are different, deny it there: someone else may be answering.").to_owned();
            }
            PairNews::Done(result) => {
                pairing.ring = false;
                pairing.code = None;
                pairing.finished = true;
                match result {
                    Ok(paired) => {
                        pairing.title = f("Paired with {0}.", &[&paired]);
                        pairing.hint = t("It is used when this PC's own receiver is not there or cannot open a channel. Its place in the order is set on this page.").to_owned();
                        self.read_share_servers(cx);
                        self.tell_host(cx, |app, cx| app.sharing_receivers_changed(cx));
                    }
                    Err(ShareFailure::Cancelled) => {}
                    Err(failure) => {
                        pairing.title = if failure == ShareFailure::Unreachable {
                            f("{0} could not be reached. Check that sharing is on there and that the firewall allows it.", &[&name])
                        } else {
                            t("The pairing was refused, or the two minutes for it were over. Open Add a device on the receiver and try again.").to_owned()
                        };
                        pairing.hint = String::new();
                    }
                }
                // The button reads Close from here on.
                if self.dialog.is_some() {
                    let dialog = self.pair_dialog();
                    self.dialog = Some(dialog);
                }
            }
        }
        cx.notify();
    }

    fn pair_dialog(&self) -> Dialog {
        let finished = self.sharing.pairing.as_ref().is_some_and(|p| p.finished);
        let content: super::DialogContent = Rc::new(|view: &mut SettingsView, palette: &Palette, _: &mut Window, _: &mut Context<SettingsView>| {
            let Some(pairing) = view.sharing.pairing.as_ref() else { return div().into_any_element() };
            let mut body = div().flex().flex_col().gap(px(12.)).child(div().text_size(px(14.)).child(pairing.title.clone()));
            if let Some(code) = &pairing.code {
                body = body.child(
                    div().flex().justify_center().text_size(px(40.)).font_weight(FontWeight::SEMIBOLD).child(code.clone()),
                );
            }
            if pairing.ring {
                body = body.child(widgets::progress_ring("share-pairing-ring", palette));
            }
            if !pairing.hint.is_empty() {
                body = body.child(widgets::line(pairing.hint.clone(), palette));
            }
            body.into_any_element()
        });
        Dialog {
            title: t("Pair with a network receiver").to_owned(),
            body: DialogBody::Custom(content),
            primary: None,
            secondary: None,
            close: Some(if finished { t("Close") } else { t("Cancel") }.to_owned()),
            default: DialogButton::Close,
            primary_enabled: true,
            width: 460.,
            answer: Rc::new(|view, _, _, cx| {
                if let Some(pairing) = view.sharing.pairing.take() {
                    pairing.cancel.cancel();
                }
                view.read_share_servers(cx);
            }),
        }
    }

    fn forget_share_server(&mut self, server: PairedServer, cx: &mut Context<Self>) {
        let dialog = Dialog::ask(
            t("Forget the receiver?"),
            f("{0} is forgotten here, with its channel list and your favourites of it. To use it again, pair it again.", &[&server.name]),
            t("Forget"),
            move |view, button, _, cx| {
                if button == DialogButton::Primary {
                    let id = server.id.clone();
                    view.change_share_servers(cx, move |store| {
                        store.forget(&id);
                        log::info!("share: a network receiver was forgotten");
                    });
                }
            },
        );
        self.open_dialog(dialog, cx);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::NaiveDate;

    #[test]
    fn short_dates_follow_the_culture() {
        let at = NaiveDate::from_ymd_opt(2026, 3, 7).unwrap().and_hms_opt(9, 5, 0).unwrap();
        assert_eq!(short_date_time(at, "tr-TR"), "7.03.2026 09:05");
        assert_eq!(short_date_time(at, "en-GB"), "07/03/2026 09:05");
        assert_eq!(short_date_time(at, "de-DE"), "07.03.2026 09:05");
    }

    #[test]
    fn fingerprints_are_shown_in_fours() {
        assert_eq!(fingerprint_groups("0123456789abcdefXYZ"), "0123 4567 89ab cdef");
    }

    #[test]
    fn share_on_lists_hardware_first_then_by_name() {
        let adapters = vec![
            AdapterInfo::new("vpn", AdapterKind::Virtual, false, "vpn"),
            AdapterInfo::new("Wired b", AdapterKind::Ethernet, false, "home"),
            AdapterInfo::new("loop", AdapterKind::Loopback, false, "loop"),
            AdapterInfo::new("wired A", AdapterKind::Ethernet, false, "home"),
            AdapterInfo::new("Wi-Fi", AdapterKind::WiFi, true, "cafe"),
        ];
        let names: Vec<String> = listed_adapters(adapters).into_iter().map(|a| a.name).collect();
        assert_eq!(names, ["Wi-Fi", "wired A", "Wired b", "vpn"]);
    }
}
