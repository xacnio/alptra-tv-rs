//! The window layout and the stage: the channel panel at the left, the picture panel with the now-playing
//! dock under it, and the stage's overlays. Bare (full screen, frameless, PiP), the picture fills the window.

use std::sync::{Arc, OnceLock};
use std::time::Duration;

use gpui::{
    div, img, prelude::*, px, relative, surface, Animation, AnimationExt, AnyElement, Context, CursorStyle,
    FontWeight, Image, ImageFormat, MouseMoveEvent, ObjectFit, SharedTexture, Window,
};

use super::chrome::{GUTTER, TITLEBAR_H};
use super::tv;
use super::ui;
use super::{glass, AlptraApp};
use crate::i18n::t;
use crate::theme::Palette;

/// The gap between the picture's panel and the dock under it.
pub const DOCK_GAP: f32 = 10.;
/// The docked dock: one row when the panel is wide enough, else its information over its controls, which
/// wrap onto more lines on a narrow panel.
pub const DOCK_HEIGHT: f32 = 88.;
pub const DOCK_TALL_HEIGHT: f32 = 134.;
pub const DOCK_TALLEST_HEIGHT: f32 = 210.;
/// The narrowest picture panel the dock keeps in one row, and its controls on one line.
pub const DOCK_ONE_ROW_MIN: f32 = 980.;
pub const DOCK_ONE_LINE_MIN: f32 = 720.;
/// The floating dock over the picture: the timeline and the transport.
pub const FLOAT_BAR_HEIGHT: f32 = 92.;
/// Picture in picture's dock: the transport alone.
const PIP_BAR_HEIGHT: f32 = 58.;
pub const BAR_MAX_WIDTH: f32 = 980.;
const SIDEBAR_MIN: f32 = 280.;
pub const SIXTEEN_NINE: f32 = 16. / 9.;
const CURSOR_IDLE: Duration = Duration::from_secs(3);

pub const ASPECT_CHOICES: [&str; 6] = ["Original", "Fill", "16:9", "4:3", "As broadcast", "Zoom"];

/// The shape the picture's box takes: 0 for the whole stage (Fill and Zoom).
pub fn picture_shape(aspect: i32, artwork: bool, stream: Option<f64>, last: f32) -> f32 {
    match aspect {
        1 | 5 => 0.,
        2 => SIXTEEN_NINE,
        3 => 4. / 3.,
        _ if artwork => SIXTEEN_NINE,
        _ => stream.filter(|s| (0.5..=4.0).contains(s)).map_or(last, |s| s as f32),
    }
}

/// The largest box of a shape inside a space.
pub fn fit_box(width: f32, height: f32, shape: f32) -> (f32, f32) {
    if shape <= 0. {
        return (width, height);
    }
    if width / height > shape {
        (height * shape, height)
    } else {
        (width, width / shape)
    }
}

/// The picture's box in the stage: left, top, width, height.
pub fn place_picture(stage_w: f32, stage_h: f32, shape: f32) -> (f32, f32, f32, f32) {
    let (w, h) = fit_box(stage_w, stage_h.max(1.), shape);
    let left = ((stage_w - w) / 2.).max(0.).round();
    let top = ((stage_h - h) / 2.).max(0.).round();
    (left, top, w.round(), h.round())
}

/// The list's column: its share of the window, never narrower than it can be read nor wider than most of it.
pub fn sidebar_width(window_w: f32, percent: f32) -> f32 {
    (window_w * percent / 100.).clamp(SIDEBAR_MIN, SIDEBAR_MIN.max(window_w * 0.6))
}

thread_local! {
    /// The panel width the dock's controls, as last drawn, need to stay in one row beside a readable title.
    static DOCK_ROW_NEED: std::cell::Cell<f32> = const { std::cell::Cell::new(0.) };
}

