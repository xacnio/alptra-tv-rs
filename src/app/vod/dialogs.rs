//! The page's dropdowns (category, genre, rating) and dialogs: film channels, a new channel's name, and a series
//! channel's seasons.

use gpui::{
    anchored, deferred, div, prelude::*, px, AnyElement, ClickEvent, Context, Corner, FontWeight, MouseButton,
    MouseDownEvent, SharedString, Window,
};

use super::catalogue;
use super::page::{Dialog, Popup};
use super::view::{pill_button, Field, Look};
use crate::app::glass;
use crate::app::ui::{self, icon, menu_card, modal_frame, scrim, MenuEntry};
use crate::app::AlptraApp;
use crate::i18n::{f, t};
use crate::theme::Palette;

/// What a dropdown entry does.
#[derive(Clone, Debug)]
pub enum Choice {
    Category(String),
    Genre(Option<String>),
    Rating(usize),
}

impl AlptraApp {
    pub(super) fn vod_popup_layer(&mut self, palette: &Palette, window: &mut Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        let page = self.vod.page.as_mut()?;
        let popup = page.popup?;
        let data = page.data.as_ref()?;
        if matches!(popup, Popup::Category(_) | Popup::ProviderCategory(_)) && page.category_names.is_none() {
            page.category_names = Some(std::rc::Rc::new(catalogue::categories(&data.catalogue, page.tab)));
        }
        let page = self.vod.page.as_ref()?;
        let (at, entries) = match popup {
            Popup::Category(at) | Popup::ProviderCategory(at) => {
                let names = page.category_names.clone().unwrap_or_default();
                let mut entries = vec![MenuEntry::choice(t("All"), page.category.is_empty(), Choice::Category(String::new()))];
                entries.extend(names.iter().map(|name| {
                    MenuEntry::choice(name.clone(), *name == page.category, Choice::Category(name.clone()))
                }));
                (at, entries)
            }
            Popup::Genre(at) => {
                let advanced = page.advanced.as_ref()?;
                let mut entries = vec![MenuEntry::choice(t("All genres"), advanced.genre.is_none(), Choice::Genre(None))];
                entries.extend(advanced.genres.iter().map(|genre| {
                    MenuEntry::choice(
                        catalogue::local_genre(genre),
                        advanced.genre.as_deref() == Some(genre.as_str()),
                        Choice::Genre(Some(genre.clone())),
                    )
                }));
                (at, entries)
            }
            Popup::Rating(at) => {
                let advanced = page.advanced.as_ref()?;
                let entries = catalogue::RATING_CHOICES
                    .iter()
                    .enumerate()
                    .map(|(index, label)| MenuEntry::choice(*label, advanced.rating == index, Choice::Rating(index)))
                    .collect();
                (at, entries)
            }
        };
        let weak = cx.entity().downgrade();
        let choose = move |choice: Choice, _: &mut Window, cx: &mut gpui::App| {
            let _ = weak.update(cx, |app, cx| app.vod_popup_chosen(choice, cx));
        };
        let close = cx.listener(|app, _: &MouseDownEvent, _, cx| {
            if let Some(page) = app.vod_page() {
                page.popup = None;
            }
            cx.notify();
        });
        let key = match popup {
            Popup::Category(_) => "category",
            Popup::ProviderCategory(_) => "provider-category",
            Popup::Genre(_) => "genre",
            Popup::Rating(_) => "rating",
        };
        let scroll = ui::kept_scroll(SharedString::from(format!("vod-popup-{key}")), window, cx);
        let room = ui::menu_room(at, false, window).min(px(420.));
        let card = menu_card(None, entries, &scroll, room, palette, choose);
        Some(
            deferred(
                anchored().position(at).anchor(Corner::TopLeft).snap_to_window_with_margin(px(8.)).child(
                    div()
                        .id("vod-popup")
                        .occlude()
                        .on_mouse_down_out(close)
                        .child(card),
                ),
            )
            .with_priority(1)
            .into_any_element(),
        )
    }

