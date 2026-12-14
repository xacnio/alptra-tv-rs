//! Manually added channels: stream URLs, Kick and Twitch channels, YouTube playlists and live channels,
//! pasted into one box, one per line.

use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Mutex;

use alptra_engine::iptv::kick::{self, KickChannel};
use alptra_engine::iptv::manual_lines::{self, ManualChannelKind, ManualChannelLine};
use alptra_engine::iptv::store::{IptvStore, YOUTUBE_GUIDE_PREFIX};
use alptra_engine::iptv::twitch::{self, TwitchChannel};
use alptra_engine::iptv::youtube::{self, YoutubeLiveChannel, YoutubePlaylist};
use alptra_engine::iptv::{movie_channel_client, youtube_channels, IptvError, IptvSourceKind, ManualIptvChannel};
use chrono::{DateTime, Utc};
use futures::channel::mpsc::UnboundedSender;
use futures::StreamExt;
use gpui::{div, prelude::*, px, AnyElement, Context, Div, FontWeight, Hsla, Window};

use super::iptv::iptv_text;
use super::widgets::{self, DialogButton};
use super::{Dialog, DialogBody, DialogContent, SettingsEvent, SettingsView, IPTV_CHANGED_KEY};
use crate::app::text_input::TextInputEvent;
use crate::app::tv;
use crate::app::ui::{self, critical, icon, success};
use crate::i18n::{f, t};
use crate::theme::{c, Palette};

const ADD_INPUT: &str = "manual-iptv-add";
/// Platform lookups run concurrently.
const LOOKUPS_AT_ONCE: usize = 4;

#[derive(Default)]
pub struct ManualIptvState {
    loaded: bool,
    channels: Vec<ManualRow>,
    /// Row positions from the last layout, so off-screen rows can be placeholders.
    places: ui::RowPlaces,
    /// The add dialog is open.
    open: bool,
    /// URLs and names already stored, lower-cased.
    stored_addresses: HashSet<String>,
    stored_names: HashSet<String>,
    /// Last error for a line that could not be added, until the line changes.
    failures: HashMap<String, String>,
    preview: Vec<PreviewRow>,
    /// Lines to add, each with its preview row.
    ready: Vec<(ManualChannelLine, usize)>,
    attention: Vec<String>,
    outcome: Option<String>,
    shown: String,
    summary: String,
    busy: bool,
    /// Steps done and remaining while adding.
    progress: (usize, usize),
    added: usize,
}

struct ManualRow {
    channel: ManualIptvChannel,
    /// None for a movie channel.
    kind: Option<ManualChannelKind>,
    detail: String,
}

#[derive(Clone, Debug, PartialEq)]
struct PreviewRow {
    /// None for a line that was not understood.
    kind: Option<ManualChannelKind>,
    title: String,
    detail: String,
    state: String,
    tone: Tone,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Tone {
    Secondary,
    Tertiary,
    Critical,
    Success,
}

/// Preview of the box: rows, ready, needing attention, skipped.
#[derive(Debug, Default)]
struct Preview {
    rows: Vec<PreviewRow>,
    ready: Vec<(ManualChannelLine, usize)>,
    attention: Vec<String>,
    skipped: usize,
}

/// A platform's response about a channel.
enum Found {
    Kick(KickChannel),
    Twitch(TwitchChannel),
    Playlist(YoutubePlaylist),
    Live(YoutubeLiveChannel),
}

enum AddNews {
    /// Status of each line being added, by index.
    Say(usize, String, Tone),
    Step,
    Written,
    Done(Result<Added, String>),
}

struct Added {
    remaining: Vec<usize>,
    failures: HashMap<String, String>,
    addresses: HashSet<String>,
    names: HashSet<String>,
}

fn fold(text: &str) -> String {
    text.to_lowercase()
}

fn read_rows() -> anyhow::Result<Vec<ManualRow>> {
    let store = IptvStore::open(None)?;
    let mut rows = Vec::new();
    for channel in store.manual_channels()? {
        // A movie channel's address is internal and never useful to show.
        if let Some(id) = movie_channel_client::stream_channel(&channel.stream_url) {
            let films = store.movie_channel(&id).ok().flatten().map(|m| m.items.len());
            let detail = match films {
                Some(count) => f("{0} films", &[&count]),
                None => t("Movie channel").to_owned(),
            };
            rows.push(ManualRow { channel, kind: None, detail });
            continue;
        }
        let line = manual_lines::parse_line(0, &channel.stream_url);
        let kind = line.as_ref().map_or(ManualChannelKind::Stream, |l| l.kind);
        let detail = line.as_ref().map_or_else(|| channel.stream_url.clone(), channel_detail);
        rows.push(ManualRow { channel, kind: Some(kind), detail });
    }
    Ok(rows)
}

fn read_stored() -> anyhow::Result<(HashSet<String>, HashSet<String>)> {
    let stored = IptvStore::open(None)?.manual_channels()?;
    Ok((stored.iter().map(|c| fold(&c.stream_url)).collect(), stored.iter().map(|c| fold(&c.name)).collect()))
}

impl SettingsView {
    pub(super) fn enter_manual_iptv(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        self.load_manual_rows(cx);
    }