/// Notes the width the dock needs for one row; true when it changed enough to lay the window out again.
pub fn set_dock_row_need(width: f32) -> bool {
    DOCK_ROW_NEED.with(|need| {
        let changed = (need.get() - width).abs() > 8.;
        if changed {
            need.set(width);
        }
        changed
    })
}

/// The dock under a picture panel `stage_w` wide is one row: the panel is wide and its controls leave room.
pub fn dock_one_row(stage_w: f32) -> bool {
    stage_w >= DOCK_ONE_ROW_MIN.max(DOCK_ROW_NEED.with(|need| need.get()))
}

/// The docked dock's height for a picture panel `stage_w` wide.
pub fn dock_height(stage_w: f32) -> f32 {
    if dock_one_row(stage_w) {
        DOCK_HEIGHT
    } else if stage_w >= DOCK_ONE_LINE_MIN {
        DOCK_TALL_HEIGHT
    } else {
        DOCK_TALLEST_HEIGHT
    }
}

/// Maximised, the list takes what a 16:9 picture at the stage's whole height leaves.
pub fn maximized_sidebar_width(window_w: f32, window_h: f32) -> f32 {
    let room = window_h - TITLEBAR_H - 2. * GUTTER - DOCK_GAP - DOCK_HEIGHT;
    let picture_w = room.max(1.) * SIXTEEN_NINE;
    (window_w - picture_w - 2. * GUTTER).clamp(SIDEBAR_MIN, SIDEBAR_MIN.max(window_w * 0.6))
}

/// The picture panel's size: the window minus the title bar, list, gutter and dock. Bare, the picture takes
/// everything the list leaves.
pub fn stage_size(window_w: f32, window_h: f32, sidebar: Option<f32>, bare: bool) -> (f32, f32) {
    if bare {
        return ((window_w - sidebar.unwrap_or(0.)).max(1.), window_h);
    }
    let w = (window_w - sidebar.unwrap_or(0.) - 2. * GUTTER).max(1.);
    let h = window_h - TITLEBAR_H - 2. * GUTTER - DOCK_GAP - dock_height(w);
    (w, h.max(1.))
}

fn picture(bytes: &'static [u8], format: ImageFormat, slot: &'static OnceLock<Arc<Image>>) -> Arc<Image> {
    slot.get_or_init(|| Arc::new(Image::from_bytes(format, bytes.to_vec()))).clone()
}

fn opening_artwork(which: usize) -> Arc<Image> {
    static BLUE: OnceLock<Arc<Image>> = OnceLock::new();
    static AMBER: OnceLock<Arc<Image>> = OnceLock::new();
    static INDIGO: OnceLock<Arc<Image>> = OnceLock::new();
    match which % 3 {
        0 => picture(include_bytes!("../../assets/channel-opening-blue.png"), ImageFormat::Png, &BLUE),
        1 => picture(include_bytes!("../../assets/channel-opening-amber.png"), ImageFormat::Png, &AMBER),
        _ => picture(include_bytes!("../../assets/channel-opening-indigo.png"), ImageFormat::Png, &INDIGO),
    }
}

fn scrambled_artwork() -> Arc<Image> {
    static SLOT: OnceLock<Arc<Image>> = OnceLock::new();
    picture(include_bytes!("../../assets/scrambled-broadcast.png"), ImageFormat::Png, &SLOT)
}

fn radio_artwork() -> Arc<Image> {
    static SLOT: OnceLock<Arc<Image>> = OnceLock::new();
    picture(include_bytes!("../../assets/radio-background-fiber-4k.jpg"), ImageFormat::Jpeg, &SLOT)
}

