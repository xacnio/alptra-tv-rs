//! YouTube page: playlist playback, transitions between videos, the yt-dlp account, the PO token provider
//! and yt-dlp itself.

use std::path::PathBuf;

use alptra_engine::iptv::store::IptvStore;
use alptra_engine::iptv::youtube::{self as client, AUTOMATIC_QUALITY, FIXED_QUALITY, MAXIMUM_QUALITY};
use gpui::{prelude::*, AnyElement, Context, SharedString, Window};

use super::widgets::{self, ComboItem};
use super::{pot_provider, schema, yt_dlp, SettingsEvent, SettingsView, YOUTUBE_GROUP};
use crate::i18n::t;
use crate::theme::Palette;

const QUALITY_MODE_NAMES: [&str; 3] = ["Automatic", "Maximum resolution", "Fixed resolution"];
const RESOLUTION_VALUES: [i32; 6] = [2160, 1440, 1080, 720, 480, 360];
const RESOLUTION_NAMES: [&str; 6] = ["2160p (4K)", "1440p", "1080p", "720p", "480p", "360p"];
const TRANSITION_SECONDS_VALUES: [i32; 6] = [1, 2, 3, 5, 8, 10];
const CODEC_VALUES: [&str; 4] = ["", "av01", "vp9", "avc1"];
const CODEC_NAMES: [&str; 4] = ["Automatic", "AV1", "VP9", "H.264 (AVC)"];
/// Resolution used when a mode requiring one is chosen and none is stored.
const DEFAULT_RESOLUTION: i32 = 1080;

#[derive(Default)]
pub struct YoutubeState {
    loaded: bool,
    resolution: i32,
    quality_mode: i32,
    codec: String,
    quick_start: bool,
    transition: i32,
    signed_in: bool,
    /// What the last sign-in change came to, until the page is left.
    saying: Option<String>,
    pub(super) pot: pot_provider::PotView,
    pub(super) yt_dlp: yt_dlp::YtDlpView,
}

struct YoutubeRead {
    resolution: i32,
    quality_mode: i32,
    codec: String,
    quick_start: bool,
    transition: i32,
    signed_in: bool,
    yt_dlp_auto_update: bool,
}

/// Cookies file written by the app's own sign-in.
fn cookies_file() -> PathBuf {
    client::cookies_file().unwrap_or_else(|| alptra_engine::data_folder::root().join("youtube-cookies.txt"))
}

fn read_youtube() -> anyhow::Result<YoutubeRead> {
    let store = IptvStore::open(None)?;
    let resolution = store.get_int(client::QUALITY_SETTING_KEY, 0)?;
    let fallback_mode = if resolution > 0 { MAXIMUM_QUALITY } else { AUTOMATIC_QUALITY };
    let authentication = store.get_text(client::AUTHENTICATION_SETTING_KEY, "")?;
    Ok(YoutubeRead {
        resolution,
        quality_mode: store.get_int(client::QUALITY_MODE_SETTING_KEY, fallback_mode)?,
        codec: client::normalize_codec(Some(store.get_text(client::CODEC_SETTING_KEY, "")?.as_str())),
        quick_start: store.get_int(client::QUICK_START_SETTING_KEY, 1)? != 0,
        transition: store.get_int(client::TRANSITION_SECONDS_SETTING_KEY, client::DEFAULT_TRANSITION_SECONDS)?,
        signed_in: authentication.eq_ignore_ascii_case(client::COOKIES_FILE_AUTHENTICATION) && cookies_file().exists(),
        yt_dlp_auto_update: store.get_int(alptra_engine::iptv::yt_dlp::AUTO_UPDATE_SETTING_KEY, 1)? != 0,
    })
}

impl SettingsView {
    pub(super) fn enter_youtube(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        if self.group() == schema::VOD {
            self.enter_vod(cx);
            return;
        }
        self.youtube.saying = None;
        self.load_youtube(cx);
        self.watch_pot(cx);
        self.read_pot(cx);
        self.read_yt_dlp(cx);
    }

