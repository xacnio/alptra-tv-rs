//! About page: version and build, data location, and third-party components.

use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};

use gpui::{div, img, prelude::*, px, AnyElement, Context, Image, ImageFormat, Window};

use super::widgets;
use super::{SettingsView, SUPPORT_GROUP};
use crate::i18n::{culture, t};
use crate::theme::Palette;

#[derive(Default)]
pub struct AboutState {
    /// Project selected in the licences dialog.
    pub licence: usize,
    /// Its text in chunks once loaded; None while loading.
    pub licence_pieces: Option<Vec<String>>,
    pub licence_serial: u64,
    pub licence_list_scroll: gpui::ScrollHandle,
    pub licence_text_scroll: gpui::ScrollHandle,
}

const WEBSITE: &str = "https://alptra.xacnio.dev/";
const DEVELOPER: &str = "Alperen Çetin (xacnio)";

/// Components listed under "Made with", including the UI toolkit this build uses.
const COMPONENTS: &[(&str, &str)] = &[
    ("usb-dvbs2-driver", "The receiver's driver and daemon: tuning, demodulation and the transport stream."),
    ("FFmpeg", "Playback: the picture, the sound and the subtitles."),
    ("libdvbcsa", "The DVB common scrambling algorithm."),
    ("libwdi", "Installing the receiver's WinUSB driver. LGPL, its source as SOURCE.txt beside it says."),
    ("GPUI", "The window and everything in it."),
    ("SQLite", "The channel lists and the settings."),
    (
        "tv-logo/tv-logos",
        "Channel logos, resized; the square versions Discord shows are published by xacnio/tv-logos-square. Each \
         logo is the trademark of its owner and only identifies its channel.",
    ),
    ("Manrope", "The interface typeface, under the SIL Open Font License 1.1."),
    ("Lucide", "The interface's line icons, under the ISC licence."),
    (
        "TMDB",
        "Ratings, genres, plot summaries and wide pictures for the film and series catalogue, when a TMDB key of your \
         own is set (Settings, VOD). This product uses the TMDB API but is not endorsed or certified by TMDB.",
    ),
    (
        "OMDb API",
        "IMDb ratings and genres for titles TMDB has no rating for, when an OMDb key of your own is set (Settings, \
         VOD). Data from the OMDb API (omdbapi.com); not endorsed by OMDb or IMDb.",
    ),
];

fn logo() -> Arc<Image> {
    static LOGO: OnceLock<Arc<Image>> = OnceLock::new();
    LOGO.get_or_init(|| Arc::new(Image::from_bytes(ImageFormat::Png, crate::assets::LOGO.to_vec()))).clone()
}

/// Date and time in the culture's short format ("g").
pub(super) fn short_date_time(at: &chrono::DateTime<chrono::Local>) -> String {
    let pattern = match culture() {
        "en-GB" => "%d/%m/%Y %H:%M",
        _ => "%d.%m.%Y %H:%M",
    };
    at.format(pattern).to_string()
}

/// Executable modification time, used as the build time.
fn build_time() -> String {
    std::env::current_exe()
        .and_then(std::fs::metadata)
        .and_then(|meta| meta.modified())
        .map(|time| short_date_time(&chrono::DateTime::<chrono::Local>::from(time)))
        .unwrap_or_else(|_| "–".to_owned())
}

/// Interface language, OS and architecture of the process.
fn runtime() -> String {
    let os = match std::env::consts::OS {
        "windows" => "Windows",
        other => other,
    };
    let arch = match std::env::consts::ARCH {
        "x86_64" => "X64",
        "aarch64" => "Arm64",
        "x86" => "X86",
        other => other,
    };
    format!("Rust · GPUI  ·  {os}  ·  {arch}")
}

/// The folder the executable is in.
pub(super) fn program_folder() -> PathBuf {
    std::env::current_exe().ok().and_then(|exe| exe.parent().map(Path::to_path_buf)).unwrap_or_default()
}

impl SettingsView {
    pub(super) fn enter_about(&mut self, _: &mut Context<Self>) {}