    fn load_manual_rows(&mut self, cx: &mut Context<Self>) {
        self.work(cx, read_rows, |view, rows, cx| {
            match rows {
                Ok(rows) => {
                    view.manual_iptv.channels = rows;
                    view.manual_iptv.loaded = true;
                }
                Err(e) => log::warn!("settings: manual channels could not be read: {e}"),
            }
            cx.notify();
        });
    }

    pub(super) fn render_manual_iptv(&mut self, palette: &Palette, _: &mut Window, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let mut out = widgets::Cards::new(palette);
        out.push(widgets::note(t("Channels added here appear in the IPTV list and stay until you delete them."), palette));
        let add = widgets::accent_button("manual-iptv-add-button", t("Add..."), true, palette, cx, |view, _, cx| {
            view.add_manual_channels(cx)
        });
        out.row(
            widgets::entry(
                widgets::label(
                    t("Add channels"),
                    t("Stream addresses, Kick or Twitch channel links, and YouTube playlists or live channels, one per line."),
                    palette,
                ),
                add,
                palette,
            )
            .into_any_element(),
        );
        if !self.manual_iptv.loaded {
            return out.finish();
        }

        let count = self.manual_iptv.channels.len();
        out.heading(if count == 0 { t("Channels").to_owned() } else { f("Channels ({0})", &[&count]) });
        if count == 0 {
            out.push(widgets::note(t("No manual channel has been added yet."), palette).into_any_element());
            return out.finish();
        }
        out.measure(&self.manual_iptv.places, &self.scroll);
        for index in 0..count {
            if out.row_far() {
                continue;
            }
            let row = &self.manual_iptv.channels[index];
            let (channel, kind, detail) = (row.channel.clone(), row.kind, row.detail.clone());
            let label = div()
                .flex()
                .items_center()
                .gap(px(12.))
                .child(match kind {
                    Some(kind) => kind_badge(kind, palette),
                    None => movie_badge(palette),
                })
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .gap(px(2.))
                        .child(div().text_size(px(14.)).truncate().child(channel.name.clone()))
                        .child(widgets::line(detail, palette).truncate()),
                );
            let delete = widgets::icon_button(("manual-iptv-delete", index), "trash", t("Delete"), true, palette, cx, move |view, _, cx| {
                view.delete_manual_channel(channel.clone(), cx)
            });
            out.row(widgets::item(label, delete));
        }
        out.finish()
    }

    fn delete_manual_channel(&mut self, channel: ManualIptvChannel, cx: &mut Context<Self>) {
        if self.dialog.is_some() {
            return;
        }
        let id = channel.id;
        let dialog = Dialog::ask(
            f("Delete the channel {0}?", &[&channel.name]),
            t("The channel is removed from the IPTV list and your own lists."),
            t("Delete"),
            move |view, button, _, cx| {
                if button != DialogButton::Primary {
                    return;
                }
                view.work(
                    cx,
                    move || IptvStore::open(None)?.delete_manual_channel(id),
                    |view, deleted, cx| {
                        if let Err(e) = deleted {
                            log::warn!("settings: manual channel not deleted: {e}");
                            return;
                        }
                        cx.emit(SettingsEvent::Changed(IPTV_CHANGED_KEY));
                        view.load_manual_rows(cx);
                    },
                );
            },
        );
        self.open_dialog(dialog, cx);
    }

    // --- the add dialog ---

    fn add_manual_channels(&mut self, cx: &mut Context<Self>) {
        if self.dialog.is_some() {
            return;
        }
        self.drop_input(ADD_INPUT);
        let state = &mut self.manual_iptv;
        state.open = true;
        state.failures.clear();
        state.preview.clear();
        state.ready.clear();
        state.attention.clear();
        state.outcome = None;
        state.shown.clear();
        state.busy = false;
        state.summary = t("Paste or type the channels to add.").to_owned();
        let dialog = self.add_dialog();
        self.open_dialog(dialog, cx);
        self.work(cx, read_stored, |view, stored, cx| {
            match stored {
                Ok((addresses, names)) => {
                    view.manual_iptv.stored_addresses = addresses;
                    view.manual_iptv.stored_names = names;
                }
                Err(e) => log::warn!("settings: manual channels could not be read: {e}"),
            }
            view.refresh_add_preview(cx);
        });
    }

