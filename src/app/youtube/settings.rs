//! Per-channel settings for playlist and film channels: play mode, kept videos or films, start position, and
//! per-category SponsorBlock for playlists. Saving reopens the on-screen channel from there.

use std::collections::HashSet;
use std::rc::Rc;

use alptra_engine::iptv::movie_channel_client;
use alptra_engine::iptv::movie_channels;
use alptra_engine::iptv::store::{IptvStore, MovieChannelState, YoutubeChannelState};
use alptra_engine::iptv::youtube::{self, YoutubeVideo};
use alptra_engine::iptv::youtube_channels;
use alptra_engine::iptv::youtube_options::{SponsorBlockAction, YoutubeChannelMode, YoutubeSponsorBlockSettings};
use alptra_engine::iptv::youtube_schedule;
use alptra_engine::iptv::IptvChannel;
use alptra_player::State;
use chrono::Utc;
use gpui::{
    div, prelude::*, px, uniform_list, AnyElement, Context, FontWeight, ScrollHandle, SharedString, UniformListScrollHandle,
    WeakEntity, Window,
};

use super::super::menus::MenuAction;
use super::super::rows::Row;
use super::super::tv::{self, Severity};
use super::super::glass;
use super::super::ui::{
    button, icon, list_scrollbar, scroll_row, scrollbar, segment, segmented, subtle_hover, tabular, tick_box, ButtonKind,
    MenuEntry, RADIUS_CHIP, RADIUS_CONTROL,
    RADIUS_DIALOG,
};
use super::super::vod::TextField;
use super::{sponsor, AlptraApp, MenuChoice};
use crate::i18n::{f, t};
use crate::theme::Palette;

const ROW_H: f32 = 52.;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Page {
    Playing,
    Items,
    SponsorBlock,
}

enum Kind {
    Playlist { playlist_id: String, state: Rc<YoutubeChannelState>, sponsor: YoutubeSponsorBlockSettings },
    Movie { channel_id: String, state: Rc<MovieChannelState> },
}

/// A channel's settings as read from the store.
enum Read {
    Playlist(String, YoutubeChannelState),
    Movie(String, MovieChannelState),
}

/// The open dialog and its pending changes.
pub struct Dialog {
    row: Row,
    kind: Kind,
    page: Page,
    mode: i32,
    /// Videos switched off, or films removed.
    left_out: HashSet<String>,
    /// The video or film chosen to start at.
    start: Option<String>,
    /// Channel position when the dialog opened, and the time box's initial text.
    opened_at: String,
    opened_time: String,
    time: TextField,
    /// A film channel's films in their new order.
    order: Vec<String>,
    items_scroll: UniformListScrollHandle,
    sponsor_scroll: ScrollHandle,
}

/// Parses "4:05", "1:02:05" or plain seconds; None for anything else.
pub fn parse_video_clock(text: &str) -> Option<f64> {
    let parts: Vec<&str> = text.trim().split(':').collect();
    if parts.len() > 3 {
        return None;
    }
    parts.iter().try_fold(0.0, |total, part| {
        let value: f64 = part.trim().parse().ok().filter(|v: &f64| v.is_finite() && *v >= 0.0)?;
        Some(total * 60.0 + value)
    })
}

/// Formats seconds as 4:05 or 1:02:05.
pub fn video_clock(seconds: f64) -> String {
    let total = seconds.max(0.0).floor() as i64;
    let (h, m, s) = (total / 3600, total / 60 % 60, total % 60);
    if h > 0 { format!("{h}:{m:02}:{s:02}") } else { format!("{m}:{s:02}") }
}

impl Dialog {
    /// The items as the list shows them: id, title, seconds.
    fn items(&self) -> Vec<(String, String, i32)> {
        match &self.kind {
            Kind::Playlist { state, .. } => {
                state.all_videos.iter().map(|v| (v.id.clone(), v.title.clone(), v.seconds)).collect()
            }
            Kind::Movie { state, .. } => self
                .order
                .iter()
                .filter_map(|id| state.items.iter().find(|i| &i.item_id == id))
                .map(|i| (i.item_id.clone(), i.title.clone(), i.seconds))
                .collect(),
        }
    }

