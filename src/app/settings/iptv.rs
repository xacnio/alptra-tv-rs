//! IPTV playlists, their groups and hidden channels. Changes here affect iptv.db and the IPTV list only.

use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::sync::atomic::AtomicBool;

use alptra_engine::iptv::store::{IptvKeys, IptvStore};
use alptra_engine::iptv::{
    refresher, xtream, IptvChannel, IptvGroup, IptvMove, IptvProgress, IptvRefreshResult, IptvSource, IptvSourceKind,
};
use chrono::{DateTime, Local, Utc};
use futures::StreamExt;
use gpui::{div, prelude::*, px, AnyElement, Context, Div, FontWeight, SharedString, Window};

use super::widgets::{self, ComboItem, DialogButton, Severity};
use super::{Dialog, DialogBody, DialogContent, SettingsEvent, SettingsView, IPTV_CHANGED_KEY, IPTV_GROUP};
use crate::app::text_input::TextInputEvent;
use crate::app::ui::{self, critical};
use crate::app::{rows, tv};
use crate::i18n::{culture, f, t, t_owned};
use crate::theme::Palette;

/// In iptv.db: 0 never, 1 at every start, 2 once a day.
const AUTO_UPDATE_KEY: &str = "auto_update";
/// Hidden channels listed by name; the rest are only counted.
const HIDDEN_LISTED: usize = 300;
const EDIT_INPUTS: [&str; 5] = ["iptv-edit-address", "iptv-edit-user", "iptv-edit-password", "iptv-edit-name", "iptv-edit-guide"];
const GROUP_FILTER_INPUT: &str = "iptv-group-filter";

/// Playlist reader messages, matched by prefix; any value after the prefix is kept as is.
const IPTV_MESSAGES: [&str; 38] = [
    "This playlist is already being updated.",
    "This playlist no longer exists.",
    "The playlist has no live channels.",
    "This is not an M3U playlist.",
    "This is not an XMLTV guide.",
    "The server did not answer as an Xtream Codes server.",
    "The user name or password was not accepted.",
    "The account is not active",
    "The account has expired",
    "The server sent no channel list.",
    "The server refused the request",
    "The server did not answer in time.",
    "The address could not be reached",
    "The file was not found.",
    "The address is not valid.",
    "The guide is not valid XML",
    "The Kick channel address is not valid.",
    "The Kick channel was not found.",
    "Kick refused the request",
    "Kick did not return channel information.",
    "Kick refused the stream playlist",
    "Kick refused a stream segment",
    "Kick did not return a stream playlist.",
    "The Twitch channel address is not valid.",
    "The Twitch channel was not found.",
    "YouTube did not return the playlist.",
    "YouTube did not return the video.",
    "YouTube is limiting requests from this connection. Try again later.",
    "YouTube is limiting requests from this connection. Sign in to YouTube in IPTV settings.",
    "YouTube did not accept the saved sign-in. Update it in IPTV settings.",
    "The YouTube playlist has no video that can be played.",
    "yt-dlp was not found.",
    "yt-dlp could not be started.",
    "Twitch refused the request",
    "Twitch did not return channel information.",
    "Twitch refused the stream playlist",
    "Twitch refused a stream segment",
    "Twitch did not return a stream playlist.",
];

#[derive(Default)]
pub struct IptvState {
    loaded: bool,
    sources: Vec<IptvSource>,
    /// Sources being read elsewhere in the program when the page loaded.
    refreshing: HashSet<i64>,
    auto_update: i32,
    preferred: String,
    guessed: String,
    countries: Vec<String>,
    /// Progress of each playlist being read here.
    working: HashMap<i64, Working>,
    /// Result of the last update, until the page is left.
    saying: Option<(String, Severity)>,
    groups: Vec<IptvGroup>,
    group_filter: String,
    hidden_groups: Vec<IptvGroup>,
    hidden_channels: Vec<IptvChannel>,
    hidden_count: usize,
    edit: Option<SourceEdit>,
    /// Filtered groups as indexes into `groups`, with the filter and language they were computed for.
    found_groups: Option<(String, i32, usize, Rc<Vec<usize>>)>,
    /// Row positions of the long lists from the last layout, so off-screen rows can be placeholders.
    group_places: ui::RowPlaces,
    hidden_group_places: ui::RowPlaces,
}

struct Working {
    text: String,
    fraction: Option<f32>,
}

/// Playlist dialog state besides its text fields.
struct SourceEdit {
    existing: Option<IptvSource>,
    kind: IptvSourceKind,
    single: bool,
    problem: Option<&'static str>,
}

/// What these pages load from iptv.db.
#[derive(Default)]
struct IptvRead {
    sources: Vec<IptvSource>,
    refreshing: HashSet<i64>,
    auto_update: i32,
    preferred: String,
    guessed: String,
    countries: Vec<String>,
    groups: Vec<IptvGroup>,
    hidden_channels: Vec<IptvChannel>,
    hidden_count: usize,
}

enum RefreshNews {
    Step(IptvProgress),
    Done(Result<IptvRefreshResult, String>),
}