    fn add_dialog(&self) -> Dialog {
        let content: DialogContent = Rc::new(|view, palette, window, cx| view.add_dialog_body(palette, window, cx));
        Dialog {
            title: t("Add channels").to_owned(),
            body: DialogBody::Custom(content),
            primary: Some(t("Add").to_owned()),
            secondary: None,
            close: Some(t("Cancel").to_owned()),
            default: DialogButton::Primary,
            primary_enabled: !self.manual_iptv.busy && !self.manual_iptv.ready.is_empty(),
            width: 760.,
            answer: Rc::new(|view, button, _, cx| {
                if button == DialogButton::Primary {
                    view.start_adding(cx);
                } else {
                    view.manual_iptv.open = false;
                }
            }),
        }
    }

    fn add_dialog_body(&mut self, palette: &Palette, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let input = self.input(
            ADD_INPUT,
            window,
            cx,
            |input| {
                input.multiline(8).with_placeholder(
                    "https://youtube.com/@channel\nhttps://kick.com/username\nhttps://www.twitch.tv/username  Name\nhttps://example.com/live.m3u8  My channel",
                )
            },
            |view, entity, event, _, cx| {
                if !matches!(event, TextInputEvent::Changed) || entity.read(cx).text() == view.manual_iptv.shown {
                    return;
                }
                view.manual_iptv.outcome = None;
                view.refresh_add_preview(cx);
            },
        );
        let state = &self.manual_iptv;
        let mut body = div()
            .flex()
            .flex_col()
            .gap(px(12.))
            .child(widgets::line(
                t("One channel per line: a stream address; a Kick or Twitch channel link; a YouTube playlist, which plays round the clock like a TV channel; or a YouTube creator page (youtube.com/@name). A creator channel starts only when it has a live broadcast. Write a name after a space if you like; without one, a channel keeps its own."),
                palette,
            ).text_size(px(14.)))
            .child(widgets::field(&input, palette, window, cx))
            .child(div().text_size(px(14.)).text_color(palette.text_secondary).child(state.summary.clone()));
        if state.busy {
            let (done, total) = state.progress;
            let fraction = if total == 0 { None } else { Some(done as f32 / total as f32) };
            body = body.child(widgets::progress_bar("manual-iptv-progress", fraction, palette));
        }
        let scroll = crate::app::ui::kept_scroll("manual-iptv-preview-scroll", window, cx);
        let mut list = crate::app::ui::scroll_column("manual-iptv-preview", &scroll).pr(px(2.)).gap(px(2.));
        for row in &self.manual_iptv.preview {
            list = list.child(preview_row(row, palette));
        }
        body.child(crate::app::ui::scroll_row(list, crate::app::ui::scrollbar("manual-iptv-preview-bar", &scroll, palette)).max_h(px(220.)))
            .into_any_element()
    }

    /// Re-parses the box and previews what each line would do.
    fn refresh_add_preview(&mut self, cx: &mut Context<Self>) {
        if self.manual_iptv.busy {
            return;
        }
        let text = self.existing_input(ADD_INPUT).map(|e| e.read(cx).text().to_owned()).unwrap_or_default();
        let state = &mut self.manual_iptv;
        let preview = preview_lines(&text, &state.stored_addresses, &state.stored_names, &state.failures);
        state.shown = text;
        state.summary = summary(state.outcome.as_deref(), preview.ready.len(), preview.skipped, preview.attention.len());
        state.preview = preview.rows;
        state.ready = preview.ready;
        state.attention = preview.attention;
        let enabled = !state.ready.is_empty();
        if state.open {
            if let Some(dialog) = self.dialog.as_mut() {
                dialog.primary_enabled = enabled;
            }
        }
        cx.notify();
    }