impl AlptraApp {
    /// Everything under the title bar: the list, the stage, the status bar, and the layers over them.
    pub(super) fn main_window(&mut self, palette: &Palette, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        if let Some(page) = self.setup_page(palette, window, cx) {
            return page;
        }
        if let Some(page) = self.tour_page(palette, window, cx) {
            return page;
        }
        if let Some(page) = self.manager_page(palette, window, cx) {
            return page;
        }
        if let Some(page) = self.guide_page(palette, window, cx) {
            return page;
        }
        if let Some(page) = self.recordings_page(palette, window, cx) {
            return page;
        }
        let fullscreen = window.is_fullscreen();
        if fullscreen != self.tv.was_fullscreen {
            self.tv.was_fullscreen = fullscreen;
            self.tv.overlay_list = false;
            self.tv.cursor_hidden = false;
            if fullscreen {
                self.show_controls(None, cx);
            }
        }
        // The films page covers all of it, opaque: nothing under it is built while it is up.
        let covered = self.vod.open;
        let viewport = window.viewport_size();
        let (vw, vh) = (f32::from(viewport.width), f32::from(viewport.height));
        let body = if covered {
            div().id("main-body").flex_1().min_h_0().flex()
        } else {
            self.main_body(vw, vh, fullscreen, palette, window, cx)
        };

        let mut root = div()
            .id("main-window")
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            .relative()
            .track_focus(&self.tv.focus)
            .on_key_down(cx.listener(Self::key_down))
            .on_mouse_move(cx.listener(move |app, event: &MouseMoveEvent, window, cx| {
                app.grip_moved(event, window, cx);
            }))
            .on_mouse_up(gpui::MouseButton::Left, cx.listener(|app, _, _, cx| app.grip_released(cx)))
            .on_mouse_down(
                gpui::MouseButton::Left,
                cx.listener(|app, _, window, _| {
                    if !app.tv.search_focus.is_focused(window) {
                        window.focus(&app.tv.focus);
                    }
                }),
            )
            .child(body);
        if fullscreen && self.tv.overlay_list && !covered {
            root = root.child(
                div()
                    .absolute()
                    .top_0()
                    .left_0()
                    .bottom_0()
                    .w(px(sidebar_width(vw, self.tv.panel_width) + 32.))
                    .pt(px(68.))
                    .px(px(16.))
                    .pb(px(16.))
                    .bg(glass::list_over_picture())
                    .child(self.sidebar(sidebar_width(vw, self.tv.panel_width), true, palette, window, cx)),
            );
        }
        if (fullscreen || self.shape.frameless) && !self.shape.pip && self.tv.controls_visible && !covered {
            root = root.child(self.fullscreen_bar(self.shape.frameless, palette, cx));
        }
        root = root.children(self.shape_caption(cx));
        root = root.children(self.films_page(palette, window, cx));
        root = root.children(self.youtube_dialog(palette, window, cx));
        root = root.children(self.menu_layer(palette, window, cx));
        root = root.children(self.dialog_layer(false, palette, window, cx));
        root.into_any_element()
    }

    /// The list beside the stage and the dock under it.
    fn main_body(
        &mut self,
        vw: f32,
        vh: f32,
        fullscreen: bool,
        palette: &Palette,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        // Full screen, picture in picture and the window without a frame: nothing round the picture.
        let bare = fullscreen || self.shape.bare();
        let sidebar = (!fullscreen && !self.shape.pip && self.tv.sidebar_visible).then(|| {
            if window.is_maximized() && self.tv.grip.is_none() && !bare {
                maximized_sidebar_width(vw, vh)
            } else {
                sidebar_width(vw, self.tv.panel_width)
            }
        });
        let (stage_w, stage_h) = stage_size(vw, vh, sidebar, bare);

        let stage = self.stage(stage_w, stage_h, fullscreen, bare, palette, window, cx);
        // Framed, the picture's panel and the dock under it, in a gutter.
        let main = if bare {
            stage
        } else {
            div()
                .flex_1()
                .min_w_0()
                .p(px(GUTTER))
                .flex()
                .flex_col()
                .gap(px(DOCK_GAP))
                .child(stage)
                .child(div().w(px(stage_w)).h(px(dock_height(stage_w))).flex_none().child(self.control_bar(Some(stage_w), palette, cx)))
                .into_any_element()
        };
        div()
            .id("main-body")
            .flex_1()
            .min_h_0()
            .flex()
            .when_some(sidebar, |s, width| {
                // A film's own panel stands where the channel list does.
                let panel = if self.vod_on_screen() {
                    self.vod_watching_panel(width, palette, window, cx)
                } else {
                    self.sidebar(width, false, palette, window, cx)
                };
                s.child(panel)
            })
            .when(sidebar.is_some(), |s| s.child(self.grip(palette, cx)))
            .child(main)
    }

