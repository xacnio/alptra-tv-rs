//! What's new page: two entries, the tour for new users and the release notes for what changed. Both open the
//! same window page, which decides what it shows.

use gpui::{div, prelude::*, px, AnyElement, Context, FontWeight, SharedString, Window};

use super::release_notes::running_version;
use super::widgets;
use super::{SettingsEvent, SettingsView};
use crate::app::ui::icon;
use crate::i18n::{f, t};
use crate::theme::Palette;

impl SettingsView {
    pub(super) fn enter_whats_new(&mut self, _: &mut Context<Self>) {}

    pub(super) fn render_whats_new(&mut self, palette: &Palette, _: &mut Window, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let tour = Doorway {
            id: "whats-new-tour",
            glyph: "sparkles",
            title: t("Discover Alptra TV").into(),
            about: t(
                "Every feature in turn, with a picture that shows it working and a line saying where to find it. \
                 The place to start.",
            ),
            action: t("Open the tour"),
            accent: true,
        };
        let notes = Doorway {
            id: "whats-new-notes",
            glyph: "file-text",
            title: f("What's new in {0}", &[&running_version()]).into(),
            about: t(
                "What this release brought, written out: what each feature does, what it costs and where its edges \
                 are.",
            ),
            action: t("Read the release notes"),
            accent: false,
        };
        vec![
            tour.render(palette, cx, |_, _, cx| cx.emit(SettingsEvent::TourRequested)),
            notes.render(palette, cx, |_, _, cx| cx.emit(SettingsEvent::WhatsNewRequested)),
        ]
    }
}

/// One entry: an icon, what it leads to, and its button.
struct Doorway {
    id: &'static str,
    glyph: &'static str,
    title: SharedString,
    about: &'static str,
    action: &'static str,
    accent: bool,
}

impl Doorway {
    fn render(
        self,
        palette: &Palette,
        cx: &mut Context<SettingsView>,
        open: impl Fn(&mut SettingsView, &mut Window, &mut Context<SettingsView>) + 'static,
    ) -> AnyElement {
        let mark = div()
            .size(px(44.))
            .flex_none()
            .rounded(px(crate::app::ui::RADIUS_PANEL))
            .flex()
            .items_center()
            .justify_center()
            .when(self.accent, |s| {
                s.bg(crate::app::glass::tint(palette)).border_1().border_color(crate::app::glass::lit_edge(palette)).text_color(palette.sky)
            })
            .when(!self.accent, |s| {
                s.bg(widgets::control_fill(palette)).border_1().border_color(crate::app::glass::hairline(palette)).text_color(palette.text_secondary)
            })
            .child(icon(self.glyph, 20.));
        let words = div()
            .flex_1()
            .min_w_0()
            .flex()
            .flex_col()
            .gap(px(5.))
            .child(div().text_size(px(15.)).font_weight(FontWeight::BOLD).child(self.title))
            .child(widgets::line(self.about, palette));
        let button = if self.accent {
            widgets::accent_button(self.id, self.action, true, palette, cx, open)
        } else {
            widgets::button(self.id, self.action, true, palette, cx, open)
        };
        widgets::panel(palette)
            .mb(px(12.))
            .px(px(18.))
            .py(px(18.))
            .flex()
            .items_center()
            .gap(px(16.))
            .child(mark)
            .child(words)
            .child(button.min_w(px(160.)))
            .into_any_element()
    }
}
