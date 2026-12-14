//! Plays a source via the shared surface with a status overlay.

use std::sync::atomic::Ordering;

use alptra_player::VideoPlayer;
use gpui::{
    div, prelude::*, px, rgb, rgba, size, surface, App, Application, Bounds, Context, ObjectFit, SharedTexture, Window,
    WindowBounds, WindowOptions,
};

struct View {
    player: VideoPlayer,
}

impl Render for View {
    fn render(&mut self, window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        window.request_animation_frame();
        let shared = &self.player.shared;
        let line = format!(
            "{} frames, {}  {}",
            shared.frames.load(Ordering::Relaxed),
            if shared.hardware.load(Ordering::Relaxed) { "D3D11VA" } else { "software" },
            shared.status.lock().unwrap()
        );
        div()
            .size_full()
            .bg(rgb(0x000000))
            .children(self.player.surface().map(|s| {
                let texture = SharedTexture { handle: s.handle, id: s.id, width: s.width, height: s.height };
                surface(texture).size_full().object_fit(ObjectFit::Contain)
            }))
            .child(
                div()
                    .absolute()
                    .bottom(px(24.))
                    .left(px(24.))
                    .px(px(14.))
                    .py(px(8.))
                    .rounded(px(10.))
                    .bg(rgba(0x000000aa))
                    .text_color(rgb(0xffffff))
                    .child(line),
            )
    }
}

fn main() {
    let url = std::env::args().nth(1).expect("source");
    Application::new().run(move |cx: &mut App| {
        let bounds = Bounds::centered(None, size(px(1280.), px(720.)), cx);
        cx.open_window(WindowOptions { window_bounds: Some(WindowBounds::Windowed(bounds)), ..Default::default() }, |_, cx| {
            cx.new(|_| View { player: VideoPlayer::open(&url) })
        })
        .unwrap();
    });
}