    fn load_youtube(&mut self, cx: &mut Context<Self>) {
        self.work(cx, read_youtube, |view, read, cx| {
            match read {
                Ok(read) => {
                    let state = &mut view.youtube;
                    state.resolution = read.resolution;
                    state.quality_mode = read.quality_mode;
                    state.codec = read.codec;
                    state.quick_start = read.quick_start;
                    state.transition = read.transition;
                    state.signed_in = read.signed_in;
                    state.yt_dlp.auto_update = read.yt_dlp_auto_update;
                    state.loaded = true;
                }
                Err(e) => log::warn!("settings: youtube settings could not be read: {e}"),
            }
            cx.notify();
        });
    }

    /// The sign-in window wrote a new session: the page reports it.
    pub fn youtube_signed_in(&mut self, cx: &mut Context<Self>) {
        self.youtube.saying = Some(t("YouTube sign-in was saved.").to_owned());
        if self.group() == YOUTUBE_GROUP {
            self.load_youtube(cx);
        }
        cx.notify();
    }

    pub(super) fn render_youtube(&mut self, palette: &Palette, _: &mut Window, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let mut out = widgets::Cards::new(palette);
        out.push(widgets::note(
            t("These apply to every YouTube playlist channel. Each channel also has settings of its own (round the clock or on from where it was left, hidden videos, SponsorBlock): right-click it in the channel list."),
            palette,
        ));
        if self.youtube.loaded {
            self.youtube_quality(&mut out, palette, cx);
            self.youtube_transition(&mut out, palette, cx);
            self.youtube_account(&mut out, palette, cx);
        }
        self.render_pot_provider(&mut out, palette, cx);
        self.render_yt_dlp(&mut out, palette, cx);
        out.finish()
    }

    fn youtube_quality(&mut self, out: &mut widgets::Cards, palette: &Palette, cx: &mut Context<Self>) {
        out.heading(t("Picture quality"));
        let codec = CODEC_VALUES.iter().position(|v| *v == self.youtube.codec).unwrap_or(0);
        out.row(self.choice_row(
            "youtube-codec",
            t("YouTube video codec"),
            t("Prefer this codec when available. If the video does not offer it, another codec is used. AV1 may need more processing power on older devices."),
            CODEC_NAMES.iter().map(|n| t(n).into()).collect(),
            codec,
            palette,
            cx,
            |view, at, cx| {
                let Some(codec) = CODEC_VALUES.get(at) else { return };
                view.youtube.codec = (*codec).to_owned();
                client::set_preferred_codec(codec);
                cx.notify();
                view.work(cx, move || IptvStore::open(None)?.set_text(client::CODEC_SETTING_KEY, codec), |_, saved, cx| {
                    match saved {
                        Ok(()) => cx.emit(SettingsEvent::Changed(client::QUALITY_SETTING_KEY)),
                        Err(e) => log::warn!("settings: youtube codec not saved: {e}"),
                    }
                });
            },
        ));

        let mode = self.youtube.quality_mode.clamp(AUTOMATIC_QUALITY, FIXED_QUALITY);
        out.row(self.choice_row(
            "youtube-quality-mode",
            t("YouTube quality mode"),
            t("Automatic starts at the best available quality. Maximum resolution sets a ceiling and may step down when the connection cannot keep up. Fixed resolution does not change by itself."),
            QUALITY_MODE_NAMES.iter().map(|n| t(n).into()).collect(),
            mode as usize,
            palette,
            cx,
            |view, at, cx| view.change_quality_mode(at as i32, cx),
        ));

        if mode != AUTOMATIC_QUALITY {
            let at = RESOLUTION_VALUES
                .iter()
                .position(|v| *v == self.youtube.resolution)
                .or_else(|| RESOLUTION_VALUES.iter().position(|v| *v == DEFAULT_RESOLUTION))
                .unwrap_or(0);
            out.row(self.choice_row(
                "youtube-resolution",
                t("YouTube resolution"),
                t(if mode == MAXIMUM_QUALITY {
                    "Playback never goes above this resolution and may step down if its buffer runs out."
                } else {
                    "Playback prefers exactly this resolution and uses the closest lower one when it is unavailable. It does not step down while playing."
                }),
                RESOLUTION_NAMES.iter().map(|n| ComboItem::new(*n)).collect(),
                at,
                palette,
                cx,
                |view, at, cx| view.change_resolution(at, cx),
            ));
        }

        out.row(self.toggle_row(
            "youtube-quick-start",
            t("Quick start"),
            t("A video opens at 360p so the picture comes sooner, then moves up to the quality above a few seconds later without stopping."),
            self.youtube.quick_start,
            palette,
            cx,
            |view, on, cx| {
                view.youtube.quick_start = on;
                cx.notify();
                view.work(cx, move || IptvStore::open(None)?.set_int(client::QUICK_START_SETTING_KEY, i32::from(on)), move |_, saved, _| {
                    match saved {
                        Ok(()) => client::set_quick_start(on),
                        Err(e) => log::warn!("settings: quick start not saved: {e}"),
                    }
                });
            },
        ));
    }