    /// The picture's place: the player's surface or what stands in for it, or the tiles; and the bar.
    #[allow(clippy::too_many_arguments)]
    fn stage(
        &mut self,
        stage_w: f32,
        stage_h: f32,
        fullscreen: bool,
        bare: bool,
        palette: &Palette,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let surface_info = self.tv.player.as_ref().and_then(|p| p.player.surface());
        let has_picture = surface_info.is_some() && (self.tv.picture_ready || self.tv.paused || self.tv.still_frame);
        let vod = self.vod_on_screen();
        let artwork = (self.tv.current.is_some() || vod) && !has_picture && self.tv.scrambled.is_none();
        let stream = self.tv.media.as_ref().and_then(|m| m.video.as_ref()).and_then(|v| v.display_aspect());
        let last = self.tv.last_shape;
        let shape = picture_shape(self.tv.settings.aspect, artwork, stream, last);
        if shape > 0. {
            self.tv.last_shape = shape;
        }
        let (left, top, w, h) = place_picture(stage_w, stage_h, shape);
        // Children are not clipped to the panel's corners: the picture carries its own. Bare, nothing is rounded.
        let corner = if bare { 0. } else { ui::RADIUS_PANEL - 1. };
        let tiles = self.multiview.on;
        if has_picture && !tiles {
            self.tv.picture_box = Some((left, top, w, h));
            self.tv.stage_size = Some((stage_w, stage_h));
        }
        // A change of channel moves the new picture in: across, or up from smaller.
        let moved = self.transition_moved().filter(|m| has_picture && !tiles && (m.dx != 0. || m.scale != 1.));
        let (left, top, w, h) = match moved {
            Some(moved) => {
                let (sw, sh) = (w * moved.scale, h * moved.scale);
                (left + moved.dx - (sw - w) / 2., top - (sh - h) / 2., sw, sh)
            }
            None => (left, top, w, h),
        };
        if has_picture && !self.tv.paused && !tiles {
            window.request_animation_frame();
        }
        let current = self.tv.current.clone();

        let mut block = div().absolute().left(px(left)).top(px(top)).w(px(w)).h(px(h)).rounded(px(corner)).overflow_hidden();
        if tiles {
            // The tiles take the room the single picture has.
            block = div()
                .absolute()
                .left_0()
                .top_0()
                .w(px(stage_w))
                .h(px(stage_h))
                .child(self.multiview_stage(stage_w, stage_h, window, cx));
        } else if let Some(info) = surface_info.filter(|_| has_picture) {
            let texture = SharedTexture { handle: info.handle, id: info.id, width: info.width, height: info.height };
            let fit = match self.tv.settings.aspect {
                5 => ObjectFit::Cover,
                1 => ObjectFit::Fill,
                _ if shape > 0. => ObjectFit::Fill,
                _ => ObjectFit::Contain,
            };
            if super::copyright::on() {
                block = block.bg(glass::picture_ground()).child(self.blurred_picture(&info, ObjectFit::Fill, corner));
            } else {
            let mut picture = surface(texture).size_full().object_fit(fit).rounded(px(corner));
            if moved.is_some() {
                // Past the stage's edge only the part on it is drawn, its corners kept round there too.
                picture = picture.visible_part(gpui::Bounds::new(gpui::point(px(-left), px(-top)), gpui::size(px(stage_w), px(stage_h))));
            } else {
                block = block.bg(glass::picture_ground());
            }
            block = block.child(picture);
            }
        }
        let radio = current.as_ref().is_some_and(|row| row.is_radio()) && self.tv.picture_ready && !vod;
        // The old frame brings its own ground: the next channel's box can sit a pixel off from it.
        let covered = !tiles && self.transition_covers();
        if covered {
            block = div();
        } else if tiles {
            // The tiles stand in for every screen of the single picture.
        } else if radio {
            block = block.child(self.radio_screen(corner, palette, cx));
        } else if let Some(detail) = self.tv.scrambled.clone() {
            block = block.child(scrambled_screen(current.as_ref().map(|r| r.name.clone()).unwrap_or_default(), detail, corner));
        } else if artwork {
            block = block.child(self.opening_screen(corner));
        } else if current.is_none() && !vod {
            block = block.child(self.idle_screen(corner, palette));
        }

        let lit = self.ambient_lit() && has_picture;
        let mut stage = div()
            .id("stage")
            .relative()
            .w(px(stage_w))
            .h(px(stage_h))
            .flex_none()
            .overflow_hidden()
            .when(bare, |s| s.bg(palette.stage))
            // Framed, the picture's panel: rounded, a hairline edge, dark where no picture is.
            .when(!bare, |s| {
                // With the light up, it shows round the picture.
                let ground = glass::stage_ground(palette);
                let ground = if lit { ground.opacity(0.4) } else { ground };
                s.rounded(px(ui::RADIUS_PANEL)).bg(ground).border_1().border_color(glass::hairline(palette))
            })
            .when(self.tv.cursor_hidden && fullscreen, |s| s.cursor(CursorStyle::None))
            .on_mouse_move(cx.listener(|app, event: &MouseMoveEvent, window, cx| {
                if event.pressed_button == Some(gpui::MouseButton::Left) {
                    app.shape_drag(cx);
                }
                app.pointer_moved(window, cx);
            }))
            // Nothing round the window to pull: the picture is what it is dragged by.
            .on_mouse_down(gpui::MouseButton::Left, cx.listener(|app, _, _, _| app.shape_press()))
            .on_mouse_up(gpui::MouseButton::Left, cx.listener(|app, _, _, _| app.shape_release()))
            .on_click(cx.listener(move |app, event: &gpui::ClickEvent, window, cx| app.stage_clicked(event, bare, window, cx)))
            .child(block);
        stage = stage.children(self.transition_layer(corner, (stage_w, stage_h), window));
        if has_picture && !self.teletext.open {
            stage = stage.children(self.subtitle_layer((left, top, w, h), stage_h));
        }
        stage = stage.children(self.teletext_overlay(left, top, w, h, palette, cx));
        let floating_bar = if self.shape.pip { PIP_BAR_HEIGHT } else { FLOAT_BAR_HEIGHT };
        let lift = if bare && self.tv.controls_visible { floating_bar + 24. } else { 0. };
        stage = stage.children(self.youtube_overlays(left, top, w, h, lift, palette, cx));

        if bare && self.tv.controls_visible {
            let margin = if self.shape.pip { 8. } else { 24. };
            if !self.shape.pip {
                stage = stage.child(
                    div()
                        .absolute()
                        .top(px(margin))
                        // Without a frame the window's own buttons take the top left corner.
                        .left(px(margin + if self.shape.frameless { 152. } else { 0. }))
                        .w(px((stage_w - 2. * margin).min(560.)))
                        .child(self.info_card(palette, cx)),
                );
            }
            stage = stage.child(
                div()
                    .absolute()
                    .left_0()
                    .right_0()
                    .bottom(px(margin))
                    .flex()
                    .justify_center()
                    .child(
                        div()
                            .w(px((stage_w - 2. * margin).min(BAR_MAX_WIDTH)))
                            .h(px(floating_bar))
                            .child(self.control_bar(None, palette, cx)),
                    ),
            );
        }
        stage = stage.children(self.number_card(left, top, w, palette));
        stage.into_any_element()
    }

