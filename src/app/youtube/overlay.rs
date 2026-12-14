//! Overlays of playlist and film channels: transition between videos, segment skip offer, up-next card,
//! seek jump indicator and robot-check offer.

use std::io::Read;
use std::sync::Arc;
use std::time::{Duration, Instant};

use alptra_engine::iptv::refresher::DEFAULT_USER_AGENT;
use gpui::{div, img, prelude::*, px, surface, AnyElement, Context, FontWeight, Image, ObjectFit, SharedTexture};

use super::super::logos::format_of;
use super::super::tv;
use super::super::glass;
use super::super::ui::{self, icon, ButtonKind};
use super::{media, sponsor, AlptraApp, Youtube};
use crate::i18n::{f, t};
use crate::theme::Palette;

/// How long before a video ends the up-next card shows.
const UP_NEXT_SECONDS: f64 = 10.0;
/// Pictures narrower than this have no room for the card.
const UP_NEXT_NARROWEST: f32 = 420.;
const LARGEST_THUMBNAIL: u64 = 2 * 1024 * 1024;

/// The card's next item.
#[derive(Clone, Debug)]
pub struct UpNext {
    key: String,
    title: String,
    image: String,
    /// Film posters are portrait; video thumbnails are 16:9.
    poster: bool,
    left: f64,
}

impl Youtube {
    pub fn up_next_clear(&mut self) {
        self.up_next = None;
    }
}

/// A thumbnail or poster, fetched once; the card requests nothing else from YouTube.
fn fetch_image(address: &str) -> Option<Arc<Image>> {
    let agent = ureq::AgentBuilder::new().timeout(Duration::from_secs(10)).user_agent(DEFAULT_USER_AGENT).build();
    let response = agent.get(address).call().ok()?;
    let mut bytes = Vec::new();
    response.into_reader().take(LARGEST_THUMBNAIL + 1).read_to_end(&mut bytes).ok()?;
    if bytes.is_empty() || bytes.len() as u64 > LARGEST_THUMBNAIL {
        return None;
    }
    let format = format_of(&bytes)?;
    Some(Arc::new(Image::from_bytes(format, bytes)))
}

impl AlptraApp {
    /// The next video or film and the seconds until it starts, while the card is due.
    fn up_next_due(&self) -> Option<UpNext> {
        let generation = self.tv.generation();
        if self.tv.paused || self.youtube.picture_width < UP_NEXT_NARROWEST || !self.tv.picture_ready {
            return None;
        }
        if let Some(on_air) = self.youtube.on_air.as_ref().filter(|o| o.generation == generation) {
            let count = on_air.state.videos.len();
            if count < 2 || self.youtube.handover.transition.is_some() || self.youtube.changing_video {
                return None;
            }
            let spot = self.clock_spot(&on_air.state);
            // Counts down to where the next video starts: with a transition, that long before the end.
            let left = spot.left - self.transition_lead();
            if spot.index != on_air.index || left <= 0.0 || left > UP_NEXT_SECONDS {
                return None;
            }
            let next = &on_air.state.videos[(on_air.index + 1) % count];
            return Some(UpNext {
                key: next.id.clone(),
                title: next.title.clone(),
                image: media::thumbnail_address(&next.id),
                poster: false,
                left,
            });
        }
        let on_air = self.youtube.movie.as_ref().filter(|m| m.generation == generation)?;
        let count = on_air.state.items.len();
        if count < 2 || self.youtube.movie_changing {
            return None;
        }
        // A film advances when the player reaches its end: the player's time, not the schedule's.
        let player = &self.tv.player.as_ref()?.player;
        if player.state() != alptra_player::State::Playing {
            return None;
        }
        let left = player.duration()? - player.position()?;
        if left <= 0.0 || left > UP_NEXT_SECONDS {
            return None;
        }
        let next = &on_air.state.items[(on_air.index + 1) % count];
        Some(UpNext {
            key: format!("film:{}", next.item_id),
            title: next.title.clone(),
            image: next.poster_url.clone(),
            poster: true,
            left,
        })
    }

    pub(super) fn update_up_next(&mut self, cx: &mut Context<Self>) {
        let due = self.up_next_due();
        let changed = due.as_ref().map(|d| (&d.key, d.left.ceil() as i64))
            != self.youtube.up_next.as_ref().map(|d| (&d.key, d.left.ceil() as i64));
        if let Some(next) = &due {
            if self.youtube.up_next.as_ref().is_none_or(|shown| shown.key != next.key) {
                log::info!("up next {}, {:.1} s left", next.key, next.left);
            }
            if !next.image.is_empty() && !self.youtube.thumbnails.contains_key(&next.image) {
                let address = next.image.clone();
                self.youtube.thumbnails.insert(address.clone(), None);
                tv::work(cx, {
                    let address = address.clone();
                    move || fetch_image(&address)
                }, move |app, image, cx| {
                    app.youtube.thumbnails.insert(address, image);
                    cx.notify();
                });
            }
        } else if self.youtube.up_next.is_some() {
            self.youtube.thumbnails.clear();
        }
        self.youtube.up_next = due;
        if changed {
            cx.notify();
        }
    }