    fn title(&self) -> String {
        match &self.kind {
            Kind::Playlist { state, .. } => state.title.clone(),
            Kind::Movie { state, .. } => state.title.clone(),
        }
    }
}

impl AlptraApp {
    /// The channel menu entry for a playlist or film channel.
    pub(in crate::app) fn youtube_channel_entries(&self, row: &Row, entries: &mut Vec<MenuEntry<MenuAction>>) {
        let Some(channel) = &row.iptv else { return };
        let action = MenuAction::Youtube(MenuChoice::Settings(Box::new(row.clone())));
        if youtube::stream_playlist(&channel.stream_url).is_some() {
            entries.push(MenuEntry::with_icon(t("YouTube channel settings..."), Some("gear"), action));
        } else if movie_channel_client::stream_channel(&channel.stream_url).is_some() {
            entries.push(MenuEntry::with_icon(t("Movie channel settings..."), Some("videocam"), action));
        }
    }

    /// A film channel's settings opened from the films page, where there is no list row to pass.
    pub(in crate::app) fn open_movie_channel_settings(&mut self, channel_id: &str, cx: &mut Context<Self>) {
        let address = movie_channel_client::channel_address(channel_id);
        let listed = self.tv.lists.every_iptv.iter().find(|c| c.stream_url == address).cloned();
        let channel = listed.unwrap_or(IptvChannel { stream_url: address, ..Default::default() });
        self.open_channel_settings(Row::from_iptv(channel, 0), cx);
    }

    pub(super) fn open_channel_settings(&mut self, row: Row, cx: &mut Context<Self>) {
        let Some(url) = row.iptv.as_ref().map(|c| c.stream_url.clone()) else { return };
        let playlist = youtube::stream_playlist(&url);
        let movie = movie_channel_client::stream_channel(&url);
        tv::work(
            cx,
            move || -> anyhow::Result<Option<Read>> {
                let store = IptvStore::open(None)?;
                if let Some(playlist_id) = playlist {
                    let state = store.youtube_channel(&playlist_id)?.filter(|s| !s.all_videos.is_empty());
                    return Ok(state.map(|state| Read::Playlist(playlist_id, state)));
                }
                if let Some(channel_id) = movie {
                    let state = store.movie_channel(&channel_id)?.filter(|s| !s.items.is_empty());
                    return Ok(state.map(|state| Read::Movie(channel_id, state)));
                }
                Ok(None)
            },
            move |app, read, cx| {
                let kind = match read {
                    Ok(Some(Read::Playlist(playlist_id, state))) => {
                        let sponsor = state.sponsor_block.clone();
                        Kind::Playlist { playlist_id, state: Rc::new(state), sponsor }
                    }
                    Ok(Some(Read::Movie(channel_id, state))) => Kind::Movie { channel_id, state: Rc::new(state) },
                    Ok(None) => {
                        let text = if playlist_or_movie_is_playlist(&url) {
                            t("The playlist has not been read yet. Open the channel once, then try again.")
                        } else {
                            t("This channel has no films left in it.")
                        };
                        app.notify_user(text.to_owned(), Severity::Informational, false, cx);
                        return;
                    }
                    Err(e) => {
                        log::info!("channel settings could not be read: {e}");
                        return;
                    }
                };
                let (mode, left_out, order) = match &kind {
                    Kind::Playlist { state, .. } => (state.mode, state.hidden.clone(), Vec::new()),
                    Kind::Movie { state, .. } => {
                        (state.mode, HashSet::new(), state.items.iter().map(|i| i.item_id.clone()).collect())
                    }
                };
                let mut dialog = Dialog {
                    row,
                    kind,
                    page: Page::Playing,
                    mode,
                    left_out,
                    start: None,
                    opened_at: String::new(),
                    opened_time: String::new(),
                    time: TextField::new("", cx),
                    order,
                    items_scroll: UniformListScrollHandle::new(),
                    sponsor_scroll: ScrollHandle::new(),
                };
                let (at, offset) = app.place_now(&dialog);
                dialog.opened_at = at;
                dialog.opened_time = video_clock(offset);
                dialog.time.text = dialog.opened_time.clone();
                app.youtube.dialog = Some(dialog);
                cx.notify();
            },
        );
    }