    /// While a channel opens: the artwork, its name, what is happening and how far it has got.
    fn opening_screen(&self, corner: f32) -> AnyElement {
        let name = self
            .vod_stage_title()
            .unwrap_or_else(|| self.tv.current.as_ref().map(|r| r.name.clone()).unwrap_or_default());
        let message = if self.tv.status_text.is_empty() {
            self.tv.stage_text.clone()
        } else {
            format!("{} · {}", self.tv.stage_text, self.tv.status_text)
        };
        let waiting = self.tv.opening;
        div()
            .absolute()
            .inset_0()
            .child(img(opening_artwork(self.tv.artwork)).size_full().object_fit(ObjectFit::Cover).rounded(px(corner)))
            .child(
                div()
                    .absolute()
                    .inset_0()
                    .flex()
                    .flex_col()
                    .items_center()
                    .justify_center()
                    .gap(px(10.))
                    .px(px(48.))
                    .text_color(glass::ink(1.))
                    // A long title wraps centred in at most two lines, then ends with an ellipsis.
                    .child(
                        div()
                            .max_w(px(760.))
                            .text_center()
                            .text_size(px(if name.chars().count() > 40 { 22. } else { 28. }))
                            .line_height(relative(1.25))
                            .font_weight(FontWeight::SEMIBOLD)
                            .line_clamp(2)
                            .child(name),
                    )
                    .child(div().max_w_full().truncate().text_size(px(14.)).text_color(glass::ink(0.8)).child(message))
                    .when(waiting, |s| s.child(progress_line(self.tv.stage_percent))),
            )
            .into_any_element()
    }