    fn start_adding(&mut self, cx: &mut Context<Self>) {
        let lines: Vec<ManualChannelLine> = self.manual_iptv.ready.iter().map(|(line, _)| line.clone()).collect();
        if lines.is_empty() || self.manual_iptv.busy {
            return;
        }
        if let Some(input) = self.existing_input(ADD_INPUT) {
            input.update(cx, |input, cx| input.set_read_only(true, cx));
        }
        let state = &mut self.manual_iptv;
        state.busy = true;
        state.added = 0;
        state.failures.clear();
        state.summary = t("Adding channels...").to_owned();
        // One step per platform lookup and one per channel written.
        let lookups = lines.iter().filter(|l| l.kind != ManualChannelKind::Stream).count();
        state.progress = (0, lookups + lines.len());
        let dialog = self.add_dialog();
        self.open_dialog(dialog, cx);

        let (news, mut heard) = futures::channel::mpsc::unbounded();
        let worked = lines.clone();
        let finished = tv::blocking(move || {
            let result = add_lines(&worked, &news).map_err(|e| e.to_string());
            let _ = news.unbounded_send(AddNews::Done(result));
        });
        cx.spawn(async move |this, cx| {
            while let Some(news) = heard.next().await {
                if this.update(cx, |view, cx| view.adding_news(&lines, news, cx)).is_err() {
                    break;
                }
            }
            finished.await;
        })
        .detach();
    }

    fn adding_news(&mut self, lines: &[ManualChannelLine], news: AddNews, cx: &mut Context<Self>) {
        let state = &mut self.manual_iptv;
        match news {
            AddNews::Say(index, text, tone) => {
                if let Some(row) = state.ready.get(index).and_then(|(_, row)| state.preview.get_mut(*row)) {
                    row.state = text;
                    row.tone = tone;
                }
            }
            AddNews::Step => state.progress.0 += 1,
            AddNews::Written => state.added += 1,
            AddNews::Done(result) => self.adding_done(lines, result, cx),
        }
        cx.notify();
    }

    fn adding_done(&mut self, lines: &[ManualChannelLine], result: Result<Added, String>, cx: &mut Context<Self>) {
        let added = self.manual_iptv.added;
        let mut stays = true;
        match result {
            Ok(done) => {
                let state = &mut self.manual_iptv;
                state.failures = done.failures;
                state.stored_addresses = done.addresses;
                state.stored_names = done.names;
                if done.remaining.is_empty() && state.attention.is_empty() {
                    stays = false;
                } else {
                    // Failed lines stay in the box, in order; the rest are removed.
                    let keep: HashSet<String> =
                        done.remaining.iter().filter_map(|i| lines.get(*i)).map(|l| l.text.clone()).chain(state.attention.iter().cloned()).collect();
                    let text = kept_lines(&state.shown, &keep);
                    state.outcome = (added > 0).then(|| {
                        f(if added == 1 { "{0} channel added" } else { "{0} channels added" }, &[&added])
                    });
                    if let Some(input) = self.existing_input(ADD_INPUT) {
                        input.update(cx, |input, cx| input.set_text(text, cx));
                    }
                }
            }
            Err(e) => {
                log::warn!("adding channels failed: {e}");
                self.manual_iptv.outcome = Some(t("Some channels could not be added.").to_owned());
            }
        }

        // Written channels show at once, in this page and in the channel list.
        if added > 0 {
            cx.emit(SettingsEvent::Changed(IPTV_CHANGED_KEY));
            self.load_manual_rows(cx);
        }
        self.manual_iptv.busy = false;
        if let Some(input) = self.existing_input(ADD_INPUT) {
            input.update(cx, |input, cx| input.set_read_only(false, cx));
        }
        if !self.manual_iptv.open {
            return;
        }
        if stays {
            self.refresh_add_preview(cx);
        } else {
            self.manual_iptv.open = false;
            self.dialog = None;
            self.drop_input(ADD_INPUT);
        }
    }
}

