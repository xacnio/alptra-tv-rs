//! The setup: language, usage, and then the dish and channels, playlists, or both, one step at a time.
//! Each step writes as it completes; the usage is stored when the setup finishes. A first run opens it and
//! cannot leave until it is finished.

mod channels;
mod dish;
mod home;
mod logic;
mod receiver;
mod widgets;
mod work;

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use alptra_engine::catalog::models::{Satellite, Transponder};
use alptra_engine::catalog::tkgs_store::TkgsStoredList;
use alptra_engine::catalog::writer::CatalogWriter;
use alptra_engine::daemon::receiver::ReceiverStatus;
use alptra_engine::iptv::store::{IptvKeys, IptvStore};
use gpui::{div, prelude::*, px, AnyElement, Context, FocusHandle, FontWeight, KeyDownEvent, Window};

use super::rows::ListSource;
use super::tv;
use super::{glass, ui};
use super::AlptraApp;
use crate::i18n::{f, t};
use crate::theme::Palette;
use logic::{ByHand, SearchOutcome, Step, TkgsOutcome};
use widgets::{act, button, info_bar, pick, Kind, Severity};

pub(super) use logic::Usage;

/// Which dropdown is open; one at a time.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Open {
    Language,
    Country,
    Satellite,
    Port,
    ByHandPort,
    Lnb,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Method {
    Tkgs,
    Manual,
}

/// Fields of the manually entered satellite.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Field {
    Name,
    Degrees,
    Low,
    High,
    Switch,
}

#[derive(Default)]
struct TkgsState {
    saying: Option<String>,
    confirming: bool,
    reading: Option<Arc<AtomicBool>>,
    result: Option<Box<TkgsOutcome>>,
    stored: Vec<TkgsStoredList>,
}

#[derive(Default)]
struct SearchState {
    satellite: Option<i32>,
    carriers: Vec<Transponder>,
    network: bool,
    free_only: bool,
    notice: Option<String>,
    running: Option<Arc<AtomicBool>>,
    /// The scan in progress or its result; a paused one resumes from where it stopped.
    outcome: Option<Arc<Mutex<SearchOutcome>>>,
    follow_network: bool,
    paused: bool,
    /// The scan is over and its result waits to be kept or discarded.
    has_result: bool,
}

pub(super) struct Setup {
    step: Step,
    usage: Usage,
    can_close: bool,
    /// A step is busy and must not be left.
    busy: bool,
    open: Option<Open>,
    country: Option<usize>,
    country_by_hand: bool,
    dishes: Vec<Satellite>,
    receiver: Option<ReceiverStatus>,
    receiver_polls: u64,
    /// The driver installer is running; then its result.
    installing: bool,
    install_said: Option<String>,
    /// Signing in to sync from the welcome step; then what the first sync brought.
    signing_in: bool,
    sync_said: Option<String>,
    picked: Option<usize>,
    port: Option<u32>,
    removing: Option<Satellite>,
    by_hand: Option<ByHand>,
    by_hand_port: Option<u32>,
    by_hand_problem: Option<String>,
    fields: [FocusHandle; 5],
    method: Option<Method>,
    /// The chosen method has produced and kept a channel list.
    completed: bool,
    tkgs: TkgsState,
    search: SearchState,
    body_scroll: gpui::ScrollHandle,
}

impl Setup {
    fn new(usage: Usage, can_close: bool, cx: &mut Context<AlptraApp>) -> Self {
        Self {
            step: Step::Welcome,
            usage,
            can_close,
            busy: false,
            open: None,
            country: None,
            country_by_hand: false,
            dishes: Vec::new(),
            receiver: None,
            receiver_polls: 0,
            installing: false,
            install_said: None,
            signing_in: false,
            sync_said: None,
            picked: None,
            port: None,
            removing: None,
            by_hand: None,
            by_hand_port: None,
            by_hand_problem: None,
            fields: std::array::from_fn(|_| cx.focus_handle()),
            method: None,
            completed: false,
            tkgs: TkgsState::default(),
            search: SearchState::default(),
            body_scroll: gpui::ScrollHandle::new(),
        }
    }

    fn steps(&self) -> Vec<Step> {
        logic::steps(self.usage)
    }

    /// A scan or operator list read holds the receiver.
    fn channel_work_running(&self) -> bool {
        self.step == Step::Channels && (self.search.running.is_some() || self.tkgs.reading.is_some())
    }

    fn channel_work_pending(&self) -> bool {
        self.search.running.is_some()
            || self.search.has_result
            || self.tkgs.reading.is_some()
            || self.tkgs.result.is_some()
    }