    /// All playlist/film overlays over the picture at `left`, `top`, `w` x `h` on the stage.
    #[allow(clippy::too_many_arguments)]
    pub(in crate::app) fn youtube_overlays(
        &mut self,
        left: f32,
        top: f32,
        w: f32,
        h: f32,
        bar_lift: f32,
        palette: &Palette,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        self.youtube.picture_width = w;
        let mut layers = Vec::new();
        if let Some(layer) = self.outgoing_layer(left, top, w, h) {
            layers.push(layer);
        }
        if let Some(card) = self.up_next_card(left, top, w) {
            layers.push(card);
        }
        if let Some(hint) = self.seek_hint(left, top, w, h) {
            layers.push(hint);
        }
        let mut corner = Vec::new();
        if let Some(button) = self.sponsor_button(palette, cx) {
            corner.push(button);
        }
        if let Some(button) = self.robot_button(palette, cx) {
            corner.push(button);
        }
        if !corner.is_empty() {
            layers.push(
                div()
                    .absolute()
                    .left(px(left))
                    .top(px(top))
                    .w(px(w))
                    .h(px(h))
                    .pb(px(16. + bar_lift))
                    .pr(px(16.))
                    .flex()
                    .flex_col()
                    .items_end()
                    .justify_end()
                    .gap(px(8.))
                    .children(corner)
                    .into_any_element(),
            );
        }
        layers
    }

    /// Previous and next video, drawn over the picture by the running transition.
    fn outgoing_layer(&self, left: f32, top: f32, w: f32, h: f32) -> Option<AnyElement> {
        let (frame, player) = self.transition_frame().filter(|_| !crate::app::copyright::on())?;
        let texture_of = |player: &alptra_player::Player| {
            player.surface().map(|info| SharedTexture { handle: info.handle, id: info.id, width: info.width, height: info.height })
        };
        let outgoing = texture_of(player)?;
        let incoming = self.tv.player.as_ref().and_then(|p| texture_of(&p.player));
        // One picture in the box: offset by a share of its width and scaled about its centre.
        let picture = |texture: SharedTexture, x: f32, scale: f32, opacity: f32| {
            let (sw, sh) = (w * scale, h * scale);
            div()
                .absolute()
                .left(px(x * w + (w - sw) / 2.))
                .top(px((h - sh) / 2.))
                .w(px(sw))
                .h(px(sh))
                .opacity(opacity.clamp(0.0, 1.0))
                .child(surface(texture).size_full().object_fit(ObjectFit::Contain))
        };
        let mut layer = div()
            .absolute()
            .left(px(left))
            .top(px(top))
            .w(px(w))
            .h(px(h))
            .overflow_hidden()
            .rounded(px(ui::RADIUS_PANEL - 1.))
            .bg(glass::picture_ground().opacity(frame.black));
        if frame.outgoing > 0.0 {
            layer = layer.child(picture(outgoing, frame.outgoing_x, frame.outgoing_scale, frame.outgoing));
        }
        if let Some(incoming) = incoming.filter(|_| frame.incoming > 0.0) {
            match frame.wipe {
                // The edge comes in from the right; the picture underneath stays still.
                Some(shown) => {
                    let width = w * shown;
                    layer = layer.child(
                        div()
                            .absolute()
                            .left(px(w - width))
                            .top_0()
                            .w(px(width))
                            .h(px(h))
                            .overflow_hidden()
                            .child(picture(incoming, -(w - width) / w, 1.0, 1.0)),
                    );
                }
                None => layer = layer.child(picture(incoming, frame.incoming_x, frame.incoming_scale, frame.incoming)),
            }
        }
        Some(layer.into_any_element())
    }