    fn change_quality_mode(&mut self, mode: i32, cx: &mut Context<Self>) {
        if !(AUTOMATIC_QUALITY..=FIXED_QUALITY).contains(&mode) {
            return;
        }
        let stored = self.youtube.resolution;
        let resolution = if stored > 0 { stored } else { DEFAULT_RESOLUTION };
        let store_resolution = mode != AUTOMATIC_QUALITY && stored <= 0;
        self.youtube.quality_mode = mode;
        if store_resolution {
            self.youtube.resolution = resolution;
        }
        cx.notify();
        self.work(
            cx,
            move || -> anyhow::Result<()> {
                let store = IptvStore::open(None)?;
                store.set_int(client::QUALITY_MODE_SETTING_KEY, mode)?;
                if store_resolution {
                    store.set_int(client::QUALITY_SETTING_KEY, resolution)?;
                }
                Ok(())
            },
            move |_, saved, cx| {
                if let Err(e) = saved {
                    log::warn!("settings: youtube quality mode not saved: {e}");
                    return;
                }
                client::set_quality_mode(mode);
                if mode != AUTOMATIC_QUALITY {
                    client::set_maximum_height(resolution);
                }
                cx.emit(SettingsEvent::Changed(client::QUALITY_SETTING_KEY));
            },
        );
    }

    fn change_resolution(&mut self, at: usize, cx: &mut Context<Self>) {
        let Some(&resolution) = RESOLUTION_VALUES.get(at) else { return };
        self.youtube.resolution = resolution;
        cx.notify();
        self.work(cx, move || IptvStore::open(None)?.set_int(client::QUALITY_SETTING_KEY, resolution), move |_, saved, cx| {
            if let Err(e) = saved {
                log::warn!("settings: youtube resolution not saved: {e}");
                return;
            }
            client::set_maximum_height(resolution);
            cx.emit(SettingsEvent::Changed(client::QUALITY_SETTING_KEY));
        });
    }

    fn youtube_transition(&mut self, out: &mut widgets::Cards, palette: &Palette, cx: &mut Context<Self>) {
        // The transition effect comes from the channel change setting (Appearance); only its duration is YouTube's.
        if self.int("channel_transition") == 0 {
            return;
        }
        out.heading(t("Between videos"));
        let at = TRANSITION_SECONDS_VALUES
            .iter()
            .position(|v| *v == self.youtube.transition)
            .or_else(|| TRANSITION_SECONDS_VALUES.iter().position(|v| *v == client::DEFAULT_TRANSITION_SECONDS))
            .unwrap_or(0);
        out.row(self.choice_row(
            "youtube-transition",
            t("Transition length"),
            t("The effect is the one chosen for channel changes, in Appearance. The next video starts while the last seconds of the one before are still playing, and the sounds cross over for as long as this."),
            TRANSITION_SECONDS_VALUES.iter().map(|s| ComboItem::new(format!("{s} s"))).collect(),
            at,
            palette,
            cx,
            |view, at, cx| {
                let Some(&seconds) = TRANSITION_SECONDS_VALUES.get(at) else { return };
                view.youtube.transition = seconds;
                cx.notify();
                view.work(
                    cx,
                    move || IptvStore::open(None)?.set_int(client::TRANSITION_SECONDS_SETTING_KEY, seconds),
                    move |_, saved, _| match saved {
                        Ok(()) => client::set_transition_seconds(seconds),
                        Err(e) => log::warn!("settings: transition length not saved: {e}"),
                    },
                );
            },
        ));
    }