    fn next_enabled(&self) -> bool {
        !self.busy
            && match self.step {
                Step::Usage => self.usage != Usage::NONE,
                Step::Satellite => !self.dishes.is_empty(),
                Step::Channels => self.completed && !self.channel_work_pending(),
                _ => true,
            }
    }

    fn may_leave(&self) -> bool {
        !self.busy && !self.channel_work_running()
    }

    fn field(&mut self, field: Field) -> Option<&mut String> {
        let form = self.by_hand.as_mut()?;
        Some(match field {
            Field::Name => &mut form.name,
            Field::Degrees => &mut form.degrees,
            Field::Low => &mut form.low,
            Field::High => &mut form.high,
            Field::Switch => &mut form.switch,
        })
    }
}

impl AlptraApp {
    /// After the first list load: the stored usage, else derived from the lists and stored; none opens the setup.
    pub(super) fn start_initial_screen(&mut self, cx: &mut Context<Self>) {
        let lists = self.tv.lists.clone();
        // Without its own store the app cannot save the answer, so it asks nothing.
        if !lists.has_store {
            self.usage = Usage::BOTH;
            self.resume_last_channel(cx);
            self.first_screen_up(cx);
            return;
        }
        let satellite = lists.satellite.len();
        let internet = !lists.every_iptv.is_empty() || !lists.sources.is_empty();
        tv::work(
            cx,
            move || -> anyhow::Result<Usage> {
                let store = IptvStore::open(None)?;
                let (usage, write) = logic::decide_usage(store.get_int(IptvKeys::USAGE, 0)?, satellite, internet);
                if write {
                    store.set_int(IptvKeys::USAGE, i32::from(usage.0))?;
                    log::info!("usage: {}, from the lists already there", usage.0);
                }
                Ok(usage)
            },
            |app, decided, cx| {
                app.usage = decided.unwrap_or_else(|e| {
                    log::warn!("usage unreadable: {e}");
                    Usage::BOTH
                });
                app.apply_usage(cx);
                if app.usage == Usage::NONE {
                    app.open_setup(false, cx);
                } else {
                    app.resume_last_channel(cx);
                    app.first_screen_up(cx);
                }
            },
        );
    }

    /// Opens the setup; `can_close` is false on a first run, which must be finished.
    pub(super) fn open_setup(&mut self, can_close: bool, cx: &mut Context<Self>) {
        log::info!("setup opened ({})", if can_close { "asked for" } else { "first run" });
        self.tv.menu = None;
        self.setup = Some(Setup::new(self.usage, can_close, cx));
        tv::work(cx, home::stored, |app, (country, by_hand), cx| {
            if let Some(setup) = app.setup.as_mut() {
                setup.country = country;
                setup.country_by_hand = by_hand;
                // Derived from the language, it only fills what is unset.
                if !by_hand {
                    let at = home::for_language(crate::i18n::language());
                    app.keep_country(at, false, cx);
                }
                cx.notify();
            }
        });
        self.read_dishes(cx);
        cx.notify();
    }

    pub(super) fn close_setup(&mut self, cx: &mut Context<Self>) {
        if let Some(setup) = self.setup.take() {
            if let Some(stop) = &setup.search.running {
                stop.store(true, Ordering::Relaxed);
            }
            if let Some(stop) = &setup.tkgs.reading {
                stop.store(true, Ordering::Relaxed);
            }
        }
        log::info!("setup closed");
        cx.notify();
    }

    /// The last step's button: stores the usage and opens the list the setup filled.
    fn finish_setup(&mut self, cx: &mut Context<Self>) {
        let Some(usage) = self.setup.as_ref().map(|s| s.usage) else { return };
        self.close_setup(cx);
        self.usage = usage;
        self.tv.save_iptv_int(IptvKeys::USAGE, i32::from(usage.0));
        log::info!("usage: {}", usage.0);
        self.apply_usage(cx);
        let satellite_channels = !self.tv.lists.satellite.is_empty();
        let source = self.tv.source;
        let opened = if usage.satellite() && satellite_channels && source == ListSource::Iptv {
            ListSource::Satellite
        } else if usage.internet() && source == ListSource::Satellite && !satellite_channels {
            ListSource::Iptv
        } else {
            source
        };
        if opened != source {
            self.set_source(opened, cx);
        } else {
            self.reload_lists(None, cx);
        }
        self.tv.sidebar_visible = true;
        if usage.satellite() && self.tv.ownership.is_none() {
            self.claim_receiver(cx);
        }
        log::info!(
            "setup finished: {}, {} satellite and {} internet channels",
            usage.0,
            self.tv.lists.satellite.len(),
            self.tv.lists.iptv.len()
        );
        // The tour after the setup, never on top of it.
        self.show_tour_if_due(cx);
        cx.notify();
    }