/// Adds the lines in order and returns the indexes of those that failed. Platform channels are looked up a
/// few at a time first, for names, logos and live status.
fn add_lines(lines: &[ManualChannelLine], news: &UnboundedSender<AddNews>) -> anyhow::Result<Added> {
    let tell = |what: AddNews| {
        let _ = news.unbounded_send(what);
    };
    let found: Mutex<HashMap<usize, Found>> = Mutex::default();
    let failures: Mutex<HashMap<String, String>> = Mutex::default();
    let lookups: Vec<usize> = (0..lines.len()).filter(|i| lines[*i].kind != ManualChannelKind::Stream).collect();
    let next = AtomicUsize::new(0);
    std::thread::scope(|scope| {
        for _ in 0..LOOKUPS_AT_ONCE.min(lookups.len()) {
            scope.spawn(|| {
                let cancel = AtomicBool::new(false);
                while let Some(&index) = lookups.get(next.fetch_add(1, Ordering::SeqCst)) {
                    let line = &lines[index];
                    tell(AddNews::Say(index, t("Checking...").to_owned(), Tone::Secondary));
                    match look_up(line, &cancel) {
                        Ok(channel) => {
                            found.lock().unwrap_or_else(|e| e.into_inner()).insert(index, channel);
                        }
                        Err(failure) => {
                            failures.lock().unwrap_or_else(|e| e.into_inner()).insert(line.text.clone(), failure);
                        }
                    }
                    tell(AddNews::Step);
                }
            });
        }
    });
    let mut found = found.into_inner().unwrap_or_else(|e| e.into_inner());
    let mut failures = failures.into_inner().unwrap_or_else(|e| e.into_inner());

    let store = IptvStore::open(None)?;
    let mut names: HashSet<String> = store.manual_channels()?.iter().map(|c| fold(&c.name)).collect();
    let mut manual_source: Option<i64> = None;
    let mut remaining = Vec::new();

    // Live status and current title. The channel is already added, so a failure here only omits them until the
    // next update.
    let mut live = |name: &str, platform: &str, handle: &str, logo: &str, programme: &str, started: Option<DateTime<Utc>>, on_air: bool| {
        let source = match manual_source {
            Some(id) => Some(id),
            None => store.sources().ok().and_then(|s| s.into_iter().find(|s| s.kind == IptvSourceKind::Manual)).map(|s| s.id),
        };
        manual_source = source;
        let Some(source) = source else { return };
        let epg = format!("{}:{handle}", platform.to_lowercase());
        if let Err(e) = store.set_manual_channel_live_info(source, name, platform, logo, &epg, programme, platform, started, on_air) {
            log::info!("live information for {platform} channel {handle} failed: {e}");
        }
    };

    for (index, line) in lines.iter().enumerate() {
        if let Some(failure) = failures.get(&line.text) {
            tell(AddNews::Say(index, failure.clone(), Tone::Critical));
            remaining.push(index);
            tell(AddNews::Step);
            continue;
        }
        let written = (|| -> Result<(), AddFailure> {
            match found.remove(&index) {
                Some(Found::Kick(kick)) => {
                    let name = unique_name(&mut names, &line.name, &kick.name, Some("Kick"))?;
                    let epg = format!("kick:{}", kick.slug);
                    store.add_manual_channel(&name, &line.address, "Kick", &kick.logo_url, &kick::channel_address(&kick.slug), &epg)?;
                    tell(AddNews::Written);
                    let programme = platform_programme(&kick.category, &kick.title);
                    live(&name, "Kick", &kick.slug, &kick.logo_url, &programme, kick.started_utc, kick.playback_url.is_some());
                }
                Some(Found::Twitch(twitch)) => {
                    let name = unique_name(&mut names, &line.name, &twitch.name, Some("Twitch"))?;
                    let epg = format!("twitch:{}", twitch.login);
                    let referrer = twitch::channel_address(&twitch.login);
                    store.add_manual_channel(&name, &line.address, "Twitch", &twitch.logo_url, &referrer, &epg)?;
                    tell(AddNews::Written);
                    let programme = platform_programme(&twitch.category, &twitch.title);
                    live(&name, "Twitch", &twitch.login, &twitch.logo_url, &programme, twitch.started_utc, twitch.playback_url.is_some());
                }
                Some(Found::Playlist(playlist)) => {
                    // The schedule starts now, when the channel is added.
                    let name = unique_name(&mut names, &line.name, &playlist.title, Some("YouTube"))?;
                    let epg = format!("{}{}", YOUTUBE_GUIDE_PREFIX, playlist.id);
                    let referrer = youtube::playlist_address(&playlist.id);
                    store.add_manual_channel(&name, &line.address, "YouTube", &playlist.logo_url, &referrer, &epg)?;
                    tell(AddNews::Written);
                    let kept = store
                        .save_youtube_playlist(&playlist, Utc::now())
                        .and_then(|state| youtube_channels::write_guide(&store, &state));
                    if let Err(e) = kept {
                        log::info!("youtube playlist {} was not kept: {e}", playlist.id);
                    }
                }
                Some(Found::Live(channel)) => {
                    let name = unique_name(&mut names, &line.name, &channel.name, Some("YouTube"))?;
                    let referrer = format!("https://www.youtube.com/{}", channel.handle);
                    let epg = format!("youtube-live:{}", channel.handle);
                    store.add_manual_channel(&name, &line.address, "YouTube", &channel.logo_url, &referrer, &epg)?;
                    tell(AddNews::Written);
                    live(&name, "YouTube", &channel.handle, &channel.logo_url, &channel.title, channel.started_utc, channel.video_id.is_some());
                }
                None => {
                    let own = manual_lines::name_from_address(&line.address);
                    let name = unique_name(&mut names, &line.name, &own, None)?;
                    store.add_manual_channel(&name, &line.address, "", "", "", "")?;
                    tell(AddNews::Written);
                }
            }
            Ok(())
        })();
        match written {
            Ok(()) => tell(AddNews::Say(index, t("Added").to_owned(), Tone::Success)),
            Err(failure) => {
                let text = t(match failure {
                    AddFailure::NameTaken => "A channel with this name already exists.",
                    AddFailure::Other(_) => "This channel could not be added.",
                })
                .to_owned();
                if let AddFailure::Other(e) = &failure {
                    log::info!("adding channel {} failed: {e}", line.address);
                }
                failures.insert(line.text.clone(), text.clone());
                tell(AddNews::Say(index, text, Tone::Critical));
                remaining.push(index);
            }
        }
        tell(AddNews::Step);
    }

    let (addresses, names) = read_stored()?;
    Ok(Added { remaining, failures, addresses, names })
}