fn read_iptv(page: &'static str) -> anyhow::Result<IptvRead> {
    let store = IptvStore::open(None)?;
    let mut read = IptvRead::default();
    match page {
        IPTV_GROUP => {
            read.sources = store.sources()?.into_iter().filter(|s| s.kind != IptvSourceKind::Manual).collect();
            read.refreshing = read.sources.iter().map(|s| s.id).filter(|id| refresher::is_refreshing(*id)).collect();
            read.auto_update = store.get_int(AUTO_UPDATE_KEY, 2)?;
            read.preferred = store.get_text(IptvKeys::PREFERRED_COUNTRY, "")?;
            read.guessed = store.get_text(IptvKeys::GUESSED_COUNTRY, "")?;
            read.countries = countries_by_count(store.channels()?.iter().map(IptvChannel::country));
        }
        super::IPTV_HIDDEN_GROUP => {
            read.groups = store.groups()?.into_iter().filter(|g| g.hidden).collect();
            let hidden: Vec<IptvChannel> = store.channels()?.into_iter().filter(|c| c.hidden).collect();
            read.hidden_count = hidden.len();
            read.hidden_channels = hidden.into_iter().take(HIDDEN_LISTED).collect();
        }
        _ => read.groups = store.groups()?,
    }
    Ok(read)
}

impl SettingsView {
    pub(super) fn enter_iptv(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        self.iptv.saying = None;
        self.iptv.loaded = false;
        self.load_iptv(cx);
    }

    fn load_iptv(&mut self, cx: &mut Context<Self>) {
        let page = self.group();
        self.work(
            cx,
            move || read_iptv(page),
            move |view, read, cx| {
                if view.group() != page {
                    return;
                }
                match read {
                    Ok(read) => {
                        let state = &mut view.iptv;
                        state.sources = read.sources;
                        state.refreshing = read.refreshing;
                        state.auto_update = read.auto_update;
                        state.preferred = read.preferred;
                        state.guessed = read.guessed;
                        state.countries = read.countries;
                        if page == super::IPTV_HIDDEN_GROUP {
                            state.hidden_groups = read.groups;
                        } else {
                            state.groups = read.groups;
                            state.found_groups = None;
                        }
                        state.hidden_channels = read.hidden_channels;
                        state.hidden_count = read.hidden_count;
                        state.loaded = true;
                    }
                    Err(e) => log::warn!("settings: iptv store could not be read: {e}"),
                }
                cx.notify();
            },
        );
    }

    /// iptv.db changed: the window rebuilds its list and the page reloads.
    fn iptv_changed(&mut self, cx: &mut Context<Self>) {
        cx.emit(SettingsEvent::Changed(IPTV_CHANGED_KEY));
        self.load_iptv(cx);
    }

    // --- playlists ---

    pub(super) fn render_iptv(&mut self, palette: &Palette, _: &mut Window, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let mut out = widgets::Cards::new(palette);
        out.push(widgets::note(
            t("Internet channels are a list of their own, kept apart from the satellite's. Switch between the two at the top of the channel list."),
            palette,
        ));
        if let Some((text, severity)) = &self.iptv.saying {
            out.push(widgets::info_bar(*severity, None, text.clone(), palette).into_any_element());
        }

        out.heading(t("Playlists"));
        if self.iptv.loaded && self.iptv.sources.is_empty() {
            out.push(widgets::note(t("No playlist has been added yet."), palette).into_any_element());
        }
        for (index, source) in self.iptv.sources.clone().into_iter().enumerate() {
            out.row(self.source_row(index, source, palette, cx));
        }

        out.heading(t("Add a playlist"));
        let adds = [
            (
                IptvSourceKind::M3u,
                "M3U playlist",
                "A link to an .m3u or .m3u8 list, or the path of one on this computer. The guide the list names is read with it.",
            ),
            (
                IptvSourceKind::Xtream,
                "Xtream Codes",
                "The server address, user name and password the provider gave. Live channels and the guide are read from the server.",
            ),
        ];
        for (index, (kind, title, text)) in adds.into_iter().enumerate() {
            let add = widgets::button(("iptv-add", index), t("Add..."), true, palette, cx, move |view, _, cx| {
                view.edit_source(None, kind, cx)
            });
            out.row(widgets::item(widgets::label(t(title), t(text), palette), add));
        }

        out.heading(t("Updates"));
        let items: Vec<ComboItem> = ["Never by itself", "At every start", "Once a day"].iter().map(|n| t(n).into()).collect();
        let at = usize::try_from(self.iptv.auto_update).ok().filter(|at| *at < items.len());
        let choice = widgets::combo(self, "iptv-auto-update", items, at, 220., self.iptv.loaded, palette, cx, |view, at, _, cx| {
            view.iptv.auto_update = at as i32;
            cx.notify();
            view.work(cx, move || IptvStore::open(None)?.set_int(AUTO_UPDATE_KEY, at as i32), |_, saved, _| {
                if let Err(e) = saved {
                    log::warn!("settings: iptv auto update not saved: {e}");
                }
            });
        });
        out.row(
            widgets::entry(
                widgets::label(
                    t("Update playlists and guide"),
                    t("Channels and programmes change at the provider. They are read again after the application starts, as often as chosen here; Update on a playlist reads it at once."),
                    palette,
                ),
                choice,
                palette,
            )
            .into_any_element(),
        );

        // Automatic first, then the playlists' countries by channel count;
        // a previously chosen one that is gone stays listed.
        let mut countries = self.iptv.countries.clone();
        let preferred = self.iptv.preferred.clone();
        if !preferred.is_empty() && !countries.contains(&preferred) {
            countries.insert(0, preferred.clone());
        }
        let mut items: Vec<ComboItem> = vec![if self.iptv.guessed.is_empty() {
            t("Automatic").into()
        } else {
            f("Automatic ({0})", &[&country_name(&self.iptv.guessed)]).into()
        }];
        items.extend(countries.iter().map(|code| ComboItem::new(country_name(code))));
        let at = if preferred.is_empty() { 0 } else { countries.iter().position(|c| *c == preferred).map_or(0, |i| i + 1) };
        out.heading(t("All channels"));
        let choice = widgets::combo(self, "iptv-country", items, Some(at), 220., self.iptv.loaded, palette, cx, move |view, at, _, cx| {
            let code = if at == 0 { String::new() } else { countries.get(at - 1).cloned().unwrap_or_default() };
            view.iptv.preferred = code.clone();
            cx.notify();
            view.work(cx, move || IptvStore::open(None)?.set_text(IptvKeys::PREFERRED_COUNTRY, &code), |view, saved, cx| {
                match saved {
                    Ok(()) => cx.emit(SettingsEvent::Changed(IPTV_CHANGED_KEY)),
                    Err(e) => log::warn!("settings: preferred country not saved: {e}"),
                }
                view.load_iptv(cx);
            });
        });
        out.row(
            widgets::entry(
                widgets::label(
                    t("Preferred country"),
                    t("Where a satellite channel is on the playlists more than once, the one filed under this country is its internet source. Automatic takes the country whose channels share the most names with the satellite list."),
                    palette,
                ),
                choice,
                palette,
            )
            .into_any_element(),
        );
        out.finish()
    }