    fn close_channel_settings(&mut self, cx: &mut Context<Self>) {
        self.youtube.dialog = None;
        cx.notify();
    }

    /// Current channel position: playback position when on screen, the schedule's otherwise.
    fn place_now(&self, dialog: &Dialog) -> (String, f64) {
        let playing = self.tv.player.as_ref().is_some_and(|p| matches!(p.player.state(), State::Playing | State::Paused));
        let at = self.picture_position().unwrap_or(0.0);
        let now = Utc::now();
        match &dialog.kind {
            Kind::Playlist { playlist_id, state, .. } => {
                if let Some(on_air) = self.youtube.on_air.as_ref().filter(|o| &o.playlist_id == playlist_id && playing) {
                    return (on_air.video_id.clone(), at);
                }
                if state.videos.is_empty() {
                    return (String::new(), 0.0);
                }
                let spot = youtube_schedule::locate(&state.videos, youtube_schedule::effective_epoch(state, now), now);
                (state.videos[spot.index].id.clone(), spot.offset)
            }
            Kind::Movie { channel_id, state } => {
                if let Some(on_air) = self.youtube.movie.as_ref().filter(|m| &m.channel_id == channel_id && playing) {
                    return (on_air.item_id.clone(), at);
                }
                let spot = movie_channels::locate(&state.items, movie_channels::effective_epoch(state, now), now);
                (state.items[spot.index].item_id.clone(), spot.offset)
            }
        }
    }