    fn vod_popup_chosen(&mut self, choice: Choice, cx: &mut Context<Self>) {
        let Some(page) = self.vod_page() else { return };
        page.popup = None;
        match choice {
            Choice::Category(name) => self.vod_show_grid(name, cx),
            Choice::Genre(genre) => {
                if let Some(advanced) = page.advanced.as_mut() {
                    advanced.genre = genre;
                }
                self.vod_apply_filter(cx);
            }
            Choice::Rating(index) => {
                if let Some(advanced) = page.advanced.as_mut() {
                    advanced.rating = index;
                }
                self.vod_apply_filter(cx);
            }
        }
    }

    // --- dialogs ---

    pub(super) fn vod_dialog_layer(
        &mut self,
        palette: &Palette,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let dialog = self.vod.page.as_ref()?.dialog.as_ref()?;
        let (title, icon_name, body, primary): (&str, &'static str, AnyElement, Option<bool>) = match dialog {
            Dialog::MovieChannels(channels) => {
                let channels = channels.clone();
                (t("Movie channels"), "clapperboard", self.vod_movie_channels_body(channels, palette, window, cx), None)
            }
            Dialog::ChannelName(name) => {
                let ready = !name.text.trim().is_empty();
                let body = self.vod_field(Field::DialogName, t("Channel name"), None, None, palette, window, cx);
                (t("Create a channel"), "list-plus", body, Some(ready))
            }
            Dialog::SeriesChannel { seasons, .. } => {
                let ready = seasons.iter().any(|s| s.chosen);
                (t("Create a series channel"), "list-plus", self.vod_series_channel_body(palette, window, cx), Some(ready))
            }
        };
        let mut buttons = div().mt(px(8.)).flex().justify_end().gap(px(8.));
        buttons = buttons.child(
            pill_button(
                "vod-dialog-close",
                None,
                if primary.is_some() { t("Cancel") } else { t("Close") },
                Look::Standard,
                true,
                palette,
            )
            .min_w(px(110.))
            .on_click(cx.listener(|app, _: &ClickEvent, window, cx| app.vod_close_dialog(window, cx))),
        );
        if let Some(ready) = primary {
            buttons = buttons.child(
                pill_button("vod-dialog-create", Some("check"), t("Create"), Look::Accent, ready, palette)
                    .min_w(px(110.))
                    .on_click(cx.listener(|app, _: &ClickEvent, window, cx| app.vod_confirm_dialog(window, cx))),
            );
        }
        let card = modal_frame("vod-dialog", 560., None, palette)
            .max_w(relative_width())
            .occlude()
            .gap(px(14.))
            .p(px(22.))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(12.))
                    .child(
                        div()
                            .size(px(34.))
                            .flex_none()
                            .rounded_full()
                            .bg(glass::accent_fill(palette))
                            .shadow(glass::accent_glow(palette))
                            .flex()
                            .items_center()
                            .justify_center()
                            .text_color(palette.on_accent)
                            .child(icon(icon_name, 16.)),
                    )
                    .child(div().text_size(px(17.)).font_weight(FontWeight::EXTRA_BOLD).child(title)),
            )
            .child(body)
            .child(buttons)
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation());
        Some(scrim("vod-dialog-shade", palette).child(card).into_any_element())
    }

    fn vod_movie_channels_body(
        &mut self,
        channels: Option<Vec<alptra_engine::iptv::store::MovieChannelState>>,
        palette: &Palette,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(channels) = channels else {
            return div().h(px(40.)).into_any_element();
        };
        if channels.is_empty() {
            return ui::empty_state("clapperboard", t("No movie channels yet."), palette).into_any_element();
        }
        let mut list = div().flex().flex_col().gap(px(2.));
        for (index, channel) in channels.into_iter().enumerate() {
            let id = channel.channel_id.clone();
            list = list.child(
                div()
                    .pl(px(8.))
                    .pr(px(6.))
                    .py(px(6.))
                    .rounded(px(ui::RADIUS_ROW))
                    .border_b_1()
                    .border_color(glass::hairline(palette))
                    .flex()
                    .items_center()
                    .gap(px(12.))
                    .child(
                        div()
                            .size(px(34.))
                            .flex_none()
                            .rounded(px(ui::RADIUS_CONTROL))
                            .bg(ui::alt_fill(palette))
                            .border_1()
                            .border_color(glass::hairline(palette))
                            .flex()
                            .items_center()
                            .justify_center()
                            .text_color(palette.sky)
                            .child(icon("film", 15.)),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap(px(2.))
                            .child(div().truncate().font_weight(FontWeight::BOLD).child(channel.title))
                            .child(
                                ui::tabular(div())
                                    .text_size(px(12.))
                                    .text_color(palette.text_secondary)
                                    .child(f("{0} films", &[&channel.items.len()])),
                            ),
                    )
                    .child(
                        pill_button(("vod-edit-channel", index), Some("pencil"), t("Edit"), Look::Standard, true, palette)
                            .on_click(cx.listener(move |app, _: &ClickEvent, _, cx| {
                                app.vod_edit_movie_channel(id.clone(), cx)
                            })),
                    ),
            );
        }
        let scroll = ui::kept_scroll("vod-channels-scroll", window, cx);
        ui::scroll_row(ui::scroll_column("vod-channels-list", &scroll).child(list), ui::scrollbar("vod-channels-bar", &scroll, palette))
            .max_h(px(420.))
            .into_any_element()
    }

    fn vod_series_channel_body(&mut self, palette: &Palette, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let seasons_scroll = ui::kept_scroll("vod-season-boxes-scroll", window, cx);
        let name = self.vod_field(Field::DialogName, t("Channel name"), None, None, palette, window, cx);
        let Some(Dialog::SeriesChannel { seasons, .. }) = self.vod.page.as_ref().and_then(|p| p.dialog.as_ref()) else {
            return div().into_any_element();
        };
        let mut boxes = div().flex().flex_col().gap(px(2.));
        for (index, season) in seasons.iter().enumerate() {
            let chosen = season.chosen;
            boxes = boxes.child(
                ui::list_row(("vod-season-box", index), false, palette)
                    .px(px(10.))
                    .py(px(7.))
                    .gap(px(10.))
                    .child(ui::tick_box(chosen, false, palette))
                    .child(ui::tabular(div()).flex_1().min_w_0().truncate().child(f(
                        "Season {0} ({1} episodes)",
                        &[&season.season, &season.episodes],
                    )))
                    .on_click(cx.listener(move |app, _: &ClickEvent, _, cx| {
                        if let Some(Dialog::SeriesChannel { seasons, .. }) = app.vod_page().and_then(|p| p.dialog.as_mut()) {
                            if let Some(season) = seasons.get_mut(index) {
                                season.chosen = !season.chosen;
                            }
                        }
                        cx.notify();
                    })),
            );
        }
        div()
            .flex()
            .flex_col()
            .gap(px(12.))
            .min_w(px(330.))
            .child(div().text_size(px(13.)).text_color(palette.text_secondary).child(t("Choose the seasons to add to the channel.")))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(6.))
                    .child(div().text_size(px(12.)).font_weight(FontWeight::MEDIUM).text_color(palette.text_secondary).child(t("Channel name")))
                    .child(name),
            )
            .child(ui::section_heading(t("Seasons"), palette).mt(px(4.)))
            .child(
                ui::scroll_row(
                    ui::scroll_column("vod-season-boxes", &seasons_scroll).child(boxes),
                    ui::scrollbar("vod-season-boxes-bar", &seasons_scroll, palette),
                )
                .max_h(px(300.)),
            )
            .into_any_element()
    }

    pub(super) fn vod_close_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(page) = self.vod_page() {
            page.dialog = None;
            window.focus(&page.focus);
        }
        cx.notify();
    }

    /// The dialog's "Create" button.
    pub(super) fn vod_confirm_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(page) = self.vod_page() else { return };
        window.focus(&page.focus);
        match page.dialog.as_ref() {
            Some(Dialog::ChannelName(name)) => {
                let title = name.text.trim().to_owned();
                if title.is_empty() {
                    // Picking continues, as when the name was left empty.
                    page.dialog = None;
                    cx.notify();
                    return;
                }
                self.vod_finish_selection(title, String::new(), cx);
            }
            Some(Dialog::SeriesChannel { .. }) => self.vod_create_series_channel(cx),
            _ => {}
        }
    }
}

/// Dialog width that keeps a margin on a narrow window.
fn relative_width() -> gpui::DefiniteLength {
    gpui::relative(0.92)
}