    fn radio_screen(&mut self, corner: f32, palette: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let row = self.tv.current.clone();
        let name = row.as_ref().map(|r| r.name.clone()).unwrap_or_default();
        let logo = row.as_ref().and_then(|r| {
            let url = r.iptv.as_ref().map(|c| c.logo_url.clone()).filter(|u| !u.is_empty());
            self.tv.logos.get(&r.key, &r.name, url.as_deref())
        });
        let initials = row.as_ref().map(|r| r.initials()).unwrap_or_default();
        // The ring stands round the logo and its lines, made smaller on a small stage.
        let ring = div().absolute().inset_0().p(px(28.)).child(div().relative().size_full().child(self.spectrum_ring(cx)));
        div()
            .absolute()
            .inset_0()
            .child(img(radio_artwork()).size_full().object_fit(ObjectFit::Cover).rounded(px(corner)))
            .child(ring)
            .child(
                div()
                    .absolute()
                    .inset_0()
                    .flex()
                    .flex_col()
                    .items_center()
                    .justify_center()
                    .gap(px(14.))
                    .text_color(glass::ink(1.))
                    .child(ui::logo_plate(logo, initials, 132., 96., &palette.on_picture()).shadow_lg())
                    .px(px(48.))
                    .child(div().max_w(px(760.)).text_center().text_size(px(24.)).font_weight(FontWeight::SEMIBOLD).line_clamp(2).child(name))
                    .child(div().max_w_full().truncate().text_size(px(14.)).text_color(glass::ink(0.8)).child(self.tv.banner.now.clone())),
            )
            .text_color(palette.text)
            .into_any_element()
    }

    /// No channel yet: the application's mark and where to begin.
    fn idle_screen(&self, corner: f32, palette: &Palette) -> AnyElement {
        div()
            .absolute()
            .inset_0()
            .rounded(px(corner))
            .bg(palette.stage)
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap(px(10.))
            .text_color(glass::ink(0.85))
            .child(img(self.logo.clone()).w(px(56.)).h(px(56.)))
            .child(div().text_size(px(20.)).font_weight(FontWeight::SEMIBOLD).child(t("No channel")))
            .child(div().text_size(px(14.)).text_color(glass::ink(0.6)).child(t("Choose a channel from the list")))
            .into_any_element()
    }