    fn source_row(&mut self, index: usize, source: IptvSource, palette: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let kind = t(if source.kind == IptvSourceKind::Xtream { "Xtream Codes" } else { "M3U playlist" });
        let mut label = div()
            .flex()
            .flex_col()
            .gap(px(2.))
            .child(div().text_size(px(14.)).font_weight(FontWeight::SEMIBOLD).truncate().child(source.name.clone()))
            .child(widgets::line(
                f("{0} · {1} channels · {2} programmes in the guide", &[&kind, &source.channels, &source.programmes]),
                palette,
            ))
            .child(widgets::line(
                match source.updated_utc {
                    Some(updated) => f("Updated {0}", &[&general_date(updated)]),
                    None => t("Not read yet").to_owned(),
                },
                palette,
            ))
            .child(widgets::line(
                t(if source.single_connection { "One connection at a time" } else { "Multiple connections allowed" }),
                palette,
            ));
        if !source.last_error.is_empty() {
            label = label.child(widgets::line(iptv_text(&source.last_error), palette).text_color(critical(palette)));
        }

        let working = self.iptv.working.get(&source.id);
        let side = if working.is_some() || self.iptv.refreshing.contains(&source.id) {
            let text = working.map_or_else(|| t("Updating...").to_owned(), |w| w.text.clone());
            let fraction = working.and_then(|w| w.fraction);
            div()
                .w(px(260.))
                .flex()
                .flex_col()
                .gap(px(6.))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(10.))
                        .child(widgets::progress_ring(SharedString::from(format!("iptv-ring-{}", source.id)), palette))
                        .child(div().text_size(px(14.)).child(text)),
                )
                .child(widgets::progress_bar(SharedString::from(format!("iptv-bar-{}", source.id)), fraction, palette))
                .into_any_element()
        } else {
            let id = source.id;
            let (edited, deleted) = (source.clone(), source.clone());
            div()
                .flex()
                .gap(px(6.))
                .child(widgets::button(("iptv-update", index), t("Update"), true, palette, cx, move |view, _, cx| {
                    view.refresh_source(id, cx)
                }))
                .child(widgets::icon_button(("iptv-edit", index), "pencil", t("Edit"), true, palette, cx, move |view, _, cx| {
                    view.edit_source(Some(edited.clone()), edited.kind, cx)
                }))
                .child(widgets::icon_button(("iptv-delete", index), "trash", t("Delete"), true, palette, cx, move |view, _, cx| {
                    view.delete_source(deleted.clone(), cx)
                }))
                .into_any_element()
        };
        widgets::item(label, side).into_any_element()
    }

    /// Re-reads a playlist, with progress on its row and the result over the page.
    fn refresh_source(&mut self, id: i64, cx: &mut Context<Self>) {
        if self.iptv.working.contains_key(&id) {
            return;
        }
        self.iptv.working.insert(id, Working { text: t("Updating...").to_owned(), fraction: None });
        cx.notify();

        let (news, mut heard) = futures::channel::mpsc::unbounded();
        let finished = tv::blocking(move || {
            let steps = news.clone();
            let report = move |step: IptvProgress| {
                let _ = steps.unbounded_send(RefreshNews::Step(step));
            };
            let result = refresher::refresh(id, Some(&report), None, &AtomicBool::new(false)).map_err(|e| e.to_string());
            let _ = news.unbounded_send(RefreshNews::Done(result));
        });
        let host = self.host.clone();
        cx.spawn(async move |this, cx| {
            while let Some(news) = heard.next().await {
                let done = matches!(news, RefreshNews::Done(_));
                let _ = this.update(cx, |view, cx| match news {
                    RefreshNews::Step(step) => {
                        let Some(working) = view.iptv.working.get_mut(&id) else { return };
                        working.text = if step.total > 0 {
                            f(&step.stage, &[&step.count, &step.total])
                        } else {
                            f(&step.stage, &[&step.count])
                        };
                        working.fraction = (step.total > 0).then(|| (step.count.min(step.total) as f32) / step.total as f32);
                        cx.notify();
                    }
                    RefreshNews::Done(result) => view.refresh_done(id, result, cx),
                });
                // The page may have closed meanwhile: the window reloads its lists anyway.
                if done {
                    let _ = host.update(cx, |app, cx| {
                        app.reload_lists(None, cx);
                        app.vod_lists_refreshed(cx);
                    });
                    break;
                }
            }
            finished.await;
        })
        .detach();
    }

    fn refresh_done(&mut self, id: i64, result: Result<IptvRefreshResult, String>, cx: &mut Context<Self>) {
        self.iptv.working.remove(&id);
        self.iptv.saying = Some(match result {
            Err(e) => {
                log::warn!("iptv source {id}: refresh failed: {e}");
                (f("The playlist could not be read: {0}", &[&iptv_text(&e)]), Severity::Error)
            }
            Ok(result) => {
                log::info!(
                    "iptv source {id}: {} channels, {} programmes, error '{}', guide error '{}'",
                    result.channels,
                    result.programmes,
                    result.error.as_deref().unwrap_or_default(),
                    result.guide_error.as_deref().unwrap_or_default()
                );
                match (result.error, result.guide_error) {
                    (Some(error), _) => (f("The playlist could not be read: {0}", &[&iptv_text(&error)]), Severity::Error),
                    (None, Some(guide)) => (
                        f("{0} channels were read, but the guide could not be: {1}", &[&result.channels, &iptv_text(&guide)]),
                        Severity::Warning,
                    ),
                    (None, None) => (
                        f("{0} channels and {1} programmes were read.", &[&result.channels, &result.programmes]),
                        Severity::Success,
                    ),
                }
            }
        });
        if self.group() == IPTV_GROUP {
            self.load_iptv(cx);
        }
        cx.notify();
    }

    fn edit_source(&mut self, existing: Option<IptvSource>, kind: IptvSourceKind, cx: &mut Context<Self>) {
        if self.dialog.is_some() {
            return;
        }
        for id in EDIT_INPUTS {
            self.drop_input(id);
        }
        let single = existing.as_ref().is_none_or(|s| s.single_connection);
        self.iptv.edit = Some(SourceEdit { existing, kind, single, problem: None });
        let dialog = self.source_dialog();
        self.open_dialog(dialog, cx);
    }

    fn source_dialog(&self) -> Dialog {
        let (adding, xtream) =
            self.iptv.edit.as_ref().map_or((true, false), |e| (e.existing.is_none(), e.kind == IptvSourceKind::Xtream));
        let content: DialogContent = Rc::new(|view, palette, window, cx| view.source_dialog_body(palette, window, cx));
        Dialog {
            title: t(if !adding {
                "Edit playlist"
            } else if xtream {
                "Add an Xtream Codes account"
            } else {
                "Add an M3U playlist"
            })
            .to_owned(),
            body: DialogBody::Custom(content),
            primary: Some(t(if adding { "Add" } else { "Save" }).to_owned()),
            secondary: None,
            close: Some(t("Cancel").to_owned()),
            default: DialogButton::Primary,
            primary_enabled: true,
            width: 480.,
            answer: Rc::new(|view, button, _, cx| {
                if button == DialogButton::Primary {
                    view.save_source(cx);
                } else {
                    view.iptv.edit = None;
                }
            }),
        }
    }

    fn source_dialog_body(&mut self, palette: &Palette, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let Some(edit) = self.iptv.edit.as_ref() else { return div().into_any_element() };
        let xtream = edit.kind == IptvSourceKind::Xtream;
        let existing = edit.existing.clone();
        let (single, problem) = (edit.single, edit.problem);
        let (url, user, password, name, guide) = existing
            .map(|s| (s.url, s.username, s.password, s.name, s.epg_url))
            .unwrap_or_default();

        let mut body = div().flex().flex_col().gap(px(12.));
        body = body.child(self.edit_field(
            EDIT_INPUTS[0],
            t(if xtream { "Server address" } else { "Playlist address" }),
            url,
            if xtream { "http://example.com:8080" } else { "http://example.com/playlist.m3u" },
            false,
            palette,
            window,
            cx,
        ));
        if xtream {
            body = body
                .child(self.edit_field(EDIT_INPUTS[1], t("User name"), user, "", false, palette, window, cx))
                .child(self.edit_field(EDIT_INPUTS[2], t("Password"), password, "", true, palette, window, cx));
        }
        body = body
            .child(self.edit_field(EDIT_INPUTS[3], t("Name"), name, t("Taken from the address"), false, palette, window, cx))
            .child(self.edit_field(
                EDIT_INPUTS[4],
                t("Guide address (XMLTV, optional)"),
                guide,
                t(if xtream { "Taken from the server" } else { "Taken from the playlist" }),
                false,
                palette,
                window,
                cx,
            ))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(6.))
                    .child(div().text_size(px(14.)).child(t("One connection at a time")))
                    .child(widgets::toggle("iptv-edit-single", single, true, palette, cx, |view, on, _, cx| {
                        if let Some(edit) = view.iptv.edit.as_mut() {
                            edit.single = on;
                        }
                        cx.notify();
                    })),
            )
            .child(div().text_size(px(14.)).opacity(0.8).child(t(
                "Before opening a VOD item from this playlist, or returning from it to live TV, its preceding VOD stream is closed first. Live TV channels change directly. Turn this on when the provider permits only one simultaneous stream.",
            )));
        if let Some(problem) = problem {
            body = body.child(div().text_size(px(14.)).text_color(critical(palette)).child(problem));
        }
        body.into_any_element()
    }

    #[allow(clippy::too_many_arguments)]
    fn edit_field(
        &mut self,
        id: &'static str,
        header: &str,
        text: String,
        placeholder: &'static str,
        masked: bool,
        palette: &Palette,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let input = self.input(
            id,
            window,
            cx,
            move |input| {
                let input = input.with_text(text).with_placeholder(placeholder);
                if masked { input.masked() } else { input }
            },
            |_, _, _, _, _| {},
        );
        div()
            .flex()
            .flex_col()
            .gap(px(6.))
            .child(div().text_size(px(14.)).child(header.to_owned()))
            .child(widgets::field(&input, palette, window, cx))
    }

    fn save_source(&mut self, cx: &mut Context<Self>) {
        let Some(edit) = self.iptv.edit.as_mut() else { return };
        let xtream = edit.kind == IptvSourceKind::Xtream;
        let read = |id: &str| self.existing_input(id).map(|e| e.read(cx).text().to_owned()).unwrap_or_default();
        let [address, user, password, name, guide] = EDIT_INPUTS.map(read);
        let Some(edit) = self.iptv.edit.as_mut() else { return };

        let wrong = if address.trim().is_empty() {
            Some(t(if xtream { "Enter the server address." } else { "Enter the playlist address." }))
        } else if xtream && (user.trim().is_empty() || password.is_empty()) {
            Some(t("Enter the user name and the password."))
        } else {
            None
        };
        if wrong.is_some() {
            edit.problem = wrong;
            let dialog = self.source_dialog();
            self.open_dialog(dialog, cx);
            return;
        }

        let Some(edit) = self.iptv.edit.take() else { return };
        let url = if xtream { xtream::normalise_server(&address) } else { address.trim().to_owned() };
        let name = match name.trim() {
            "" => name_from_address(&url),
            given => given.to_owned(),
        };
        let mut source = IptvSource::new(
            edit.existing.as_ref().map_or(0, |s| s.id),
            edit.kind,
            &name,
            &url,
            if xtream { user.trim() } else { "" },
            if xtream { &password } else { "" },
            guide.trim(),
        );
        source.single_connection = edit.single;
        for id in EDIT_INPUTS {
            self.drop_input(id);
        }

        // A new name does not change what the provider sends, so the list is not re-read.
        let read = edit.existing.as_ref().is_none_or(|e| {
            e.url != source.url || e.username != source.username || e.password != source.password || e.epg_url != source.epg_url
        });
        let existing = edit.existing.map(|e| e.id);
        self.work(
            cx,
            move || -> anyhow::Result<i64> {
                let store = IptvStore::open(None)?;
                match existing {
                    None => store.add_source(&source),
                    Some(id) => store.update_source(&source).map(|()| id),
                }
            },
            move |view, saved, cx| match saved {
                Ok(id) if read => {
                    view.load_iptv(cx);
                    view.refresh_source(id, cx);
                }
                Ok(_) => view.iptv_changed(cx),
                Err(e) => log::warn!("settings: playlist not saved: {e}"),
            },
        );
    }

    fn delete_source(&mut self, source: IptvSource, cx: &mut Context<Self>) {
        if self.dialog.is_some() {
            return;
        }
        let id = source.id;
        let dialog = Dialog::ask(
            f("Delete the playlist {0}?", &[&source.name]),
            t("Its channels, favourites and guide go with it. The satellite list is not touched."),
            t("Delete"),
            move |view, button, _, cx| {
                if button != DialogButton::Primary {
                    return;
                }
                view.work(
                    cx,
                    move || -> anyhow::Result<bool> {
                        if refresher::is_refreshing(id) {
                            return Ok(false);
                        }
                        IptvStore::open(None)?.delete_source(id)?;
                        Ok(true)
                    },
                    move |view, deleted, cx| match deleted {
                        Ok(true) => {
                            log::info!("iptv source {id} deleted");
                            view.iptv_changed(cx);
                        }
                        Ok(false) => {}
                        Err(e) => log::warn!("settings: playlist {id} not deleted: {e}"),
                    },
                );
            },
        );
        self.open_dialog(dialog, cx);
    }

    // --- groups ---

    pub(super) fn render_iptv_groups(&mut self, palette: &Palette, window: &mut Window, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let mut out = widgets::Cards::new(palette);
        out.push(widgets::note(
            t("The playlists' groups, in the order the IPTV list shows them. Hidden groups and their channels leave the list; groups a playlist adds later come in shown, at the end."),
            palette,
        ));

        let filter = self.iptv.group_filter.clone();
        let search = self.text_box(
            GROUP_FILTER_INPUT,
            280.,
            palette,
            window,
            cx,
            move |input| input.with_text(filter).with_placeholder(t("Filter groups")),
            |view, entity, event, _, cx| {
                if matches!(event, TextInputEvent::Changed) {
                    view.iptv.group_filter = entity.read(cx).text().to_owned();
                    cx.notify();
                }
            },
        );
        out.push(
            div()
                .mb(px(8.))
                .flex()
                .items_center()
                .gap(px(8.))
                .child(search)
                .child(widgets::button("iptv-groups-hide", t("Hide these"), true, palette, cx, |view, _, cx| {
                    view.set_filtered_groups_hidden(true, cx)
                }))
                .child(widgets::button("iptv-groups-show", t("Show these"), true, palette, cx, |view, _, cx| {
                    view.set_filtered_groups_hidden(false, cx)
                }))
                .into_any_element(),
        );

        if !self.iptv.loaded {
            return out.finish();
        }
        let found = self.found_iptv_groups();
        if found.is_empty() {
            let empty = if self.iptv.group_filter.trim().is_empty() { "No playlist has been added yet." } else { "No group matches." };
            out.push(widgets::note(t(empty), palette).into_any_element());
            return out.finish();
        }
        let several = found.iter().map(|&i| self.iptv.groups[i].source_id).collect::<HashSet<_>>().len() > 1;
        // A playlist can have a thousand groups: only rows near the viewport are built.
        out.measure(&self.iptv.group_places, &self.scroll);
        for (index, &at) in found.iter().enumerate() {
            if !out.row_far() {
                let group = self.iptv.groups[at].clone();
                out.row(self.group_row(index, group, several, palette, cx));
            }
        }
        out.finish()
    }

    /// Groups passing the filter, as indexes into the page's groups; cached while the filter, language and
    /// groups are unchanged.
    fn found_iptv_groups(&mut self) -> Rc<Vec<usize>> {
        let filter = self.iptv.group_filter.trim().to_lowercase();
        let language = crate::i18n::language();
        let groups = self.iptv.groups.len();
        if let Some((for_filter, for_language, for_groups, found)) = &self.iptv.found_groups {
            if *for_filter == filter && *for_language == language && *for_groups == groups {
                return found.clone();
            }
        }
        let found: Rc<Vec<usize>> = Rc::new(
            self.iptv
                .groups
                .iter()
                .enumerate()
                .filter(|(_, g)| {
                    filter.is_empty() || g.title.to_lowercase().contains(&filter) || group_title(&g.title).to_lowercase().contains(&filter)
                })
                .map(|(i, _)| i)
                .collect(),
        );
        self.iptv.found_groups = Some((filter, language, groups, found.clone()));
        found
    }

    fn filtered_iptv_groups(&mut self) -> Vec<IptvGroup> {
        self.found_iptv_groups().iter().map(|&i| self.iptv.groups[i].clone()).collect()
    }

    fn group_row(&mut self, index: usize, group: IptvGroup, several: bool, palette: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let title = if several {
            format!("{}  ·  {}", group_title(&group.title), group.source_name)
        } else {
            group_title(&group.title)
        };
        let label = div()
            .flex()
            .flex_col()
            .gap(px(2.))
            .child(div().text_size(px(14.)).truncate().child(title))
            .child(widgets::line(group_line(group.channels, group.hidden), palette));

        let moves = [(IptvMove::Top, "arrow-up-to-line", "Move to the top"), (IptvMove::Up, "chevron-up", "Move up"), (IptvMove::Down, "chevron-down", "Move down")];
        let mut side = div().flex().items_center().gap(px(4.));
        for (at, (how, glyph, tip)) in moves.into_iter().enumerate() {
            let moved = group.clone();
            side = side.child(widgets::icon_button(
                SharedString::from(format!("iptv-group-move-{index}-{at}")),
                glyph,
                t(tip),
                true,
                palette,
                cx,
                move |view, _, cx| view.move_iptv_group(moved.clone(), how, cx),
            ));
        }
        let shown = !group.hidden;
        let switched = group.clone();
        side = side.child(
            div()
                .id(("iptv-group-shown", index))
                .ml(px(8.))
                .cursor_pointer()
                .child(widgets::switch(shown, true, palette))
                .on_click(cx.listener(move |view, _, _, cx| {
                    cx.stop_propagation();
                    view.set_group_hidden(switched.clone(), shown, cx);
                })),
        );
        widgets::item(label, side).into_any_element()
    }

    fn set_group_hidden(&mut self, group: IptvGroup, hidden: bool, cx: &mut Context<Self>) {
        // The row updates at once, as the switch does.
        if let Some(kept) = self.iptv.groups.iter_mut().find(|g| g.source_id == group.source_id && g.title == group.title) {
            kept.hidden = hidden;
        }
        cx.notify();
        self.work(
            cx,
            move || IptvStore::open(None)?.set_groups_hidden(group.source_id, &[group.title.as_str()], hidden),
            |_, saved, cx| match saved {
                Ok(()) => cx.emit(SettingsEvent::Changed(IPTV_CHANGED_KEY)),
                Err(e) => log::warn!("settings: iptv group not changed: {e}"),
            },
        );
    }

    fn move_iptv_group(&mut self, group: IptvGroup, how: IptvMove, cx: &mut Context<Self>) {
        self.work(
            cx,
            move || IptvStore::open(None)?.move_group(group.source_id, &group.title, how),
            |view, moved, cx| match moved {
                Ok(true) => view.iptv_changed(cx),
                Ok(false) => {}
                Err(e) => log::warn!("settings: iptv group not moved: {e}"),
            },
        );
    }

    fn set_filtered_groups_hidden(&mut self, hidden: bool, cx: &mut Context<Self>) {
        let groups = self.filtered_iptv_groups();
        let count = groups.len();
        self.work(
            cx,
            move || -> anyhow::Result<()> {
                let store = IptvStore::open(None)?;
                let mut by_source: Vec<(i64, Vec<String>)> = Vec::new();
                for group in groups {
                    match by_source.iter_mut().find(|(id, _)| *id == group.source_id) {
                        Some((_, titles)) => titles.push(group.title),
                        None => by_source.push((group.source_id, vec![group.title])),
                    }
                }
                for (source, titles) in by_source {
                    store.set_groups_hidden(source, &titles, hidden)?;
                }
                Ok(())
            },
            move |view, saved, cx| match saved {
                Ok(()) => {
                    log::info!("iptv: {count} groups {}", if hidden { "hidden" } else { "shown" });
                    view.iptv_changed(cx);
                }
                Err(e) => log::warn!("settings: iptv groups not changed: {e}"),
            },
        );
    }

    // --- hidden ---

    pub(super) fn render_iptv_hidden(&mut self, palette: &Palette, _: &mut Window, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let mut out = widgets::Cards::new(palette);
        out.push(widgets::note(
            t("Channels and groups taken out of the IPTV list. Showing one again puts it back where it was."),
            palette,
        ));
        if !self.iptv.loaded {
            return out.finish();
        }
        if self.iptv.hidden_groups.is_empty() && self.iptv.hidden_channels.is_empty() {
            out.push(widgets::note(t("Nothing is hidden."), palette).into_any_element());
            return out.finish();
        }

        if !self.iptv.hidden_groups.is_empty() {
            out.heading(t("Groups"));
            out.measure(&self.iptv.hidden_group_places, &self.scroll);
            for (index, group) in self.iptv.hidden_groups.clone().into_iter().enumerate() {
                if out.row_far() {
                    continue;
                }
                let label = widgets::label(group_title(&group.title), f("{0} channels", &[&group.channels]), palette);
                let show = widgets::button(("iptv-show-group", index), t("Show"), true, palette, cx, move |view, _, cx| {
                    let group = group.clone();
                    view.work(
                        cx,
                        move || IptvStore::open(None)?.set_groups_hidden(group.source_id, &[group.title.as_str()], false),
                        |view, shown, cx| match shown {
                            Ok(()) => view.iptv_changed(cx),
                            Err(e) => log::warn!("settings: iptv group not shown: {e}"),
                        },
                    );
                });
                out.row(widgets::item(label, show));
            }
        }

        if !self.iptv.hidden_channels.is_empty() {
            out.heading(t("Channels"));
            for (index, channel) in self.iptv.hidden_channels.clone().into_iter().enumerate() {
                let detail = match channel.country() {
                    Some(country) => format!("{}  ·  {country}", group_title(&channel.group)),
                    None => group_title(&channel.group),
                };
                let label = widgets::label(channel.display_name(), detail, palette);
                let show = widgets::button(("iptv-show-channel", index), t("Show"), true, palette, cx, move |view, _, cx| {
                    let (source, name) = (channel.source_id, channel.name.clone());
                    view.work(
                        cx,
                        move || IptvStore::open(None)?.set_channel_hidden(source, &name, false),
                        |view, shown, cx| match shown {
                            Ok(()) => view.iptv_changed(cx),
                            Err(e) => log::warn!("settings: iptv channel not shown: {e}"),
                        },
                    );
                });
                out.row(widgets::item(label, show));
            }
            if self.iptv.hidden_count > HIDDEN_LISTED {
                out.push(widgets::note(f("{0} more are not listed.", &[&(self.iptv.hidden_count - HIDDEN_LISTED)]), palette).into_any_element());
            }
        }
        out.finish()
    }
}