enum AddFailure {
    NameTaken,
    Other(anyhow::Error),
}

impl From<anyhow::Error> for AddFailure {
    fn from(e: anyhow::Error) -> Self {
        if e.to_string().contains("already exists") {
            Self::NameTaken
        } else {
            Self::Other(e)
        }
    }
}

/// Queries the line's platform; a failure returns the text the line shows.
fn look_up(line: &ManualChannelLine, cancel: &AtomicBool) -> Result<Found, String> {
    let spelled = |e: &IptvError| iptv_text(&e.spelled());
    let general = |e: anyhow::Error| match e.downcast_ref::<IptvError>() {
        Some(known) => spelled(known),
        None => {
            log::info!("adding {:?} channel {} failed: {e}", line.kind, line.handle);
            t(if line.kind == ManualChannelKind::Youtube {
                "The YouTube playlist could not be added."
            } else {
                "The YouTube channel could not be added."
            })
            .to_owned()
        }
    };
    match line.kind {
        ManualChannelKind::Kick => kick::get_channel(&line.handle).map(Found::Kick).map_err(|e| spelled(&e)),
        ManualChannelKind::Twitch => twitch::get_channel(&line.handle).map(Found::Twitch).map_err(|e| spelled(&e)),
        ManualChannelKind::Youtube => youtube::get_playlist(&line.handle, cancel).map(Found::Playlist).map_err(general),
        _ => youtube::get_live_channel(&line.handle, cancel).map(Found::Live).map_err(general),
    }
}

/// A typed name is used as is and fails if taken. A name from the channel is made unique:
/// "chips (Twitch)", "trt1 (2)".
fn unique_name(names: &mut HashSet<String>, typed: &str, own: &str, platform: Option<&str>) -> Result<String, AddFailure> {
    if !typed.is_empty() {
        if !names.insert(fold(typed)) {
            return Err(AddFailure::NameTaken);
        }
        return Ok(typed.to_owned());
    }
    let name = if own.trim().is_empty() { t("My channel").to_owned() } else { own.trim().to_owned() };
    if names.insert(fold(&name)) {
        return Ok(name);
    }
    if let Some(platform) = platform {
        let named = format!("{name} ({platform})");
        if names.insert(fold(&named)) {
            return Ok(named);
        }
    }
    let mut number = 2;
    loop {
        let numbered = format!("{name} ({number})");
        if names.insert(fold(&numbered)) {
            return Ok(numbered);
        }
        number += 1;
    }
}

/// What identifies a channel under its name: its URL, @name or playlist.
fn channel_detail(line: &ManualChannelLine) -> String {
    match line.kind {
        ManualChannelKind::Stream => line.address.clone(),
        ManualChannelKind::Youtube => format!("youtube.com/playlist?list={}", line.handle),
        ManualChannelKind::YoutubeLive => format!("youtube.com/{}", line.handle),
        _ => format!("@{}", line.handle),
    }
}

fn platform_programme(category: &str, title: &str) -> String {
    match (category.trim(), title.trim()) {
        ("", "") => String::new(),
        (category, "") => category.to_owned(),
        ("", title) => title.to_owned(),
        (category, title) => format!("{category} · {title}"),
    }
}

