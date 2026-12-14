//! Subtitles over the picture: the track chosen from the menu or by the language settings, in the chosen look.
//!
//! Text subtitles are drawn in the chosen font; picture subtitles are read back into words where Windows can,
//! else redrawn from their pixels (see [`super::subtitle_art`]). Tracks are held by stream number; hiding
//! keeps the decoder running, so showing them again is immediate.

use std::sync::Arc;
use std::time::Duration;

use alptra_engine::catalog::languages;
use alptra_player::{MediaInfo, Subtitle, SubtitleBitmap};
use gpui::{div, img, prelude::*, px, AnyElement, Context, FontWeight, RenderImage};

use super::subtitle_art::{self, Art, Source};
use super::subtitle_style::SubtitleStyle;
use super::tv;
use super::AlptraApp;
use crate::theme::a;

#[derive(Default)]
pub struct Subtitles {
    /// Shown at all; a track keeps decoding while this is off.
    pub visible: bool,
    /// The track chosen on this channel, by stream number.
    pub chosen: Option<i32>,
    /// The last subtitle due, shown or not.
    caught: Option<Arc<Subtitle>>,
    shown: Option<Shown>,
    /// What a bitmap on screen was drawn from, to draw it again when the look changes.
    drawn_from: Option<Arc<SubtitleBitmap>>,
    revision: u64,
    /// The look as the settings have it, with a moving slider's value in it.
    pub style: SubtitleStyle,
    /// Language preferences, first choice first; empty for none.
    pub audio_languages: Vec<String>,
    pub languages: Vec<String>,
}

enum Shown {
    Text(String),
    Art(Arc<Art>, Arc<RenderImage>),
}

/// What a picture subtitle becomes once looked at: its words, or its redrawn picture.
enum Made {
    Words(String),
    Picture(Art),
    Nothing,
}

impl Subtitles {
    pub fn new(visible: bool) -> Self {
        Self { visible, ..Default::default() }
    }
}

/// The first track whose language is one the settings ask for, preferences in order.
pub fn preferred<'a, T>(tracks: &'a [T], language: impl Fn(&T) -> Option<&str>, wanted: &[String]) -> Option<&'a T> {
    wanted
        .iter()
        .filter(|w| !w.is_empty())
        .find_map(|w| tracks.iter().find(|track| languages::same(language(track), w)))
}

/// The text layer's measures in a picture at `picture` on a stage `stage_height` tall: font size, outline
/// thickness and where the foot of the words goes.
pub fn text_measures(style: &SubtitleStyle, picture: (f32, f32, f32, f32), stage_height: f32) -> (f32, f32, f32) {
    let (_, top, _, height) = picture;
    let stage_height = stage_height.max(180.);
    // Words are drawn for the stage and placed on the picture, at the size asked for.
    let across = height / stage_height;
    let scale = style.scale_percent as f32 / 100.;
    let size = (stage_height * 0.055).max(12.) * across * scale;
    let outline = style.outline_width() as f32 * across * scale;
    let foot = if style.bottom_margin_percent > 0 {
        top + height * (1. - style.bottom_margin_percent as f32 / 100.)
    } else {
        top + height - height / 12.
    };
    (size, outline, foot)
}

fn to_source(bitmap: &SubtitleBitmap) -> Source {
    Source {
        canvas_width: bitmap.canvas_width as i32,
        canvas_height: bitmap.canvas_height as i32,
        x: bitmap.x,
        y: bitmap.y,
        width: bitmap.width as i32,
        height: bitmap.height as i32,
        bgra: bitmap.bgra.clone(),
    }
}