    fn save_channel_settings(&mut self, cx: &mut Context<Self>) {
        let Some(dialog) = self.youtube.dialog.take() else { return };
        let items = dialog.items();
        let kept: Vec<&(String, String, i32)> = items.iter().filter(|(id, _, _)| !dialog.left_out.contains(id)).collect();
        if kept.is_empty() {
            let text = match dialog.kind {
                Kind::Playlist { .. } => t("At least one video has to stay in the channel."),
                Kind::Movie { .. } => t("At least one film has to stay in the channel."),
            };
            self.notify_user(text.to_owned(), Severity::Warning, false, cx);
            self.youtube.dialog = Some(dialog);
            cx.notify();
            return;
        }
        // The typed position, or where the channel got to while the dialog was open.
        let chosen = dialog.start.clone().unwrap_or_else(|| dialog.opened_at.clone());
        let written = dialog.start.as_ref().is_some_and(|s| *s != dialog.opened_at)
            || dialog.time.text.trim() != dialog.opened_time;
        let mut target = if written && items.iter().any(|(id, _, _)| *id == chosen) {
            (chosen, parse_video_clock(&dialog.time.text).unwrap_or(0.0))
        } else {
            self.place_now(&dialog)
        };
        // A disabled video is no place to start: the first enabled one after it, from its start.
        if !kept.iter().any(|(id, _, _)| *id == target.0) {
            let at = items.iter().position(|(id, _, _)| *id == target.0).unwrap_or(0);
            if let Some((id, _, _)) = items[at..].iter().chain(items.iter()).find(|(id, _, _)| !dialog.left_out.contains(id)) {
                target = (id.clone(), 0.0);
            }
        }
        let mode = dialog.mode;
        let left_out = dialog.left_out.clone();
        let row = dialog.row.clone();
        let on_screen = match &dialog.kind {
            Kind::Playlist { playlist_id, .. } => {
                self.youtube.on_air.as_ref().is_some_and(|o| &o.playlist_id == playlist_id)
            }
            Kind::Movie { channel_id, .. } => self.youtube.movie.as_ref().is_some_and(|m| &m.channel_id == channel_id),
        } && self.tv.current.as_ref().is_some_and(|c| c.key == row.key);
        let job: Box<dyn FnOnce() -> anyhow::Result<()> + Send> = match dialog.kind {
            Kind::Playlist { playlist_id, state, sponsor } => {
                let playable: Vec<YoutubeVideo> =
                    state.all_videos.iter().filter(|v| !left_out.contains(&v.id)).cloned().collect();
                let hidden: Vec<String> = left_out.into_iter().collect();
                log::info!(
                    "youtube {playlist_id}: {}, {} hidden, sponsorblock {}, at {} {:.0} s",
                    if mode == YoutubeChannelMode::RESUME { "on from where it was left" } else { "round the clock" },
                    hidden.len(),
                    if sponsor.enabled { "on" } else { "off" },
                    target.0,
                    target.1
                );
                Box::new(move || {
                    let store = IptvStore::open(None)?;
                    store.set_youtube_hidden(&playlist_id, &hidden)?;
                    store.set_youtube_mode(&playlist_id, mode)?;
                    store.set_youtube_sponsor_block(&playlist_id, &sponsor)?;
                    // The position is saved for both play modes, so switching keeps it.
                    store.set_youtube_resume(&playlist_id, &target.0, target.1)?;
                    let epoch = youtube_schedule::epoch_for(&playable, &target.0, target.1, Utc::now());
                    store.set_youtube_epoch(&playlist_id, epoch)?;
                    if let Some(saved) = store.youtube_channel(&playlist_id)? {
                        youtube_channels::write_guide(&store, &saved)?;
                    }
                    Ok(())
                })
            }
            Kind::Movie { channel_id, state } => {
                let order: Vec<String> = dialog.order.iter().filter(|id| !left_out.contains(*id)).cloned().collect();
                let kept: Vec<_> =
                    order.iter().filter_map(|id| state.items.iter().find(|i| &i.item_id == id)).cloned().collect();
                log::info!(
                    "movie channel {channel_id}: {}, {} taken out, at {} {:.0} s",
                    if mode == YoutubeChannelMode::RESUME { "on from where it was left" } else { "round the clock" },
                    left_out.len(),
                    target.0,
                    target.1
                );
                Box::new(move || {
                    let store = IptvStore::open(None)?;
                    // Removed first: a removed row would otherwise shift the final order again as its gap closes.
                    for item in &left_out {
                        store.remove_movie_channel_item(&channel_id, item)?;
                    }
                    store.reorder_movie_channel_items(&channel_id, &order)?;
                    store.set_movie_channel_mode(&channel_id, mode)?;
                    store.set_movie_channel_resume(&channel_id, &target.0, target.1)?;
                    let epoch = movie_channels::epoch_for(&kept, &target.0, target.1, Utc::now());
                    store.set_movie_channel_epoch(&channel_id, epoch)?;
                    if let Some(saved) = store.movie_channel(&channel_id)? {
                        movie_channels::write_guide(&store, &saved)?;
                    }
                    Ok(())
                })
            }
        };
        cx.notify();
        tv::work(cx, job, move |app, saved, cx| {
            if let Err(e) = saved {
                log::info!("channel settings not saved: {e}");
                app.notify_user(t("The channel's settings could not be saved.").to_owned(), Severity::Error, false, cx);
                return;
            }
            app.refresh_programme_shown(cx);
            if on_screen {
                // Reopens from the position just saved instead of overwriting it with the playback position.
                app.youtube.clock.keep_stored_place = true;
                app.youtube.movie_clock.keep_stored_place = true;
                app.open_channel(row, "channel settings", cx);
            }
        });
    }