    fn up_next_card(&self, left: f32, top: f32, w: f32) -> Option<AnyElement> {
        let next = self.youtube.up_next.as_ref()?;
        let count = (next.left.ceil() as i64).clamp(1, UP_NEXT_SECONDS as i64);
        let image = self.youtube.thumbnails.get(&next.image).cloned().flatten();
        let frame_w = if next.poster { 44. } else { 112. };
        let over = Palette::picture();
        // Countdown ring that empties with the remaining seconds.
        let share = (next.left / UP_NEXT_SECONDS).clamp(0.0, 1.0) as f32;
        let ring = div()
            .relative()
            .size(px(34.))
            .flex_none()
            .rounded_full()
            .bg(glass::shade(0.55))
            .shadow(glass::glow(over.sky.opacity(0.45), 10.))
            .child(div().absolute().inset_0().child(ui::signal_ring(Some(share), 34., 3., over.sky, glass::ink(0.16))))
            .child(
                ui::tabular(div())
                    .absolute()
                    .inset_0()
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_size(px(13.))
                    .font_weight(FontWeight::EXTRA_BOLD)
                    .text_color(glass::ink(1.))
                    .child(count.to_string()),
            );
        let frame = div()
            .relative()
            .flex_none()
            .w(px(frame_w))
            .h(px(63.))
            .rounded(px(ui::RADIUS_CONTROL))
            .bg(glass::picture_ground())
            .border_1()
            .border_color(glass::picture_edge())
            .flex()
            .items_center()
            .justify_center()
            .when_some(image, |s, image| {
                // Images are not clipped by the parent's rounded corners; they get their own.
                s.child(div().absolute().inset_0().child(img(image).size_full().rounded(px(ui::RADIUS_CONTROL)).object_fit(ObjectFit::Cover)))
            })
            .child(ring);
        let right = left + w - 12.;
        Some(
            div()
                .absolute()
                .top(px(top + 12.))
                .left(px((right - 340.).max(left)))
                .w(px(340.))
                .flex()
                .justify_end()
                .child(
                    ui::floating_glass()
                        .max_w(px(340.))
                        .p(px(8.))
                        .pr(px(14.))
                        .rounded(px(ui::RADIUS_PANEL))
                        .flex()
                        .items_center()
                        .gap(px(12.))
                        .child(frame)
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .flex()
                                .flex_col()
                                .gap(px(3.))
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap(px(5.))
                                        .text_size(px(10.5))
                                        .font_weight(FontWeight::EXTRA_BOLD)
                                        .text_color(over.sky)
                                        .child(icon("skip-forward", 11.))
                                        .child(crate::i18n::upper(t("Up next"))),
                                )
                                .child(
                                    div()
                                        .text_size(px(13.))
                                        .font_weight(FontWeight::BOLD)
                                        .text_color(glass::ink(1.))
                                        .line_clamp(2)
                                        .child(next.title.clone()),
                                ),
                        ),
                )
                .into_any_element(),
        )
    }

    /// Seek jump indicator on its side, halfway down the picture.
    fn seek_hint(&self, left: f32, top: f32, w: f32, h: f32) -> Option<AnyElement> {
        let controls = &self.youtube.controls;
        let (direction, seconds) = controls.hint?;
        if !controls.ramping() && controls.hint_until.is_none_or(|until| Instant::now() >= until) {
            return None;
        }
        const INSET: f32 = 32.;
        let (width, height) = (128., 64.);
        let x = if direction > 0 { left + w - INSET - width } else { left + INSET };
        let text = format!("{}{seconds}", if direction > 0 { "+" } else { "\u{2212}" });
        let over = Palette::picture();
        let mark = div()
            .size(px(36.))
            .flex_none()
            .rounded_full()
            .bg(glass::tint(&over))
            .border_1()
            .border_color(glass::lit_edge(&over))
            .shadow(glass::glow(over.sky.opacity(0.35), 10.))
            .flex()
            .items_center()
            .justify_center()
            .text_color(over.sky)
            .child(icon(if direction > 0 { "skip-forward" } else { "skip-back" }, 16.));
        Some(
            ui::floating_glass()
                .absolute()
                .left(px(x))
                .top(px((top + (h - height) / 2.).max(0.)))
                .w(px(width))
                .h(px(height))
                .rounded(px(ui::RADIUS_PANEL))
                .flex()
                .items_center()
                .justify_center()
                .gap(px(10.))
                .map(|s| if direction > 0 { s.flex_row_reverse() } else { s })
                .child(mark)
                .child(ui::tabular(div()).text_size(px(22.)).font_weight(FontWeight::EXTRA_BOLD).child(text))
                .into_any_element(),
        )
    }

    fn sponsor_button(&self, palette: &Palette, cx: &mut Context<Self>) -> Option<AnyElement> {
        let segment = self.youtube.sponsor.offered.as_ref()?;
        let label = f("Skip {0}", &[&t(sponsor::category_name(&segment.category))]);
        Some(accent_button("sponsor-skip", label, Some("skip-forward"), palette, cx, |app, cx| app.skip_offered_segment(cx)))
    }

    fn robot_button(&self, palette: &Palette, cx: &mut Context<Self>) -> Option<AnyElement> {
        let (_, generation) = self.youtube.robot.offered.as_ref()?;
        if *generation != self.tv.generation() {
            return None;
        }
        Some(accent_button("robot-check", t("Pass the robot check").to_owned(), Some("circle-check"), palette, cx, |app, cx| {
            app.pass_robot_check(cx)
        }))
    }
}

/// An accent button over the picture, icon after the label.
fn accent_button(
    id: &'static str,
    label: String,
    trailing: Option<&'static str>,
    palette: &Palette,
    cx: &mut Context<AlptraApp>,
    act: fn(&mut AlptraApp, &mut Context<AlptraApp>),
) -> AnyElement {
    let palette = palette.on_picture();
    ui::button(id, label, ButtonKind::Primary, None, &palette)
        .h(px(36.))
        .px(px(16.))
        .text_size(px(13.5))
        .font_weight(FontWeight::BOLD)
        .shadow(glass::accent_glow(&palette))
        .on_click(cx.listener(move |app, _, _, cx| {
            cx.stop_propagation();
            act(app, cx);
        }))
        .when_some(trailing, |s, name| s.child(icon(name, 15.)))
        .into_any_element()
}