/// Copyright mode: each line a soft smudge of about its length where the words would be.
fn blurred_lines(text: &str, colour: u32, size: f32, (left, top, width, _): (f32, f32, f32, f32), foot: f32) -> AnyElement {
    let line_h = size * 1.25;
    let most = width * 0.9;
    let lines = text.lines().filter(|line| !line.trim().is_empty()).map(|line| {
        let long = (line.chars().count() as f32 * size * 0.52).clamp(size, most);
        div().h(px(line_h)).flex().items_center().child(
            div()
                .w(px(long))
                .h(px(size * 0.7))
                .rounded(px(size))
                .bg(a(colour, 0.35))
                .shadow(crate::app::glass::glow(a(colour, 0.6), size * 0.6)),
        )
    });
    div()
        .absolute()
        .left(px(left))
        .w(px(width))
        .top(px(top))
        .h(px((foot - top).max(0.)))
        .flex()
        .flex_col()
        .justify_end()
        .items_center()
        .children(lines)
        .into_any_element()
}

fn picture_of(art: &Art) -> Option<Arc<RenderImage>> {
    let (width, height) = (art.pixel_width as u32, art.pixel_height as u32);
    let buffer = if super::copyright::on() {
        let (small, w, h) = super::copyright::obscure(&art.straight_bgra(), width, height, 4, 3.);
        image::RgbaImage::from_raw(w, h, small)?
    } else {
        image::RgbaImage::from_raw(width, height, art.straight_bgra())?
    };
    Some(Arc::new(RenderImage::new(vec![image::Frame::new(buffer)])))
}

impl AlptraApp {
    /// The player's subtitle news. True where the event was only that.
    pub(super) fn subtitle_player_event(&mut self, event: &alptra_player::Event, cx: &mut Context<Self>) -> bool {
        match event {
            alptra_player::Event::Subtitle(subtitle) => {
                self.subtitles.caught = subtitle.clone();
                if self.subtitles.visible {
                    self.present_subtitle(subtitle.clone(), cx);
                }
                true
            }
            alptra_player::Event::SubtitleTrack(track) => {
                log::info!("subtitle track {} opened", track.map_or("none".into(), |t| t.to_string()));
                true
            }
            alptra_player::Event::Opened(info) => {
                self.apply_language_preferences(info);
                false
            }
            // Nothing is due while nothing plays; the last subtitle would stand over a still.
            alptra_player::Event::State(state) => {
                if *state != alptra_player::State::Playing {
                    self.clear_subtitle(cx);
                }
                false
            }
            _ => false,
        }
    }

    /// The tracks the settings ask for, or the one chosen on this channel before its input reopened.
    /// A broadcast's track order is arbitrary, so nothing is forced when nothing is asked for.
    fn apply_language_preferences(&mut self, info: &MediaInfo) {
        let Some(playing) = &self.tv.player else { return };
        let player = &playing.player;
        if let Some(sound) = preferred(&info.audio, |t| t.language.as_deref(), &self.subtitles.audio_languages) {
            if Some(sound.index) != player.audio_track() && player.set_audio_track(sound.index) {
                log::info!("audio by preference: #{} {}", sound.index, sound.language.as_deref().unwrap_or(""));
                self.tv.audio_track = Some(sound.index);
            }
        }
        let names: Vec<String> = info
            .subtitles
            .iter()
            .map(|s| format!("#{} {} {}", s.index, s.language.as_deref().unwrap_or(""), s.codec))
            .collect();
        log::info!("tracks: {} audio, {} subtitles [{}]", info.audio.len(), info.subtitles.len(), names.join(" | "));
        if let Some(chosen) = self.subtitles.chosen.filter(|c| self.subtitles.visible && info.subtitles.iter().any(|s| s.index == *c)) {
            player.set_subtitle_track(Some(chosen));
            return;
        }
        if let Some(text) = preferred(&info.subtitles, |t| t.language.as_deref(), &self.subtitles.languages) {
            if Some(text.index) != player.subtitle_track() {
                log::info!("subtitle by preference: #{} {}", text.index, text.language.as_deref().unwrap_or(""));
                player.set_subtitle_track(Some(text.index));
            }
        }
    }