    /// The dialog over the window while open.
    pub(in crate::app) fn youtube_dialog(&mut self, palette: &Palette, window: &mut Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        let dialog = self.youtube.dialog.as_ref()?;
        let weak = cx.entity().downgrade();
        let page = dialog.page;
        let mut tabs = vec![(Page::Playing, t("Playing").to_owned())];
        match &dialog.kind {
            Kind::Playlist { .. } => {
                tabs.push((Page::Items, t("Videos").to_owned()));
                tabs.push((Page::SponsorBlock, "SponsorBlock".to_owned()));
            }
            Kind::Movie { .. } => tabs.push((Page::Items, t("Films").to_owned())),
        }
        let tab_row = div().flex().child(segmented(palette).children(tabs.into_iter().enumerate().map(|(index, (which, label))| {
            let on = which == page;
            segment(("youtube-settings-tab", index), None, Some(label.into()), on, palette).on_click(cx.listener(
                move |app, _, _, cx| {
                    if let Some(dialog) = app.youtube.dialog.as_mut() {
                        dialog.page = which;
                    }
                    cx.notify();
                },
            ))
        })));
        let body = match page {
            Page::Playing => self.playing_page(palette, window, cx),
            Page::Items => self.items_page(palette, weak.clone()),
            Page::SponsorBlock => self.sponsor_page(palette, cx),
        };
        let buttons = div()
            .flex()
            .justify_end()
            .gap(px(8.))
            .child(dialog_button("youtube-settings-save", t("Save"), true, palette, cx, |app, cx| {
                app.save_channel_settings(cx)
            }))
            .child(dialog_button("youtube-settings-cancel", t("Cancel"), false, palette, cx, |app, cx| {
                app.close_channel_settings(cx)
            }));
        let card = div()
            .id("youtube-settings")
            .occlude()
            .w(px(640.))
            .h(px(600.))
            .p(px(22.))
            .rounded(px(RADIUS_DIALOG))
            .bg(glass::modal(palette))
            .border_1()
            .border_color(glass::edge_strong(palette))
            .shadow_2xl()
            .text_size(px(13.5))
            .text_color(palette.text)
            .flex()
            .flex_col()
            .gap(px(12.))
            .child(div().text_size(px(18.)).font_weight(FontWeight::EXTRA_BOLD).truncate().child(dialog.title()))
            .child(tab_row)
            .child(div().flex_1().min_h_0().flex().flex_col().child(body))
            .child(buttons);
        Some(
            div()
                .absolute()
                .inset_0()
                .bg(glass::scrim(palette))
                .flex()
                .items_center()
                .justify_center()
                .child(card)
                .into_any_element(),
        )
    }

    fn playing_page(&self, palette: &Palette, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let Some(dialog) = self.youtube.dialog.as_ref() else { return div().into_any_element() };
        let playlist = matches!(dialog.kind, Kind::Playlist { .. });
        let mut page = div().flex().flex_col().gap(px(10.));
        page = page.child(group_label(t("How the channel plays"), palette));
        for (index, (mode, label)) in [
            (YoutubeChannelMode::LIVE, t("Round the clock, as a television channel")),
            (YoutubeChannelMode::RESUME, t("On from where I left it")),
        ]
        .into_iter()
        .enumerate()
        {
            let on = dialog.mode == mode;
            page = page.child(
                div()
                    .id(("youtube-settings-mode", index))
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .cursor_pointer()
                    .on_click(cx.listener(move |app, _, _, cx| {
                        if let Some(dialog) = app.youtube.dialog.as_mut() {
                            dialog.mode = mode;
                        }
                        cx.notify();
                    }))
                    .child(icon(if on { "circle-dot" } else { "circle" }, 16.).text_color(if on { palette.sky } else { palette.text_secondary }))
                    .child(label),
            );
        }
        page = page.child(note(
            if playlist {
                t("Round the clock, the playlist goes on whether the channel is watched or not, as a television channel does. On from where it was left, it waits for you.")
            } else {
                t("Round the clock, the channel goes on whether it is watched or not, as a television channel does. On from where it was left, it waits for you.")
            },
            palette,
        ));
        page = page.child(group_label(t("Where the channel is"), palette).pt(px(10.)));
        let (place, offset) = match &dialog.start {
            Some(id) => (id.clone(), 0.0),
            None => self.place_now(dialog),
        };
        let _ = offset;
        let title = dialog.items().into_iter().find(|(id, _, _)| *id == place).map(|(_, title, _)| title).unwrap_or_default();
        page = page.child(
            div()
                .flex()
                .flex_col()
                .gap(px(2.))
                .child(div().text_size(px(12.)).text_color(palette.text_secondary).child(t(if playlist { "Video" } else { "Film" })))
                .child(div().truncate().child(title))
                .child(
                    div()
                        .pt(px(6.))
                        .text_size(px(12.))
                        .text_color(palette.text_secondary)
                        .child(t(if playlist { "Time into the video" } else { "Time into the film" })),
                )
                .child(
                    dialog
                        .time
                        .view("0:00", None, palette, window)
                        .id("youtube-settings-time")
                        .w(px(160.))
                        .on_click(cx.listener(|app, _, window, _| {
                            if let Some(dialog) = &app.youtube.dialog {
                                window.focus(&dialog.time.focus);
                            }
                        }))
                        .on_key_down(cx.listener(|app, event: &gpui::KeyDownEvent, _, cx| {
                            if let Some(dialog) = app.youtube.dialog.as_mut() {
                                dialog.time.key(event);
                                cx.stop_propagation();
                                cx.notify();
                            }
                        })),
                ),
        );
        page = page.child(note(
            t("Write the time as minutes:seconds or hours:minutes:seconds. The channel goes on from here once saved."),
            palette,
        ));
        page.into_any_element()
    }