    /// The number being typed, at the picture's top right.
    fn number_card(&self, left: f32, top: f32, width: f32, _: &Palette) -> Option<AnyElement> {
        let card = self.tv.entry_card.as_ref()?;
        let over = Palette::picture();
        Some(
            ui::floating_glass()
                .absolute()
                .top(px(top + 24.))
                .left(px(left + width - 24. - 220.))
                .w(px(220.))
                .p(px(16.))
                .rounded(px(ui::RADIUS_PANEL))
                .flex()
                .flex_col()
                .gap(px(4.))
                .child(ui::section_heading(t("Channel number"), &over))
                .child(
                    div()
                        .flex()
                        .items_end()
                        .child(ui::big_number(card.digits.clone(), 40., &over))
                        .child(ui::tabular(div()).text_size(px(40.)).line_height(px(44.)).font_weight(FontWeight::EXTRA_BOLD).text_color(glass::ink(0.25)).child(card.rest.clone())),
                )
                .child(div().h(px(20.)).text_size(px(14.)).truncate().child(card.name.clone()))
                .into_any_element(),
        )
    }

    /// A click on the picture. Twice: full screen, or without a frame the whole screen. Once, where the bar
    /// lies over the picture: the bar up or away.
    fn stage_clicked(&mut self, event: &gpui::ClickEvent, bare: bool, window: &mut Window, cx: &mut Context<Self>) {
        if event.is_right_click() {
            return;
        }
        if std::mem::take(&mut self.shape.drag_moved) || self.tv.pointer_on_bar {
            return;
        }
        if event.click_count() == 2 {
            if self.shape.frameless {
                self.toggle_maximised();
            } else if !self.shape.pip {
                self.toggle_fullscreen(window, cx);
            }
            return;
        }
        if bare {
            if self.tv.controls_visible {
                self.tv.controls_visible = false;
                self.tv.controls_serial += 1;
                cx.notify();
            } else {
                self.show_controls(None, cx);
            }
        }
    }

    /// The pointer over the picture: the cursor back, and where the bar lies over the picture the bar with it.
    fn pointer_moved(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let floating = window.is_fullscreen() || self.shape.bare();
        if !floating {
            if self.tv.cursor_hidden {
                self.tv.cursor_hidden = false;
                cx.notify();
            }
            return;
        }
        let now = std::time::Instant::now();
        if now.duration_since(self.tv.last_pointer_move) < Duration::from_millis(100) && !self.tv.cursor_hidden {
            return;
        }
        self.tv.last_pointer_move = now;
        self.tv.cursor_hidden = false;
        if self.tv.settings.controls_on_pointer_move {
            self.show_controls(None, cx);
        } else {
            cx.notify();
        }
        tv::after(cx, CURSOR_IDLE, |app, cx| {
            if app.tv.was_fullscreen
                && app.tv.last_pointer_move.elapsed() >= CURSOR_IDLE
                && !app.tv.pointer_on_bar
                && app.tv.menu.is_none()
            {
                app.tv.cursor_hidden = true;
                cx.notify();
            }
        });
    }
}

fn scrambled_screen(name: String, detail: String, corner: f32) -> AnyElement {
    div()
        .absolute()
        .inset_0()
        .child(img(scrambled_artwork()).size_full().object_fit(ObjectFit::Cover).rounded(px(corner)))
        .child(
            div()
                .absolute()
                .inset_0()
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap(px(8.))
                .text_color(glass::ink(1.))
                .child(div().text_size(px(16.)).text_color(glass::ink(0.75)).child(name))
                .child(div().text_size(px(26.)).font_weight(FontWeight::SEMIBOLD).child(t("Encrypted broadcast")))
                .child(div().max_w(px(520.)).text_size(px(14.)).text_color(glass::ink(0.8)).child(detail)),
        )
        .into_any_element()
}