/// The box parsed line by line, as the dialog previews it.
fn preview_lines(
    text: &str,
    stored_addresses: &HashSet<String>,
    stored_names: &HashSet<String>,
    failures: &HashMap<String, String>,
) -> Preview {
    let (channels, unread) = manual_lines::parse(text);
    let normal = text.replace("\r\n", "\n").replace('\r', "\n");
    let lines: Vec<&str> = normal.split('\n').collect();
    let line_text = |number: i32| lines.get((number - 1).max(0) as usize).map_or(String::new(), |l| l.trim().to_owned());
    let mut names = stored_names.clone();
    let mut seen: HashSet<String> = HashSet::new();
    let mut preview = Preview { attention: unread.iter().map(|n| line_text(*n)).collect(), ..Default::default() };

    let mut items: Vec<(i32, Option<ManualChannelLine>)> =
        channels.into_iter().map(|c| (c.line, Some(c))).chain(unread.iter().map(|n| (*n, None))).collect();
    items.sort_by_key(|(number, _)| *number);
    for (number, item) in items {
        let Some(channel) = item else {
            preview.rows.push(PreviewRow {
                kind: None,
                title: line_text(number),
                detail: f("Line {0}", &[&number]),
                state: t("Not a stream address or channel link").to_owned(),
                tone: Tone::Critical,
            });
            continue;
        };
        let title = if !channel.name.is_empty() {
            channel.name.clone()
        } else {
            match channel.kind {
                ManualChannelKind::Kick => t("Name from Kick").to_owned(),
                ManualChannelKind::Twitch => t("Name from Twitch").to_owned(),
                ManualChannelKind::Youtube | ManualChannelKind::YoutubeLive => t("Name from YouTube").to_owned(),
                _ => manual_lines::name_from_address(&channel.address),
            }
        };
        let address = fold(&channel.address);
        let (state, tone) = if stored_addresses.contains(&address) {
            (t("Already in the list"), Tone::Tertiary)
        } else if !seen.insert(address) {
            (t("Repeated above"), Tone::Tertiary)
        } else if !channel.name.is_empty() && !names.insert(fold(&channel.name)) {
            (t("A channel with this name already exists."), Tone::Critical)
        } else {
            (t("To be added"), Tone::Success)
        };
        let (mut said, mut shown_tone) = (state.to_owned(), tone);
        match tone {
            Tone::Tertiary => preview.skipped += 1,
            Tone::Critical => preview.attention.push(channel.text.clone()),
            _ => {
                // A line that failed last time is retried, with its error beside it.
                if let Some(failure) = failures.get(&channel.text) {
                    said = failure.clone();
                    shown_tone = Tone::Critical;
                }
                preview.ready.push((channel.clone(), preview.rows.len()));
            }
        }
        preview.rows.push(PreviewRow { kind: Some(channel.kind), title, detail: channel_detail(&channel), state: said, tone: shown_tone });
    }
    preview
}

fn summary(outcome: Option<&str>, ready: usize, skipped: usize, attention: usize) -> String {
    let mut said: Vec<String> = Vec::new();
    if let Some(outcome) = outcome {
        said.push(outcome.to_owned());
    }
    if ready > 0 {
        said.push(f(if ready == 1 { "{0} channel to add" } else { "{0} channels to add" }, &[&ready]));
    }
    if skipped > 0 {
        said.push(f("{0} skipped", &[&skipped]));
    }
    if attention > 0 {
        said.push(f(if attention == 1 { "{0} line needs attention" } else { "{0} lines need attention" }, &[&attention]));
    }
    if said.is_empty() {
        t("Paste or type the channels to add.").to_owned()
    } else {
        said.join(" · ")
    }
}

/// Non-empty lines of the box, trimmed, in order.
fn kept_lines(text: &str, keep: &HashSet<String>) -> String {
    text.replace("\r\n", "\n")
        .replace('\r', "\n")
        .split('\n')
        .map(str::trim)
        .filter(|line| keep.contains(*line))
        .collect::<Vec<_>>()
        .join("\n")
}

fn tone_color(tone: Tone, palette: &Palette) -> Hsla {
    match tone {
        Tone::Secondary => palette.text_secondary,
        Tone::Tertiary => palette.text_tertiary,
        Tone::Critical => critical(palette),
        Tone::Success => success(palette),
    }
}

fn badge_frame() -> Div {
    div().w(px(58.)).h(px(22.)).flex_none().rounded(px(crate::app::ui::RADIUS_CHIP)).flex().items_center().justify_center()
}

/// Kick green, Twitch purple, YouTube red, and a plain globe for a URL.
fn kind_badge(kind: ManualChannelKind, palette: &Palette) -> Div {
    let (text, ground, fore) = match kind {
        ManualChannelKind::Kick => ("Kick", c(0x53FC18), c(0x000000)),
        ManualChannelKind::Twitch => ("Twitch", c(0x9146FF), c(0xFFFFFF)),
        ManualChannelKind::Youtube => ("YouTube", c(0xFF0033), c(0xFFFFFF)),
        ManualChannelKind::YoutubeLive => ("LIVE", c(0xFF0033), c(0xFFFFFF)),
        _ => ("", widgets::control_fill(palette), palette.text_secondary),
    };
    let frame = badge_frame().bg(ground).text_color(fore);
    if text.is_empty() {
        frame.child(icon("globe", 13.))
    } else {
        frame.child(div().text_size(px(11.)).font_weight(FontWeight::SEMIBOLD).child(text))
    }
}