    fn items_page(&self, palette: &Palette, weak: WeakEntity<AlptraApp>) -> AnyElement {
        let Some(dialog) = self.youtube.dialog.as_ref() else { return div().into_any_element() };
        let items = Rc::new(dialog.items());
        let shown: Vec<_> = items.iter().filter(|(id, _, _)| !dialog.left_out.contains(id)).collect();
        let total: f64 = shown.iter().map(|(_, _, s)| f64::from(*s)).sum();
        let (explain, summary) = match dialog.kind {
            Kind::Playlist { .. } => (
                t("A video switched off is left out of the channel. Start here makes a video where the channel is."),
                f("{0} of {1} videos play, {2} in all.", &[&shown.len(), &items.len(), &video_clock(total)]),
            ),
            Kind::Movie { .. } => (
                "",
                f("{0} films, {1} in all.", &[&shown.len(), &video_clock(total)]),
            ),
        };
        let left_out = Rc::new(dialog.left_out.clone());
        let start = dialog.start.clone();
        let items_scroll = dialog.items_scroll.clone();
        let movie = matches!(dialog.kind, Kind::Movie { .. });
        let count = items.len();
        let palette = *palette;
        let add_weak = weak.clone();
        let list = uniform_list("youtube-settings-items", items.len(), move |range, _, _| {
            range
                .filter_map(|index| {
                    let (id, title, seconds) = items.get(index)?.clone();
                    let on = !left_out.contains(&id);
                    let starting = start.as_deref() == Some(id.as_str());
                    let row = item_row(index, id, title, seconds, on, starting, &palette, &weak);
                    Some(if movie { with_order_buttons(row, index, count, &palette, &weak) } else { row })
                })
                .collect()
        })
        .track_scroll(items_scroll.clone())
        .flex_1()
        .min_w_0();
        let list = scroll_row(list, list_scrollbar("youtube-settings-items-bar", &items_scroll, &palette)).flex_1();
        div()
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            .gap(px(8.))
            .when(!explain.is_empty(), |s| s.child(note(explain, &palette)))
            .child(tabular(div()).text_color(palette.text_secondary).child(summary))
            .child(list)
            .when(movie, |s| {
                s.child(div().flex().child(
                    button("youtube-settings-add", t("Add films..."), ButtonKind::Secondary, Some("plus"), &palette).on_click(
                        move |_, _, cx| {
                            let _ = add_weak.update(cx, |app, cx| app.add_films_to_channel(cx));
                        },
                    ),
                ))
            })
            .into_any_element()
    }