// --- shared with the manual channels and YouTube pages ---

/// A playlist group as the list names it.
pub(super) fn group_title(title: &str) -> String {
    rows::group_name(Some(title))
}

fn group_line(channels: i32, hidden: bool) -> String {
    if hidden {
        f("{0} channels, hidden", &[&channels])
    } else {
        f("{0} channels", &[&channels])
    }
}

/// A playlist reader message in the interface language: known prefix translated, trailing value kept.
pub(super) fn iptv_text(text: &str) -> String {
    let (lead, text) = match text.strip_prefix("Guide: ") {
        Some(rest) => (format!("{}: ", t("Guide")), rest),
        None => (String::new(), text),
    };
    for start in IPTV_MESSAGES {
        if let Some(rest) = text.strip_prefix(start) {
            // "... did not return the video.: detail" reads as one sentence with its reason after a colon.
            let mut said = t_owned(start);
            if rest.starts_with(": ") {
                said = said.trim_end_matches('.').to_owned();
            }
            return format!("{lead}{said}{rest}");
        }
    }
    format!("{lead}{text}")
}

/// Default playlist name: the server host, or a file name without extension.
pub(super) fn name_from_address(url: &str) -> String {
    let stem = |path: &std::path::Path| path.file_stem().map(|s| s.to_string_lossy().into_owned());
    let bytes = url.as_bytes();
    let drive_path = bytes.len() > 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' && matches!(bytes[2], b'\\' | b'/');
    if drive_path || url.starts_with("\\\\") {
        return stem(std::path::Path::new(url)).unwrap_or_else(|| url.to_owned());
    }
    match url::Url::parse(url) {
        Ok(uri) if uri.scheme() == "file" => uri.to_file_path().ok().and_then(|p| stem(&p)).unwrap_or_else(|| url.to_owned()),
        Ok(uri) => uri.host_str().unwrap_or_default().to_owned(),
        Err(_) => url.to_owned(),
    }
}