    /// Signs in to sync from the welcome step and imports everything the other devices hold.
    fn sign_in_from_setup(&mut self, cx: &mut Context<Self>) {
        let Some(setup) = self.setup.as_mut() else { return };
        if setup.signing_in {
            return;
        }
        setup.signing_in = true;
        cx.notify();
        let done_page = t("Signed in. You can close this page and go back to Alptra TV.");
        tv::work(
            cx,
            move || -> Result<String, String> {
                use std::sync::atomic::AtomicBool;
                let sync = super::settings::sync_service();
                let open = |url: &str| -> anyhow::Result<()> {
                    super::settings::open_url(url);
                    Ok(())
                };
                sync.sign_in_only(done_page, &open, &AtomicBool::new(false)).map_err(|e| {
                    log::info!("setup: sync sign-in failed: {e}");
                    t("Signing in did not work").to_owned()
                })?;
                let summary = sync.import(|_| {}, &AtomicBool::new(false)).map_err(|e| {
                    log::info!("setup: first sync failed: {e}");
                    t("The first sync did not finish. Try again under Settings, Sync.").to_owned()
                })?;
                Ok(super::settings::sync_summary(&summary))
            },
            |app, result, cx| {
                let said = match result {
                    Ok(summary) => summary,
                    Err(why) => why,
                };
                if let Some(setup) = app.setup.as_mut() {
                    setup.signing_in = false;
                    setup.sync_said = Some(said);
                }
                app.reload_lists(None, cx);
                cx.notify();
            },
        );
    }

    /// Stores the country off the UI thread; the clock and lists follow it.
    fn keep_country(&mut self, at: usize, by_hand: bool, cx: &mut Context<Self>) {
        tv::work(
            cx,
            move || home::keep(at, by_hand),
            |app, changed, cx| {
                if !changed {
                    return;
                }
                use alptra_engine::catalog::ChannelCatalog;
                if let Ok(catalog) = ChannelCatalog::open(None) {
                    app.tv.settings.clock_offset_minutes = catalog.setting_int("timezone_offset_minutes", 180);
                }
                app.reload_lists(None, cx);
            },
        );
    }

    /// The dish is used, or nothing is decided yet.
    pub(in crate::app) fn uses_satellite(&self) -> bool {
        self.usage == Usage::NONE || self.usage.satellite()
    }

    /// Internet channels are used, or nothing is decided yet.
    pub(in crate::app) fn uses_internet(&self) -> bool {
        self.usage == Usage::NONE || self.usage.internet()
    }

    /// Removes the unused list from the window, moving the shown list to a used one.
    pub(in crate::app) fn apply_usage(&mut self, cx: &mut Context<Self>) {
        let (satellite, internet) = (self.uses_satellite(), self.uses_internet());
        let allowed = match self.tv.source {
            ListSource::Satellite if !satellite => ListSource::Iptv,
            ListSource::Iptv if !internet => ListSource::Satellite,
            ListSource::Mixed if !(satellite && internet) => {
                if satellite { ListSource::Satellite } else { ListSource::Iptv }
            }
            source => source,
        };
        if allowed != self.tv.source {
            self.set_source(allowed, cx);
        }
        cx.notify();
    }

    /// Settings → General: the usage was changed.
    pub(in crate::app) fn change_usage(&mut self, usage: Usage, cx: &mut Context<Self>) {
        self.usage = usage;
        log::info!("usage: {}", usage.0);
        self.apply_usage(cx);
        self.reload_lists(None, cx);
        if self.uses_satellite() && self.tv.ownership.is_none() {
            self.claim_receiver(cx);
        }
    }

    fn claim_receiver(&mut self, cx: &mut Context<Self>) {
        match alptra_engine::daemon::TunerOwnership::try_acquire() {
            Ok(ownership) => {
                log::info!("receiver claimed");
                self.tv.ownership = Some(ownership);
                self.refusal = None;
                self.warm_up_receiver(cx);
            }
            Err(reason) => log::info!("receiver refused: {reason}"),
        }
    }