    pub(super) fn render_about(&mut self, palette: &Palette, _: &mut Window, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let name = div()
            .flex_1()
            .min_w_0()
            .flex()
            .flex_col()
            .gap(px(3.))
            .child(crate::app::ui::spaced_caps("ALPTRA TV", 2.).text_size(px(18.)).font_weight(gpui::FontWeight::EXTRA_BOLD))
            .child(widgets::line(t("Satellite and internet television for the USB DVB-S2 receiver"), palette))
            .child(
                div()
                    .mt(px(4.))
                    .flex()
                    .gap(px(16.))
                    .child(widgets::hyperlink("about-site", "alptra.xacnio.dev", palette, cx, |_, _, _| widgets::open_url(WEBSITE)))
                    .child(widgets::hyperlink("about-support", t("Support Alptra TV"), palette, cx, |view, window, cx| {
                        view.show_group(SUPPORT_GROUP, window, cx)
                    })),
            );
        let mark = div()
            .py(px(18.))
            .flex()
            .items_center()
            .gap(px(16.))
            .child(img(logo()).w(px(56.)).h(px(56.)).flex_none())
            .child(name)
            .child(crate::app::ui::tabular(crate::app::ui::chip(format!("v{}", env!("CARGO_PKG_VERSION")), palette)));

        let fact = |title: &str, value: String| {
            widgets::item(
                widgets::label(title.to_owned(), "", palette),
                crate::app::ui::tabular(div()).text_size(px(13.)).text_color(palette.text_secondary).child(value),
            )
            .into_any_element()
        };
        let mut out = vec![
            widgets::group(None, None, vec![mark.into_any_element()], palette),
            widgets::group(Some(t("About").into()), None, vec![fact(t("Developer"), DEVELOPER.to_owned())], palette),
            widgets::group(
                Some(t("Version").into()),
                None,
                vec![
                    fact(t("Program"), env!("CARGO_PKG_VERSION").to_owned()),
                    fact(t("Built"), build_time()),
                    fact(t("Runtime"), runtime()),
                ],
                palette,
            ),
        ];
        let paths = [
            (t("Channels and settings"), alptra_engine::catalog::db::default_path(), false),
            (
                t("Internet channels and playlists"),
                alptra_engine::iptv::store::IptvStore::default_path(),
                false,
            ),
            (t("Diagnostic log"), crate::diagnostics::log_path(), false),
            (t("Program folder"), program_folder(), true),
        ];
        let mut rows = Vec::new();
        for (index, (title, path, folder)) in paths.into_iter().enumerate() {
            let shown = path.display().to_string();
            let button = widgets::button(("about-path", index), t("Show in folder"), true, palette, cx, move |_, _, _| {
                widgets::show_in_folder(&path, folder)
            });
            rows.push(widgets::item(widgets::label(title, shown, palette), button).into_any_element());
        }
        out.push(widgets::group(Some(t("Data").into()), None, rows, palette));

        let mut rows: Vec<AnyElement> = COMPONENTS
            .iter()
            .map(|(part, what)| widgets::item(widgets::label(*part, crate::i18n::t_owned(what), palette), div()).into_any_element())
            .collect();
        rows.push(
            widgets::item(
                widgets::label(
                    t("Third-party licences"),
                    t("The licences of the software included in the program, in full."),
                    palette,
                ),
                widgets::button("about-licences", t("Show"), true, palette, cx, |view, _, cx| view.show_licences(cx)),
            )
            .into_any_element(),
        );
        out.push(widgets::group(Some(t("Made with").into()), None, rows, palette));
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn about_short_date_time_has_minutes() {
        let at = chrono::Local::now();
        let text = short_date_time(&at);
        assert!(text.ends_with(&at.format("%H:%M").to_string()));
    }

    #[test]
    fn about_components_name_the_toolkit() {
        assert!(COMPONENTS.iter().any(|(part, _)| *part == "GPUI"));
        assert!(!COMPONENTS.iter().any(|(part, _)| part.contains("WinUI")));
    }
}