/// Countries channels are filed under, most channels first; ties keep first-seen order.
fn countries_by_count(countries: impl Iterator<Item = Option<String>>) -> Vec<String> {
    let mut counted: Vec<(String, usize)> = Vec::new();
    for country in countries.flatten() {
        match counted.iter_mut().find(|(code, _)| *code == country) {
            Some((_, count)) => *count += 1,
            None => counted.push((country, 1)),
        }
    }
    counted.sort_by_key(|pair| std::cmp::Reverse(pair.1));
    counted.into_iter().map(|(code, _)| code).collect()
}

/// A time in the interface culture's short general format ("g").
fn general_date(at: DateTime<Utc>) -> String {
    let local = at.with_timezone(&Local);
    let pattern = if culture() == "en-GB" { "%d/%m/%Y %H:%M" } else { "%d.%m.%Y %H:%M" };
    local.format(pattern).to_string()
}

/// A country as menus show it: the provider's code, with the country's name where known.
pub(in crate::app) fn country_name(code: &str) -> String {
    if code.is_empty() {
        return t("No country").to_owned();
    }
    let region = match code {
        "UK" => "GB",
        "USA" => "US",
        other => other,
    };
    match native_country_name(region) {
        Some(name) => format!("{code} · {name}"),
        None => code.to_owned(),
    }
}