    fn sponsor_page(&self, palette: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let Some(Dialog { kind: Kind::Playlist { sponsor, .. }, .. }) = self.youtube.dialog.as_ref() else {
            return div().into_any_element();
        };
        let enabled = sponsor.enabled;
        let mut page = div().flex().flex_col().gap(px(8.));
        page = page.child(
            div()
                .id("youtube-settings-sponsor")
                .flex()
                .items_center()
                .gap(px(8.))
                .cursor_pointer()
                .on_click(cx.listener(|app, _, _, cx| {
                    if let Some(Dialog { kind: Kind::Playlist { sponsor, .. }, .. }) = app.youtube.dialog.as_mut() {
                        sponsor.enabled = !sponsor.enabled;
                    }
                    cx.notify();
                }))
                .child(check(enabled, palette))
                .child(t("Use SponsorBlock")),
        );
        page = page.child(note(
            t("SponsorBlock's community marks sponsors, intros and other parts of videos. Only a short prefix of the video's fingerprint is sent to it. A skip moves the channel on, so it is not shown again when the channel is opened later."),
            palette,
        ));
        let names = [
            (SponsorBlockAction::NOTHING, t("Do nothing")),
            (SponsorBlockAction::BUTTON, t("Show a skip button")),
            (SponsorBlockAction::SKIP, t("Skip automatically")),
        ];
        for (row_index, category) in YoutubeSponsorBlockSettings::CATEGORIES.iter().enumerate() {
            let chosen = sponsor.action_for(category);
            let line = div()
                .flex()
                .items_center()
                .gap(px(8.))
                .when(!enabled, |s| s.opacity(crate::app::ui::DISABLED))
                .child(div().size(px(10.)).flex_none().rounded_full().bg(gpui::rgb(sponsor::colour(category))))
                .child(div().w(px(170.)).flex_none().child(t(sponsor::category_name(category))));
            let mut choices = segmented(palette);
            for (action, label) in names {
                let on = chosen == action;
                choices = choices.child(
                    segment(SharedString::from(format!("sponsor-{category}-{action}")), None, Some(label.into()), on, palette)
                        .h(px(24.))
                        .px(px(10.))
                        .on_click(cx.listener(move |app, _, _, cx| {
                            if let Some(Dialog { kind: Kind::Playlist { sponsor, .. }, .. }) = app.youtube.dialog.as_mut() {
                                sponsor.actions.insert(YoutubeSponsorBlockSettings::CATEGORIES[row_index].to_owned(), action);
                            }
                            cx.notify();
                        })),
                );
            }
            page = page.child(line.child(choices));
        }
        let scroll = self.youtube.dialog.as_ref().map(|d| d.sponsor_scroll.clone()).unwrap_or_default();
        scroll_row(
            div().id("youtube-settings-sponsor-page").flex_1().min_w_0().overflow_y_scroll().track_scroll(&scroll).pb(px(8.)).child(page),
            scrollbar("youtube-settings-sponsor-bar", &scroll, palette),
        )
        .flex_1()
        .into_any_element()
    }
}

impl AlptraApp {
    /// "Add films...": closes the dialog; the films page picks films for this channel.
    fn add_films_to_channel(&mut self, cx: &mut Context<Self>) {
        let Some(Dialog { kind: Kind::Movie { channel_id, .. }, .. }) = self.youtube.dialog.take() else { return };
        self.vod_enter_movie_selection(channel_id, cx);
        cx.notify();
    }

    /// Moves a film of the open dialog from `from` to `to` in its order.
    fn move_film(&mut self, from: usize, to: usize, cx: &mut Context<Self>) {
        if let Some(dialog) = self.youtube.dialog.as_mut() {
            if from < dialog.order.len() && to < dialog.order.len() {
                let moved = dialog.order.remove(from);
                dialog.order.insert(to, moved);
            }
        }
        cx.notify();
    }
}

/// A film row with buttons to move it up and down.
fn with_order_buttons(
    row: AnyElement,
    index: usize,
    count: usize,
    palette: &Palette,
    weak: &WeakEntity<AlptraApp>,
) -> AnyElement {
    let hover = subtle_hover(palette);
    let button = |id: &'static str, glyph: &'static str, to: Option<usize>| {
        let weak = weak.clone();
        div()
            .id((id, index))
            .w(px(28.))
            .h(px(28.))
            .rounded(px(RADIUS_CONTROL))
            .flex()
            .items_center()
            .justify_center()
            .child(icon(glyph, 12.))
            .when_some(to, move |s, to| {
                s.cursor_pointer().hover(move |s| s.bg(hover)).on_click(move |_, _, cx| {
                    let _ = weak.update(cx, |app, cx| app.move_film(index, to, cx));
                })
            })
            .when(to.is_none(), |s| s.opacity(crate::app::ui::DISABLED))
    };
    div()
        .flex()
        .items_center()
        .gap(px(4.))
        .child(div().flex_1().min_w_0().child(row))
        .child(button("youtube-settings-up", "chevron-up", index.checked_sub(1)))
        .child(button("youtube-settings-down", "chevron-down", (index + 1 < count).then_some(index + 1)))
        .into_any_element()
}

fn playlist_or_movie_is_playlist(url: &str) -> bool {
    youtube::stream_playlist(url).is_some()
}

fn note(text: &str, palette: &Palette) -> gpui::Div {
    div().text_size(px(12.5)).line_height(px(18.)).text_color(palette.text_secondary).child(text.to_owned())
}

