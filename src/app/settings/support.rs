//! Optional donations; every feature stays free.

use gpui::{prelude::*, px, AnyElement, Context, Window};

use super::widgets::{self, Severity};
use super::SettingsView;
use crate::i18n::t;
use crate::theme::Palette;

#[derive(Default)]
pub struct SupportState {
    /// Result of the last attempt to open the donation page, if it failed.
    pub saying: Option<(String, Severity)>,
    /// The address whose Copy button shows Copied, and the serial that resets it.
    pub copied: Option<usize>,
    pub copy_serial: u64,
}

impl SettingsView {
    pub(super) fn enter_support(&mut self, _: &mut Context<Self>) {
        self.support.copied = None;
    }

    pub(super) fn render_support(&mut self, palette: &Palette, _: &mut Window, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let mut out = vec![widgets::section_title(
            t("Thank you"),
            t("Alptra TV is free. If you like it, you can support its development."),
            palette,
        )
        .mb(px(12.))
        .into_any_element()];
        if let Some((text, severity)) = &self.support.saying {
            out.push(widgets::info_bar(*severity, None, text.clone(), palette).mb(px(10.)).into_any_element());
        }
        out.extend(self.render_web_donation(palette, cx));
        out.extend(self.render_crypto_donation(palette, cx));
        out
    }
}