    /// The receiver became ready on the receiver step: take and start it now for the scan and the operator's list.
    fn on_receiver_ready(&mut self, cx: &mut Context<Self>) {
        if self.tv.ownership.is_none() {
            self.claim_receiver(cx);
            return;
        }
        let running = self.tv.daemon.as_ref().is_some_and(|d| d.is_running());
        if !running && !self.tv.receiver_starting {
            self.warm_up_receiver(cx);
        }
    }

    /// Reloads the stored satellites after each change.
    fn read_dishes(&mut self, cx: &mut Context<Self>) {
        tv::work(
            cx,
            || CatalogWriter::open(None).and_then(|w| w.satellites()),
            |app, read, cx| {
                let Some(setup) = app.setup.as_mut() else { return };
                match read {
                    Ok(dishes) => setup.dishes = dishes,
                    Err(e) => {
                        log::warn!("setup: satellites unreadable: {e}");
                        setup.dishes.clear();
                    }
                }
                setup.picked = None;
                setup.port = None;
                if setup.step == Step::Channels {
                    app.read_channel_step(cx);
                }
                cx.notify();
            },
        );
    }

    /// Shows a step by its English name, for screenshots. Returns false if no such step exists.
    pub(in crate::app) fn setup_show_step(&mut self, name: &str, cx: &mut Context<Self>) -> bool {
        let step = match name {
            "welcome" => Step::Welcome,
            "usage" => Step::Usage,
            "receiver" => Step::Receiver,
            "satellite" => Step::Satellite,
            "channels" => Step::Channels,
            "internet" => Step::Internet,
            "done" => Step::Done,
            _ => return false,
        };
        self.go_to_step(step, cx);
        true
    }

    fn go_to_step(&mut self, step: Step, cx: &mut Context<Self>) {
        let Some(setup) = self.setup.as_mut() else { return };
        setup.step = step;
        setup.open = None;
        setup.removing = None;
        setup.by_hand = None;
        match step {
            Step::Receiver => self.poll_receiver(cx),
            Step::Satellite => self.read_dishes(cx),
            Step::Channels => self.read_channel_step(cx),
            Step::Internet => log::info!("setup: the playlists page is not ported yet"),
            _ => {}
        }
        cx.notify();
    }

    fn setup_back(&mut self, cx: &mut Context<Self>) {
        let Some(setup) = self.setup.as_ref() else { return };
        if !setup.may_leave() {
            return;
        }
        let steps = setup.steps();
        if let Some(at) = steps.iter().position(|s| *s == setup.step).filter(|at| *at > 0) {
            self.go_to_step(steps[at - 1], cx);
        }
    }

    fn setup_next(&mut self, cx: &mut Context<Self>) {
        let Some(setup) = self.setup.as_ref() else { return };
        if !setup.next_enabled() {
            return;
        }
        let steps = setup.steps();
        match steps.iter().position(|s| *s == setup.step) {
            Some(at) if at + 1 < steps.len() => self.go_to_step(steps[at + 1], cx),
            _ => self.finish_setup(cx),
        }
    }

    fn setup_close_clicked(&mut self, cx: &mut Context<Self>) {
        if self.setup.as_ref().is_some_and(|s| s.can_close && s.may_leave()) {
            self.close_setup(cx);
        }
    }

    fn setup_key(&mut self, event: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        let Some(setup) = self.setup.as_mut() else { return };
        // While the setup is open, no window shortcut runs.
        cx.stop_propagation();
        if event.keystroke.key != "escape" {
            return;
        }
        if setup.open.take().is_some() || setup.removing.take().is_some() || setup.tkgs.confirming {
            setup.tkgs.confirming = false;
            cx.notify();
            return;
        }
        self.setup_close_clicked(cx);
    }

    fn setup_field_key(&mut self, field: Field, event: &KeyDownEvent, _: &mut Context<Self>) -> bool {
        let Some(setup) = self.setup.as_mut() else { return false };
        setup.by_hand_problem = None;
        let Some(text) = setup.field(field) else { return false };
        match field {
            Field::Name => widgets::edit_text(text, event, |_| true),
            Field::Degrees => widgets::edit_text(text, event, |ch| ch.is_ascii_digit() || ch == '.' || ch == ','),
            _ => widgets::edit_text(text, event, |ch| ch.is_ascii_digit()),
        }
    }