    /// A track from the menu; None turns subtitles off without closing the decoder.
    pub(super) fn choose_subtitles(&mut self, index: Option<i32>, cx: &mut Context<Self>) {
        let Some(index) = index else {
            self.subtitles.visible = false;
            self.hide_subtitle(cx);
            return;
        };
        self.subtitles.visible = true;
        self.subtitles.chosen = Some(index);
        let Some(playing) = &self.tv.player else { return };
        if playing.player.subtitle_track() == Some(index) {
            // It has been decoding all along: what is due now is only shown.
            let caught = self.subtitles.caught.clone();
            self.present_subtitle(caught, cx);
        } else {
            log::info!("subtitle track {index} asked for");
            playing.player.set_subtitle_track(Some(index));
            self.subtitles.caught = None;
            self.hide_subtitle(cx);
        }
        cx.notify();
    }

    /// A new channel starts with the settings' choice of tracks, and nothing on screen.
    pub(super) fn forget_chosen_subtitles(&mut self, cx: &mut Context<Self>) {
        self.subtitles.chosen = None;
        self.clear_subtitle(cx);
    }

    fn present_subtitle(&mut self, subtitle: Option<Arc<Subtitle>>, cx: &mut Context<Self>) {
        match subtitle.as_deref() {
            None => self.hide_subtitle(cx),
            Some(Subtitle::Text(text)) => self.show_text_subtitle(text.trim().to_owned(), cx),
            Some(Subtitle::Bitmap(bitmap)) => self.show_bitmap_subtitle(Arc::new(bitmap.clone()), cx),
        }
    }

    fn show_text_subtitle(&mut self, text: String, cx: &mut Context<Self>) {
        if matches!(&self.subtitles.shown, Some(Shown::Text(shown)) if *shown == text) {
            return;
        }
        self.subtitles.revision += 1;
        self.subtitles.drawn_from = None;
        if text.is_empty() {
            self.set_shown(None, cx);
        } else {
            self.set_shown(Some(Shown::Text(text)), cx);
        }
    }

    /// A picture subtitle: its words where they can be read, drawn at the screen's own resolution; its
    /// picture redrawn otherwise.
    fn show_bitmap_subtitle(&mut self, bitmap: Arc<SubtitleBitmap>, cx: &mut Context<Self>) {
        self.subtitles.revision += 1;
        let revision = self.subtitles.revision;
        let style = self.subtitles.style;
        let source = bitmap.clone();
        tv::work(
            cx,
            move || match super::subtitle_ocr::recognize(&source) {
                Some(words) => Made::Words(words),
                None => subtitle_art::compose(&to_source(&source), &style).map_or(Made::Nothing, Made::Picture),
            },
            move |app, made, cx| {
                if app.subtitles.revision != revision {
                    return;
                }
                match made {
                    Made::Words(words) => {
                        log::info!("subtitle OCR: {}", words.replace('\n', " "));
                        app.subtitles.drawn_from = None;
                        app.set_shown(Some(Shown::Text(words)), cx);
                    }
                    Made::Picture(art) => {
                        app.subtitles.drawn_from = Some(bitmap);
                        let shown = picture_of(&art).map(|image| Shown::Art(Arc::new(art), image));
                        app.set_shown(shown, cx);
                    }
                    Made::Nothing => app.set_shown(None, cx),
                }
            },
        );
    }

    /// The picture subtitle on screen drawn again after its look changed; quick changes are coalesced.
    pub(super) fn redraw_subtitle(&mut self, cx: &mut Context<Self>) {
        let Some(bitmap) = self.subtitles.drawn_from.clone() else { return };
        self.subtitles.revision += 1;
        let revision = self.subtitles.revision;
        tv::after(cx, Duration::from_millis(35), move |app, cx| {
            if app.subtitles.revision != revision {
                return;
            }
            let style = app.subtitles.style;
            tv::work(
                cx,
                move || subtitle_art::compose(&to_source(&bitmap), &style),
                move |app, art, cx| {
                    if app.subtitles.revision != revision {
                        return;
                    }
                    let shown = art.and_then(|art| picture_of(&art).map(|image| Shown::Art(Arc::new(art), image)));
                    app.set_shown(shown, cx);
                },
            );
        });
    }