fn native_country_name(region: &str) -> Option<&'static str> {
    const NAMES: [(&str, &str); 92] = [
        ("AE", "الإمارات العربية المتحدة"),
        ("AF", "افغانستان"),
        ("AL", "Shqipëri"),
        ("AM", "Հայաստան"),
        ("AR", "Argentina"),
        ("AT", "Österreich"),
        ("AU", "Australia"),
        ("AZ", "Azərbaycan"),
        ("BA", "Bosna i Hercegovina"),
        ("BD", "বাংলাদেশ"),
        ("BE", "België"),
        ("BG", "България"),
        ("BH", "البحرين"),
        ("BR", "Brasil"),
        ("BY", "Беларусь"),
        ("CA", "Canada"),
        ("CH", "Schweiz"),
        ("CL", "Chile"),
        ("CN", "中国"),
        ("CO", "Colombia"),
        ("CY", "Κύπρος"),
        ("CZ", "Česko"),
        ("DE", "Deutschland"),
        ("DK", "Danmark"),
        ("DZ", "الجزائر"),
        ("EE", "Eesti"),
        ("EG", "مصر"),
        ("ES", "España"),
        ("FI", "Suomi"),
        ("FR", "France"),
        ("GB", "United Kingdom"),
        ("GE", "საქართველო"),
        ("GR", "Ελλάδα"),
        ("HK", "中國香港特別行政區"),
        ("HR", "Hrvatska"),
        ("HU", "Magyarország"),
        ("ID", "Indonesia"),
        ("IE", "Ireland"),
        ("IL", "ישראל"),
        ("IN", "भारत"),
        ("IQ", "العراق"),
        ("IR", "ایران"),
        ("IS", "Ísland"),
        ("IT", "Italia"),
        ("JO", "الأردن"),
        ("JP", "日本"),
        ("KE", "Kenya"),
        ("KG", "Кыргызстан"),
        ("KR", "대한민국"),
        ("KW", "الكويت"),
        ("KZ", "Қазақстан"),
        ("LB", "لبنان"),
        ("LT", "Lietuva"),
        ("LU", "Lëtzebuerg"),
        ("LV", "Latvija"),
        ("LY", "ليبيا"),
        ("MA", "المغرب"),
        ("MD", "Republica Moldova"),
        ("ME", "Crna Gora"),
        ("MK", "Северна Македонија"),
        ("MT", "Malta"),
        ("MX", "México"),
        ("MY", "Malaysia"),
        ("NG", "Nigeria"),
        ("NL", "Nederland"),
        ("NO", "Norge"),
        ("NZ", "New Zealand"),
        ("OM", "عُمان"),
        ("PE", "Perú"),
        ("PH", "Philippines"),
        ("PK", "پاکستان"),
        ("PL", "Polska"),
        ("PS", "فلسطين"),
        ("PT", "Portugal"),
        ("QA", "قطر"),
        ("RO", "România"),
        ("RS", "Србија"),
        ("RU", "Россия"),
        ("SA", "المملكة العربية السعودية"),
        ("SE", "Sverige"),
        ("SI", "Slovenija"),
        ("SK", "Slovensko"),
        ("SY", "سوريا"),
        ("TH", "ไทย"),
        ("TM", "Türkmenistan"),
        ("TN", "تونس"),
        ("TR", "Türkiye"),
        ("TW", "台灣"),
        ("UA", "Україна"),
        ("US", "United States"),
        ("UZ", "Oʻzbekiston"),
        ("VN", "Việt Nam"),
    ];
    NAMES.iter().find(|(code, _)| *code == region).map(|(_, name)| *name)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn iptv_text_keeps_the_value_after_a_known_start() {
        let _turn = crate::i18n::TURN.lock().unwrap_or_else(|e| e.into_inner());
        assert_eq!(iptv_text("The server refused the request (403)"), format!("{} (403)", t("The server refused the request")));
        let video = t("YouTube did not return the video.").trim_end_matches('.');
        assert_eq!(iptv_text("YouTube did not return the video.: gone"), format!("{video}: gone"));
        assert_eq!(iptv_text("Guide: The file was not found."), format!("{}: {}", t("Guide"), t("The file was not found.")));
        assert_eq!(iptv_text("something else"), "something else");
    }

    #[test]
    fn names_come_from_the_host_or_the_file() {
        assert_eq!(name_from_address("http://example.com:8080/get.php?x=1"), "example.com");
        assert_eq!(name_from_address("not an address"), "not an address");
        #[cfg(windows)]
        assert_eq!(name_from_address("C:\\lists\\sport.m3u"), "sport");
    }

    #[test]
    fn countries_are_ordered_by_channel_count() {
        let codes = [Some("TR"), None, Some("DE"), Some("DE"), Some("US"), Some("TR"), Some("DE")];
        let ordered = countries_by_count(codes.iter().map(|c| c.map(str::to_owned)));
        assert_eq!(ordered, ["DE", "TR", "US"]);
    }

    #[test]
    fn country_names_take_the_native_name() {
        assert_eq!(country_name("UK"), "UK · United Kingdom");
        assert_eq!(country_name("TR"), "TR · Türkiye");
        assert_eq!(country_name("XX"), "XX");
    }
}