fn movie_badge(palette: &Palette) -> Div {
    badge_frame().bg(widgets::control_fill(palette)).text_color(palette.text_secondary).child(icon("film", 13.))
}

fn preview_row(row: &PreviewRow, palette: &Palette) -> Div {
    let badge = match row.kind {
        Some(kind) => kind_badge(kind, palette),
        None => div().w(px(58.)).flex_none().text_color(critical(palette)).child(icon("circle-alert", 14.)),
    };
    div()
        .px(px(12.))
        .py(px(6.))
        .rounded(px(crate::app::ui::RADIUS_PANEL))
        .bg(crate::app::glass::panel_fill(palette))
        .border_1()
        .border_color(crate::app::glass::edge(palette))
        .flex()
        .items_center()
        .gap(px(12.))
        .child(badge)
        .child(
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_col()
                .child(div().text_size(px(14.)).truncate().child(row.title.clone()))
                .child(widgets::line(row.detail.clone(), palette).truncate()),
        )
        .child(
            div()
                .flex_none()
                .max_w(px(220.))
                .text_size(px(12.))
                .text_right()
                .text_color(tone_color(row.tone, palette))
                .child(row.state.clone()),
        )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unique_names_take_the_platform_then_a_number() {
        let mut names: HashSet<String> = ["chips".to_owned(), "trt1".to_owned()].into();
        assert_eq!(unique_name(&mut names, "", "Chips", Some("Twitch")).ok(), Some("Chips (Twitch)".to_owned()));
        assert_eq!(unique_name(&mut names, "", "chips", Some("Twitch")).ok(), Some("chips (2)".to_owned()));
        assert_eq!(unique_name(&mut names, "", "TRT1", None).ok(), Some("TRT1 (2)".to_owned()));
        assert!(matches!(unique_name(&mut names, "trt1", "x", None), Err(AddFailure::NameTaken)));
        assert_eq!(unique_name(&mut names, "Mine", "x", None).ok(), Some("Mine".to_owned()));
    }

    #[test]
    fn platform_programmes_join_what_there_is() {
        assert_eq!(platform_programme(" Just Chatting ", "Hello"), "Just Chatting · Hello");
        assert_eq!(platform_programme("", "Hello"), "Hello");
        assert_eq!(platform_programme("Games", " "), "Games");
        assert_eq!(platform_programme("", ""), "");
    }

    #[test]
    fn details_name_the_channel() {
        let line = |kind, address: &str, handle: &str| ManualChannelLine {
            line: 1,
            text: address.to_owned(),
            kind,
            address: address.to_owned(),
            handle: handle.to_owned(),
            name: String::new(),
        };
        assert_eq!(channel_detail(&line(ManualChannelKind::Stream, "http://a/b.m3u8", "")), "http://a/b.m3u8");
        assert_eq!(channel_detail(&line(ManualChannelKind::Kick, "https://kick.com/x", "x")), "@x");
        assert_eq!(channel_detail(&line(ManualChannelKind::Youtube, "", "PL1")), "youtube.com/playlist?list=PL1");
        assert_eq!(channel_detail(&line(ManualChannelKind::YoutubeLive, "", "@name")), "youtube.com/@name");
    }

    #[test]
    fn the_preview_skips_repeats_and_flags_unread_lines() {
        let stored: HashSet<String> = ["http://stored/live.m3u8".to_owned()].into();
        let text = "http://a/one.m3u8 One\nnot a link\nhttp://A/one.m3u8\nhttp://stored/live.m3u8";
        let preview = preview_lines(text, &stored, &HashSet::new(), &HashMap::new());
        assert_eq!(preview.rows.len(), 4);
        assert_eq!(preview.ready.len(), 1);
        assert_eq!(preview.ready[0].1, 0);
        assert_eq!(preview.skipped, 2);
        assert_eq!(preview.attention, ["not a link"]);
        assert_eq!(preview.rows[1].tone, Tone::Critical);
    }

    #[test]
    fn kept_lines_keep_their_order() {
        let keep: HashSet<String> = ["b".to_owned(), "d".to_owned()].into();
        assert_eq!(kept_lines("a\r\n b \nc\rd", &keep), "b\nd");
    }
}