    /// The setup in place of the window's content while open.
    pub(super) fn setup_page(&mut self, palette: &Palette, window: &mut Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        let setup = self.setup.as_ref()?;
        let steps = setup.steps();
        let at = steps.iter().position(|s| *s == setup.step).unwrap_or(0);
        let (next_text, next_icon) = match setup.step {
            Step::Welcome => (t("Get started"), "chevron-right"),
            Step::Done => (t("Start watching"), "play"),
            _ => (t("Continue"), "chevron-right"),
        };
        let (next_enabled, may_leave, can_close) = (setup.next_enabled(), setup.may_leave(), setup.can_close);
        let names: Vec<(&str, &str)> = steps.iter().map(|step| (step_name(*step), step_hint(*step))).collect();
        let count = steps.len();
        let body_scroll = setup.body_scroll.clone();
        // Width in pixels from the last frame, as on the settings page (see its render).
        let room = f32::from(body_scroll.bounds().size.width) - PAGE_PAD - (PAGE_PAD - ui::SCROLLBAR_W);
        let page_width = if room > 0. { room.min(MAX_WIDTH) } else { MAX_WIDTH };
        let inner = page_width.min(STEP_WIDTH);
        let page = match setup.step {
            Step::Welcome => self.welcome_page(inner, palette, cx),
            Step::Usage => self.usage_page(palette, cx),
            Step::Receiver => self.receiver_page(palette, cx),
            Step::Satellite => self.satellite_page(palette, window, cx),
            Step::Channels => self.channels_page(palette, cx),
            Step::Internet => page(
                "globe",
                "Internet channels",
                "Add an M3U playlist or an Xtream Codes account. The channels and their guide are read from it.",
                widgets::panel(palette)
                    .w_full()
                    .px(px(18.))
                    .py(px(16.))
                    .flex()
                    .items_center()
                    .gap(px(14.))
                    .child(widgets::status_plate("list-plus", palette.focus, 40.))
                    .child(div().flex_1().min_w_0().child(widgets::small(
                        t("Playlists are added after the setup, in Settings, IPTV playlists."),
                        palette,
                    )))
                    .into_any_element(),
                palette,
            ),
            Step::Done => self.done_page(palette),
        };
        let weak = cx.entity().downgrade();
        let close = can_close.then(|| {
            ui::round_button("setup-close", "x", false, 32., 14., palette)
                .absolute()
                .top(px(14.))
                .right(px(16.))
                .tooltip(ui::tip(t("Close"), *palette))
                .when(!may_leave, |s| s.opacity(crate::app::ui::DISABLED))
                .on_click(move |_, _, cx| {
                    let _ = weak.update(cx, |app, cx| app.setup_close_clicked(cx));
                })
        });
        // Steps docked on the left, with the setup's progress at the bottom.
        let rail = ui::side_panel(palette)
            .w(px(RAIL_WIDTH))
            .h_full()
            .flex_none()
            .flex()
            .flex_col()
            .child(
                div()
                    .px(px(20.))
                    .pt(px(22.))
                    .pb(px(14.))
                    .flex()
                    .flex_col()
                    .gap(px(4.))
                    .child(ui::section_heading(t("Setup"), palette))
                    .child(div().text_size(px(17.)).font_weight(FontWeight::EXTRA_BOLD).child("Alptra TV")),
            )
            .child(div().px(px(8.)).child(widgets::step_list(&names, at, palette)))
            .child(div().flex_1())
            .child(
                div()
                    .px(px(20.))
                    .py(px(16.))
                    .flex()
                    .flex_col()
                    .gap(px(8.))
                    .border_t_1()
                    .border_color(glass::hairline(palette))
                    .child(
                        ui::tabular(div())
                            .text_size(px(12.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(palette.text_secondary)
                            .child(f("Step {0} of {1}", &[&(at + 1), &steps.len()])),
                    )
                    .child(ui::progress_bar(Some((at + 1) as f32 / steps.len().max(1) as f32), 3., palette)),
            );
        let footer = div()
            .flex_none()
            .flex()
            .items_center()
            .gap(px(10.))
            .px(px(PAGE_PAD))
            .py(px(14.))
            .border_t_1()
            .border_color(glass::hairline(palette))
            .when(at > 0, |s| {
                s.child(
                    widgets::button_with("setup-back", t("Back"), Kind::Ghost, Some("arrow-left"), may_leave, palette, cx, act(|app, cx| app.setup_back(cx)))
                        .min_w(px(104.)),
                )
            })
            .child(div().flex_1().flex().justify_center().child(widgets::step_dots(count, at, palette)))
            .child(
                button("setup-next", next_text, Kind::Accent, next_enabled, palette, cx, act(|app, cx| app.setup_next(cx)))
                    .min_w(px(180.))
                    .px(px(18.))
                    .child(ui::icon(next_icon, 14.)),
            );
        let content = div()
            .relative()
            .flex_1()
            .min_w_0()
            .h_full()
            .flex()
            .flex_col()
            .child(
                ui::scroll_row(
                    div()
                        .id("setup-body")
                        .flex_1()
                        .min_w_0()
                        .overflow_y_scroll()
                        .track_scroll(&body_scroll)
                        .pl(px(PAGE_PAD))
                        .pr(px(PAGE_PAD - ui::SCROLLBAR_W))
                        .pt(px(34.))
                        .pb(px(40.))
                        .child(div().w(px(page_width)).flex().justify_center().child(div().w(px(inner)).child(page))),
                    ui::scrollbar("setup-body-bar", &body_scroll, palette),
                )
                .flex_1(),
            )
            .child(footer)
            .children(close);
        Some(
            div()
                .id("setup")
                .track_focus(&self.tv.focus)
                .on_key_down(cx.listener(Self::setup_key))
                .size_full()
                .min_h_0()
                .flex()
                .child(rail)
                .child(content)
                .into_any_element(),
        )
    }

    fn welcome_page(&mut self, width: f32, palette: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let Some(setup) = self.setup.as_ref() else { return div().into_any_element() };
        let language = crate::i18n::language();
        let languages = ["Türkçe", "English", "Deutsch"];
        let country = home::shown(setup.country, setup.country_by_hand, language);
        let open = setup.open;
        let (signing_in, sync_said) = (setup.signing_in, setup.sync_said.clone());
        let toggle = |which: Open| {
            act(move |app, cx| {
                if let Some(s) = app.setup.as_mut() {
                    s.open = if s.open == Some(which) { None } else { Some(which) };
                    cx.notify();
                }
            })
        };
        const GAP: f32 = 14.;
        let inner = width;
        // The field inside its card: half the row minus the card's padding and border.
        let field_w = (inner - GAP) / 2. - 34.;
        let language_box = widgets::dropdown(
            "setup-language",
            None,
            languages[language.clamp(0, 2) as usize].to_owned(),
            languages.iter().map(|l| (*l).to_owned()).collect(),
            open == Some(Open::Language),
            field_w,
            palette,
            cx,
            toggle(Open::Language),
            pick(|app, chosen, cx| {
                if let Some(s) = app.setup.as_mut() {
                    s.open = None;
                }
                let chosen = chosen as i32;
                if chosen != crate::i18n::language() {
                    app.tv.save_setting("language", chosen);
                    crate::i18n::set_language(chosen);
                    log::info!("setup: language {chosen}");
                    if app.setup.as_ref().is_some_and(|s| !s.country_by_hand) {
                        app.keep_country(home::for_language(chosen), false, cx);
                    }
                }
                cx.notify();
            }),
        );
        let country_box = widgets::dropdown(
            "setup-country",
            None,
            home::ALL[country].name.to_owned(),
            home::ALL.iter().map(|c| c.name.to_owned()).collect(),
            open == Some(Open::Country),
            field_w,
            palette,
            cx,
            toggle(Open::Country),
            pick(|app, chosen, cx| {
                if let Some(s) = app.setup.as_mut() {
                    s.open = None;
                }
                if let Some(s) = app.setup.as_mut() {
                    s.country = Some(chosen);
                    s.country_by_hand = true;
                }
                app.keep_country(chosen, true, cx);
                cx.notify();
            }),
        );
        let white = gpui::white();
        let chip = |name: &'static str, text: &'static str| {
            div()
                .flex()
                .items_center()
                .gap(px(6.))
                .px(px(12.))
                .py(px(5.))
                .rounded_full()
                .bg(white.opacity(0.1))
                .border_1()
                .border_color(white.opacity(0.18))
                .text_size(px(12.))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(white)
                .child(ui::icon(name, 13.))
                .child(t(text))
        };
        let hero = hero_card(palette)
            .p(px(32.))
            .child(
                div()
                    .size(px(64.))
                    .rounded(px(16.))
                    .overflow_hidden()
                    .shadow(glass::glow(palette.sky.opacity(0.55), 22.))
                    .child(gpui::img(self.logo.clone()).size_full()),
            )
            .child(
                div()
                    .mt(px(20.))
                    .text_size(px(34.))
                    .line_height(px(40.))
                    .font_weight(FontWeight::EXTRA_BOLD)
                    .text_color(white)
                    .child(t("Welcome to Alptra TV")),
            )
            .child(div().mt(px(8.)).max_w(px(520.)).text_size(px(15.)).line_height(px(23.)).text_color(white.opacity(0.8)).child(
                t("Television from the dish and from the internet, in one window. A few steps and the channels are ready."),
            ))
            .child(
                div()
                    .mt(px(18.))
                    .flex()
                    .flex_wrap()
                    .gap(px(8.))
                    .child(chip("satellite-dish", "Satellite"))
                    .child(chip("globe", "Internet"))
                    .child(chip("calendar", "Guide"))
                    .child(chip("record-dot", "Recording"))
                    .child(chip("layout-grid", "Multi-view")),
            );
        let label = |name: &'static str, text: &'static str| {
            div()
                .flex()
                .items_center()
                .gap(px(10.))
                .text_size(px(13.))
                .font_weight(FontWeight::BOLD)
                .text_color(palette.text_secondary)
                .child(
                    div()
                        .size(px(28.))
                        .flex_none()
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded(px(8.))
                        .bg(glass::tint(palette))
                        .text_color(palette.sky)
                        .child(ui::icon(name, 14.)),
                )
                .child(t(text))
        };
        let choice = |head: gpui::Div, field: gpui::Div, under: Option<gpui::Div>| {
            widgets::panel(palette).flex_1().min_w_0().p(px(16.)).flex().flex_col().gap(px(12.)).child(head).child(field).children(under)
        };
        let choices = div()
            .w_full()
            .flex()
            .gap(px(GAP))
            .child(choice(label("globe", "Interface language"), language_box, None))
            .child(choice(
                label("home", "Country"),
                country_box,
                Some(div().text_size(px(12.)).text_color(palette.text_tertiary).child(t(
                    "The clock, the internet channels preferred and the satellite offered follow the country.",
                ))),
            ));
        let sync = widgets::panel(palette)
            .w_full()
            .bg(glass::lit(palette))
            .border_color(glass::lit_edge(palette))
            .px(px(18.))
            .py(px(14.))
            .flex()
            .items_center()
            .gap(px(14.))
            .child(widgets::status_plate("cloud", palette.focus, 36.))
            .child(div().flex_1().min_w_0().child(widgets::small(
                sync_said.unwrap_or_else(|| {
                    t("Already watching on another device? Sign in to bring its playlists, favourites and where you left off.").to_owned()
                }),
                palette,
            )))
            .child(
                div()
                    .id("setup-sync")
                    .flex_none()
                    .h(px(36.))
                    .px(px(16.))
                    .flex()
                    .items_center()
                    .rounded(px(9.))
                    .bg(white)
                    .cursor_pointer()
                    .hover(|s| s.opacity(0.9))
                    .text_size(px(13.))
                    .font_weight(FontWeight::BOLD)
                    .text_color(gpui::rgb(0x1a2050))
                    .child(if signing_in { t("Waiting for the browser...") } else { t("Sign in with Google") })
                    .on_click(cx.listener(|app, _, _, cx| app.sign_in_from_setup(cx))),
            );
        div()
            .w_full()
            .flex()
            .flex_col()
            .gap(px(GAP))
            .child(hero)
            .child(choices)
            .child(sync)
            .into_any_element()
    }

    fn usage_page(&mut self, palette: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let Some(setup) = self.setup.as_ref() else { return div().into_any_element() };
        let chosen = setup.usage;
        let choices = [
            (
                Usage::SATELLITE,
                "satellite-dish",
                "Satellite",
                "From the dish, through the USB satellite receiver. The channels come from the operator's list or a search.",
            ),
            (
                Usage::INTERNET,
                "globe",
                "Internet (IPTV)",
                "From M3U playlists or an Xtream Codes account. No dish and no receiver needed.",
            ),
            (
                Usage::BOTH,
                "layers",
                "Satellite and internet",
                "Both lists, and a mixed one that goes over the internet when the dish cannot give a channel.",
            ),
        ];
        let cards = div().mt(px(8.)).flex().gap(px(14.)).children(choices.into_iter().enumerate().map(
            |(i, (usage, name, title, text))| {
                widgets::choice_card(
                    ("setup-usage", i),
                    name,
                    24.,
                    t(title),
                    t(text),
                    chosen == usage,
                    true,
                    palette,
                    cx,
                    act(move |app, cx| {
                        if let Some(s) = app.setup.as_mut() {
                            s.usage = usage;
                            cx.notify();
                        }
                    }),
                )
            },
        ));
        let body = div().flex().flex_col().gap(px(14.)).child(cards).child(receiver::supported_card(palette));
        page(
            "layers",
            "How will you watch?",
            "What is not used stays out of the way. It can be changed later in Settings, General.",
            body.into_any_element(),
            palette,
        )
    }

    fn done_page(&mut self, palette: &Palette) -> AnyElement {
        let Some(setup) = self.setup.as_ref() else { return div().into_any_element() };
        let usage = setup.usage;
        let (satellite, internet) = (self.tv.lists.satellite.len(), self.tv.lists.iptv.len());
        let shown = if usage.satellite() { satellite } else { 0 } + if usage.internet() { internet } else { 0 };
        let counts = div()
            .w_full()
            .max_w(px(560.))
            .flex()
            .gap(px(12.))
            .when(usage.satellite(), |s| s.child(widgets::stat(satellite.to_string(), t("Satellite channels"), palette)))
            .when(usage.internet(), |s| s.child(widgets::stat(internet.to_string(), t("Internet channels"), palette)));
        let white = gpui::white();
        let card = hero_card(palette)
            .px(px(32.))
            .py(px(36.))
            .flex()
            .flex_col()
            .items_center()
            .gap(px(12.))
            .child(widgets::status_plate("check", ui::success(palette), 72.).bg(gpui::black().opacity(0.25)).mb(px(6.)))
            .child(div().text_size(px(32.)).font_weight(FontWeight::EXTRA_BOLD).text_color(white).child(t("Ready")))
            .child(
                div()
                    .max_w(px(520.))
                    .text_size(px(15.))
                    .text_center()
                    .text_color(white.opacity(0.8))
                    .child(t("Everything chosen here can be changed later in Settings.")),
            )
            .child(counts.mt(px(14.)));
        div()
            .flex()
            .flex_col()
            .gap(px(14.))
            .child(card)
            .when(shown == 0, |s| {
                s.child(info_bar(
                    t("No channel yet. The list stays empty until a search finds channels or a playlist is read; both can be done later in Settings."),
                    Severity::Warning,
                    palette,
                ))
            })
            .into_any_element()
    }
}

/// Maximum width of the content area.
const MAX_WIDTH: f32 = 880.;
/// Width a step is drawn at, centred in the content area.
const STEP_WIDTH: f32 = 780.;
/// The side panel with the steps.
const RAIL_WIDTH: f32 = ui::SIDE_PANEL_W;
/// Padding around a step's content and the footer.
const PAGE_PAD: f32 = 44.;

/// A step's short name in the step list.
fn step_name(step: Step) -> &'static str {
    match step {
        Step::Welcome => t("Welcome"),
        Step::Usage => t("Usage"),
        Step::Receiver => t("Receiver"),
        Step::Satellite => t("Satellite"),
        Step::Channels => t("Channels"),
        Step::Internet => t("Internet"),
        Step::Done => t("Ready"),
    }
}

/// What a step is for, shown under its name.
fn step_hint(step: Step) -> &'static str {
    match step {
        Step::Welcome => t("Language and country"),
        Step::Usage => t("Satellite, internet or both"),
        Step::Receiver => t("The USB receiver"),
        Step::Satellite => t("Dish and LNB"),
        Step::Channels => t("TKGS or a search"),
        Step::Internet => t("M3U or Xtream"),
        Step::Done => t("Start watching"),
    }
}

/// A step: its title, a smaller subtitle under it on the welcome card, and its body.
fn page(glyph: &'static str, title: &'static str, subtitle: &'static str, body: AnyElement, palette: &Palette) -> AnyElement {
    let white = gpui::white();
    let header = hero_card(palette)
        .px(px(26.))
        .py(px(22.))
        .flex()
        .items_center()
        .gap(px(18.))
        .child(
            div()
                .size(px(52.))
                .flex_none()
                .flex()
                .items_center()
                .justify_center()
                .rounded(px(14.))
                .bg(white.opacity(0.12))
                .border_1()
                .border_color(white.opacity(0.2))
                .text_color(white)
                .child(ui::icon(glyph, 24.)),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_col()
                .gap(px(4.))
                .child(div().text_size(px(26.)).line_height(px(32.)).font_weight(FontWeight::EXTRA_BOLD).text_color(white).child(t(title)))
                .child(div().text_size(px(14.)).line_height(px(21.)).text_color(white.opacity(0.8)).child(t(subtitle))),
        );
    div().flex().flex_col().gap(px(16.)).child(header).child(body).into_any_element()
}

fn hero_card(palette: &Palette) -> gpui::Div {
    ui::hero_card(palette)
}