/// A thin line under the opening texts: how far the receiver has got, or a sweep while it is not known.
fn progress_line(percent: i32) -> AnyElement {
    let track = div().relative().w(px(220.)).h(px(3.)).rounded(px(2.)).bg(glass::ink(0.2)).overflow_hidden();
    if percent > 0 {
        return track
            .child(div().absolute().left_0().top_0().bottom_0().w(relative(percent.min(100) as f32 / 100.)).bg(glass::ink(1.)))
            .into_any_element();
    }
    track
        .child(
            div().absolute().top_0().bottom_0().w(relative(0.3)).bg(glass::ink(1.)).with_animation(
                "opening-sweep",
                Animation::new(Duration::from_millis(1400)).repeat(),
                |line, delta| line.left(relative(delta * 1.3 - 0.3)),
            ),
        )
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shapes() {
        assert_eq!(picture_shape(1, false, Some(1.33), 1.7), 0.);
        assert_eq!(picture_shape(5, false, None, 1.7), 0.);
        assert_eq!(picture_shape(2, false, Some(1.33), 1.0), SIXTEEN_NINE);
        assert_eq!(picture_shape(3, false, None, 1.0), 4. / 3.);
        assert_eq!(picture_shape(0, true, Some(1.33), 1.0), SIXTEEN_NINE);
        assert!((picture_shape(4, false, Some(2.35), 1.0) - 2.35).abs() < 1e-6);
        // An unknown or absurd shape keeps the last one.
        assert_eq!(picture_shape(0, false, None, 1.5), 1.5);
        assert_eq!(picture_shape(0, false, Some(9.0), 1.5), 1.5);
    }

    #[test]
    fn boxes() {
        assert_eq!(fit_box(1600., 900., SIXTEEN_NINE), (1600., 900.));
        assert_eq!(fit_box(2000., 900., SIXTEEN_NINE), (1600., 900.));
        assert_eq!(fit_box(1600., 1200., SIXTEEN_NINE), (1600., 900.));
        assert_eq!(fit_box(800., 600., 0.), (800., 600.));
        assert_eq!(fit_box(800., 600., 4. / 3.), (800., 600.));
    }

    #[test]
    fn picture_is_centred_in_its_panel() {
        let (left, top, w, h) = place_picture(1000., 800., SIXTEEN_NINE);
        assert_eq!((w, h), (1000., 563.));
        assert_eq!((left, top), (0., ((800. - 562.5) / 2.0_f32).round()));
        let (left, top, w, h) = place_picture(1600., 600., SIXTEEN_NINE);
        assert_eq!((w, h), (1067., 600.));
        assert_eq!((left, top), (267., 0.));
    }

    #[test]
    fn dock_takes_one_row_when_wide() {
        assert_eq!(dock_height(1200.), DOCK_HEIGHT);
        assert_eq!(dock_height(800.), DOCK_TALL_HEIGHT);
        assert_eq!(dock_height(500.), DOCK_TALLEST_HEIGHT);
    }

    #[test]
    fn sidebar_widths() {
        assert_eq!(sidebar_width(1200., 26.), 312.);
        assert_eq!(sidebar_width(1000., 26.), 280.);
        assert_eq!(sidebar_width(1000., 80.), 600.);
        assert_eq!(sidebar_width(300., 50.), 280.);
        let w = maximized_sidebar_width(1920., 1040.);
        assert!((280. ..=1152.).contains(&w));
    }

    #[test]
    fn stage_sizes() {
        assert_eq!(stage_size(1280., 800., None, true), (1280., 800.));
        let w = 1280. - 300. - 2. * GUTTER;
        assert_eq!(stage_size(1280., 800., Some(300.), false), (w, 800. - TITLEBAR_H - 2. * GUTTER - DOCK_GAP - dock_height(w)));
        // Without a frame the list still stands beside the picture, and nothing else is round it.
        assert_eq!(stage_size(1280., 800., Some(300.), true), (980., 800.));
    }
}