    fn set_shown(&mut self, shown: Option<Shown>, cx: &mut Context<Self>) {
        if let Some(Shown::Art(_, image)) = std::mem::replace(&mut self.subtitles.shown, shown) {
            cx.defer(move |cx| cx.drop_image(image, None));
        }
        cx.notify();
    }

    /// Hidden, without closing the decoder or forgetting what it has.
    pub(super) fn hide_subtitle(&mut self, cx: &mut Context<Self>) {
        self.subtitles.revision += 1;
        self.subtitles.drawn_from = None;
        self.set_shown(None, cx);
    }

    /// Nothing on screen: a channel change, a stop.
    pub(super) fn clear_subtitle(&mut self, cx: &mut Context<Self>) {
        self.subtitles.caught = None;
        if self.subtitles.shown.is_some() {
            self.hide_subtitle(cx);
        }
    }

    /// The look from the settings changed, or one of its sliders moved.
    pub(super) fn set_subtitle_style(&mut self, style: SubtitleStyle, cx: &mut Context<Self>) {
        let previous = std::mem::replace(&mut self.subtitles.style, style);
        if previous.changes_bitmap(&style) && matches!(self.subtitles.shown, Some(Shown::Art(..))) {
            self.redraw_subtitle(cx);
        }
        cx.notify();
    }

    /// The language settings, read again after one changed.
    pub(super) fn reread_track_languages(&mut self, cx: &mut Context<Self>) {
        tv::work(cx, read_languages, |app, (audio, subtitles), _| {
            app.subtitles.audio_languages = audio;
            app.subtitles.languages = subtitles;
        });
    }

    /// The subtitle over the picture at `picture` (left, top, width, height) on a stage `stage_height` tall.
    pub(super) fn subtitle_layer(&self, picture: (f32, f32, f32, f32), stage_height: f32) -> Option<AnyElement> {
        let shown = self.subtitles.shown.as_ref()?;
        let style = self.subtitles.style;
        let opacity = style.opacity_percent as f32 / 100.;
        let box_colour = a(style.background_colour(), style.background_opacity_percent as f32 / 100.);
        let layer = div().absolute().inset_0().opacity(opacity);
        match shown {
            Shown::Art(art, image) => {
                let ([left, top, width, height], back) = subtitle_art::place(art, picture, &style)?;
                Some(
                    layer
                        .when(style.background, |s| {
                            s.child(
                                div()
                                    .absolute()
                                    .left(px(back[0]))
                                    .top(px(back[1]))
                                    .w(px(back[2]))
                                    .h(px(back[3]))
                                    .rounded(px(6.))
                                    .bg(box_colour),
                            )
                        })
                        .child(img(image.clone()).absolute().left(px(left)).top(px(top)).w(px(width)).h(px(height)))
                        .into_any_element(),
                )
            }
            Shown::Text(text) => {
                let (left, top, width, _) = picture;
                let (size, outline, foot) = text_measures(&style, picture, stage_height);
                let colour = if style.recolour_text() { style.text_colour() } else { 0xffffff };
                if super::copyright::on() {
                    return Some(layer.child(blurred_lines(text, colour, size, picture, foot)).into_any_element());
                }
                let words = |colour: u32, alpha: f32| {
                    div()
                        .w_full()
                        .text_center()
                        .font_family(style.font_name())
                        .text_size(px(size))
                        .line_height(px(size * 1.25))
                        .when(style.bold, |s| s.font_weight(FontWeight::BOLD))
                        .text_color(a(colour, alpha))
                        .child(text.clone())
                };
                // The edge and the shadow are the words again, behind them.
                let mut lettering = div().relative().max_w(px(width * 0.9));
                if style.shadow {
                    let fall = (outline.max(2.)) + 1.;
                    lettering = lettering.child(words(0x000000, 0.65).absolute().left(px(fall)).top(px(fall)));
                }
                if outline > 0. {
                    let steps = (outline.ceil() as i32).max(1);
                    for ring in 1..=steps {
                        let r = outline * ring as f32 / steps as f32;
                        for (dx, dy) in [(-1., -1.), (0., -1.), (1., -1.), (-1., 0.), (1., 0.), (-1., 1.), (0., 1.), (1., 1.)] {
                            let (x, y): (f32, f32) = (dx, dy);
                            let scale = if x != 0. && y != 0. { std::f32::consts::FRAC_1_SQRT_2 } else { 1. };
                            lettering = lettering.child(
                                words(style.outline_colour(), 1.).absolute().left(px(x * r * scale)).top(px(y * r * scale)),
                            );
                        }
                    }
                }
                lettering = lettering.child(words(colour, 1.));
                let padding = (size * 0.3).max(4.);
                let plate = div()
                    .px(px(padding))
                    .py(px(padding / 2.))
                    .when(style.background, |s| s.rounded(px(6.)).bg(box_colour))
                    .child(lettering);
                Some(
                    layer
                        .child(
                            div()
                                .absolute()
                                .left(px(left))
                                .w(px(width))
                                .top(px(top))
                                .h(px((foot - top).max(0.)))
                                .flex()
                                .flex_col()
                                .justify_end()
                                .items_center()
                                .child(plate),
                        )
                        .into_any_element(),
                )
            }
        }
    }