    fn youtube_account(&mut self, out: &mut widgets::Cards, palette: &Palette, cx: &mut Context<Self>) {
        out.heading(t("YouTube sign-in"));
        out.push(
            widgets::note(
                t("Sign in in Alptra TV's own browser. The session is kept only in the application's data folder; cookies are never read from Edge, Chrome, Firefox or another browser."),
                palette,
            )
            .into_any_element(),
        );
        out.push(
            widgets::note(
                t("Videos are opened without your account first: that way YouTube offers every quality, including its AI-upscaled ones. The account is used when YouTube asks for a sign-in (age, members, robot check). The quality menu shows which session and format are in use."),
                palette,
            )
            .into_any_element(),
        );

        let signed_in = self.youtube.signed_in;
        let mut buttons = gpui::div().flex().gap(gpui::px(6.)).child(widgets::button(
            "youtube-sign-in",
            t(if signed_in { "Change account..." } else { "Sign in..." }),
            true,
            palette,
            cx,
            |_, _, cx| cx.emit(SettingsEvent::YoutubeSignInRequested),
        ));
        if signed_in {
            buttons = buttons.child(widgets::button("youtube-sign-out", t("Sign out"), true, palette, cx, |view, _, cx| {
                view.remove_youtube_account(cx)
            }));
        }
        let detail = self.youtube.saying.clone().unwrap_or_else(|| {
            t(if signed_in { "Your YouTube sign-in is ready." } else { "No YouTube account is connected." }).to_owned()
        });
        out.row(widgets::entry(widgets::label(t("YouTube session"), detail, palette), buttons, palette).into_any_element());
    }

    fn remove_youtube_account(&mut self, cx: &mut Context<Self>) {
        self.work(
            cx,
            || -> anyhow::Result<()> {
                let file = cookies_file();
                if file.exists() {
                    std::fs::remove_file(&file)?;
                }
                IptvStore::open(None)?.set_text(client::AUTHENTICATION_SETTING_KEY, "")?;
                Ok(())
            },
            |view, removed, cx| {
                match removed {
                    Ok(()) => {
                        client::set_authentication("");
                        client::forget_limits();
                        cx.emit(SettingsEvent::Changed(client::QUALITY_SETTING_KEY));
                        view.youtube.signed_in = false;
                        view.youtube.saying = Some(t("YouTube sign-in was removed.").to_owned());
                    }
                    Err(e) => {
                        log::warn!("youtube sign-in removal failed: {e}");
                        view.youtube.saying = Some(t("The YouTube sign-in could not be removed.").to_owned());
                        view.load_youtube(cx);
                    }
                }
                cx.notify();
            },
        );
    }

    // --- rows shared with the PO token and yt-dlp sections ---

    /// A row with a choice list on its right.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn choice_row(
        &mut self,
        id: &'static str,
        title: &str,
        description: &str,
        items: Vec<ComboItem>,
        selected: usize,
        palette: &Palette,
        cx: &mut Context<Self>,
        on_choose: impl Fn(&mut SettingsView, usize, &mut Context<SettingsView>) + 'static,
    ) -> AnyElement {
        let choice = widgets::combo(self, id, items, Some(selected), 220., true, palette, cx, move |view, at, _, cx| {
            on_choose(view, at, cx)
        });
        widgets::item(widgets::label(title.to_owned(), description.to_owned(), palette), choice).into_any_element()
    }

    /// A row with a switch on its right.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn toggle_row(
        &mut self,
        id: &'static str,
        title: &str,
        description: &str,
        on: bool,
        palette: &Palette,
        cx: &mut Context<Self>,
        on_change: impl Fn(&mut SettingsView, bool, &mut Context<SettingsView>) + 'static,
    ) -> AnyElement {
        let switch = widgets::toggle(SharedString::from(id), on, true, palette, cx, move |view, on, _, cx| on_change(view, on, cx));
        widgets::item(widgets::label(title.to_owned(), description.to_owned(), palette), switch).into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_lists_match_their_values() {
        assert_eq!(RESOLUTION_VALUES.len(), RESOLUTION_NAMES.len());
        assert_eq!(CODEC_VALUES.len(), CODEC_NAMES.len());
        assert!(RESOLUTION_VALUES.contains(&DEFAULT_RESOLUTION));
        assert!(TRANSITION_SECONDS_VALUES.contains(&client::DEFAULT_TRANSITION_SECONDS));
        for codec in CODEC_VALUES {
            assert_eq!(client::normalize_codec(Some(codec)), codec);
        }
    }
}