fn check(on: bool, palette: &Palette) -> gpui::Div {
    tick_box(on, false, palette)
}

/// A small sky-coloured label over part of a page.
fn group_label(text: &str, palette: &Palette) -> gpui::Div {
    crate::app::ui::group_label(text.to_owned(), palette)
}

#[allow(clippy::too_many_arguments)]
fn item_row(
    index: usize,
    id: String,
    title: String,
    seconds: i32,
    on: bool,
    starting: bool,
    palette: &Palette,
    weak: &WeakEntity<AlptraApp>,
) -> AnyElement {
    let length = if seconds > 0 { video_clock(f64::from(seconds)) } else { t("length unknown").to_owned() };
    let toggle = {
        let (weak, id) = (weak.clone(), id.clone());
        move |_: &gpui::ClickEvent, _: &mut Window, cx: &mut gpui::App| {
            let _ = weak.update(cx, |app, cx| {
                if let Some(dialog) = app.youtube.dialog.as_mut() {
                    if !dialog.left_out.remove(&id) {
                        dialog.left_out.insert(id.clone());
                    }
                }
                cx.notify();
            });
        }
    };
    let start_here = {
        let weak = weak.clone();
        move |_: &gpui::ClickEvent, _: &mut Window, cx: &mut gpui::App| {
            let _ = weak.update(cx, |app, cx| {
                if let Some(dialog) = app.youtube.dialog.as_mut() {
                    dialog.left_out.remove(&id);
                    dialog.start = Some(id.clone());
                    dialog.time.text = video_clock(0.0);
                    dialog.page = Page::Playing;
                }
                cx.notify();
            });
        }
    };
    let hover = subtle_hover(palette);
    div()
        .h(px(ROW_H))
        .flex()
        .items_center()
        .gap(px(12.))
        .child(div().id(("youtube-settings-include", index)).cursor_pointer().on_click(toggle).child(check(on, palette)))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_col()
                .gap(px(2.))
                .child(div().truncate().child(title))
                .child(
                    tabular(div())
                        .text_size(px(12.))
                        .text_color(palette.text_secondary)
                        .child(format!("{}  ·  {length}", index + 1)),
                ),
        )
        .child(
            div()
                .id(("youtube-settings-start", index))
                .h(px(28.))
                .px(px(12.))
                .flex()
                .items_center()
                .rounded(px(RADIUS_CHIP))
                .text_size(px(12.))
                .font_weight(FontWeight::SEMIBOLD)
                .border_1()
                .when(starting, |s| s.bg(glass::tint(palette)).border_color(glass::lit_edge(palette)).text_color(palette.sky))
                .when(!starting, |s| s.bg(palette.layer).border_color(glass::hairline(palette)).text_color(palette.text_secondary).hover(move |s| s.bg(hover)))
                .cursor_pointer()
                .on_click(start_here)
                .child(t("Start here")),
        )
        .into_any_element()
}

fn dialog_button(
    id: &'static str,
    label: &str,
    primary: bool,
    palette: &Palette,
    cx: &mut Context<AlptraApp>,
    act: fn(&mut AlptraApp, &mut Context<AlptraApp>),
) -> AnyElement {
    let kind = if primary { ButtonKind::Primary } else { ButtonKind::Secondary };
    button(id, label.to_owned(), kind, None, palette)
        .min_w(px(96.))
        .on_click(cx.listener(move |app, _, _, cx| {
            act(app, cx);
        }))
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::video_clock;

    #[test]
    fn written_times() {
        use super::parse_video_clock;
        assert_eq!(parse_video_clock("4:05"), Some(245.0));
        assert_eq!(parse_video_clock(" 1:02:05 "), Some(3725.0));
        assert_eq!(parse_video_clock("90"), Some(90.0));
        assert_eq!(parse_video_clock("1:2:3:4"), None);
        assert_eq!(parse_video_clock("a:10"), None);
        assert_eq!(parse_video_clock("-1"), None);
    }

    #[test]
    fn clock_text() {
        assert_eq!(video_clock(0.0), "0:00");
        assert_eq!(video_clock(245.7), "4:05");
        assert_eq!(video_clock(3725.0), "1:02:05");
    }
}