    /// Whether the channel on screen carries a subtitle track, for the badge.
    pub(super) fn has_subtitles(&self) -> bool {
        self.tv.current.is_some() && self.tv.media.as_ref().is_some_and(|m| !m.subtitles.is_empty())
    }
}

/// The sound and subtitle languages the settings ask for, first choice first.
pub fn read_languages() -> (Vec<String>, Vec<String>) {
    use alptra_engine::catalog::ChannelCatalog;
    let Ok(catalog) = ChannelCatalog::open(None) else { return Default::default() };
    let read = |keys: [&str; 2]| -> Vec<String> {
        keys.iter().map(|key| catalog.setting_text(key, languages::NO_PREFERENCE)).filter(|c| !c.is_empty()).collect()
    };
    (
        read(["default_audio_language_code", "audio_language_2"]),
        read(["default_subtitle_language_code", "subtitle_language_2"]),
    )
}

/// The look as the settings have saved it.
pub fn read_style() -> SubtitleStyle {
    use alptra_engine::catalog::ChannelCatalog;
    match ChannelCatalog::open(None) {
        Ok(catalog) => SubtitleStyle::read(|key| Some(catalog.setting_int(key, i32::MIN)).filter(|v| *v != i32::MIN)),
        Err(_) => SubtitleStyle::default(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preferences_in_order() {
        fn language<'a>(track: &'a (&'static str, i32)) -> Option<&'a str> {
            Some(track.0)
        }
        let tracks = [("eng", 1), ("tur", 2), ("ger", 3)];
        let wanted = |codes: &[&str]| codes.iter().map(|c| c.to_string()).collect::<Vec<_>>();
        assert_eq!(preferred(&tracks, language, &wanted(&["tr", "en"])).map(|t| t.1), Some(2));
        assert_eq!(preferred(&tracks, language, &wanted(&["fra", "deu"])).map(|t| t.1), Some(3));
        assert!(preferred(&tracks, language, &[]).is_none());
        assert!(preferred(&tracks, language, &wanted(&[""])).is_none());
    }

    #[test]
    fn words_are_measured_for_the_picture() {
        let style = SubtitleStyle::default();
        let (size, outline, foot) = text_measures(&style, (0., 0., 1600., 900.), 900.);
        assert!((size - 49.5).abs() < 1e-3);
        assert_eq!(outline, 2.);
        assert!((foot - 900. * 0.92).abs() < 1e-3);
        let at_broadcast = style.with("subtitle_margin", 0).with("subtitle_scale", 50);
        let (size, _, foot) = text_measures(&at_broadcast, (0., 100., 800., 450.), 900.);
        assert!((size - 900. * 0.055 * 0.5 * 0.5).abs() < 1e-3);
        assert!((foot - (100. + 450. - 37.5)).abs() < 1e-3);
    }
}
