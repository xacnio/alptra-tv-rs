//! Line icons from the SVGs in `assets/icons`, by name. `icon("tv", 16.)` inherits the text colour.

use gpui::{
    svg, App, Bounds, Element, ElementId, GlobalElementId, Hitbox, InspectorElementId, InteractiveElement, Interactivity,
    IntoElement, LayoutId, Pixels, SharedString, StyleRefinement, Styled, Svg, Window, px,
};

/// What names an icon: its file name.
pub trait IconSource {
    fn icon_name(self) -> &'static str;
}

impl IconSource for &'static str {
    fn icon_name(self) -> &'static str {
        self
    }
}

/// The asset path of an icon.
pub fn path(name: &str) -> SharedString {
    SharedString::from(format!("icons/{name}.svg"))
}

/// An icon element of `size` pixels.
pub fn icon(source: impl IconSource, size: f32) -> Icon {
    Icon(svg().path(path(source.icon_name())).size(px(size)).flex_none())
}

/// An SVG icon that inherits the surrounding text colour.
pub struct Icon(Svg);

impl Icon {
    fn inherit_colour(&mut self, window: &Window) {
        let style = self.0.style();
        let text = style.text.get_or_insert_with(Default::default);
        if text.color.is_none() {
            text.color = Some(window.text_style().color);
        }
    }
}

impl Element for Icon {
    type RequestLayoutState = ();
    type PrepaintState = Option<Hitbox>;

    fn id(&self) -> Option<ElementId> {
        Element::id(&self.0)
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        Element::source_location(&self.0)
    }

    fn request_layout(
        &mut self,
        id: Option<&GlobalElementId>,
        inspector: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, ()) {
        self.0.request_layout(id, inspector, window, cx)
    }

    fn prepaint(
        &mut self,
        id: Option<&GlobalElementId>,
        inspector: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        layout: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) -> Option<Hitbox> {
        self.0.prepaint(id, inspector, bounds, layout, window, cx)
    }

    fn paint(
        &mut self,
        id: Option<&GlobalElementId>,
        inspector: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        layout: &mut (),
        hitbox: &mut Option<Hitbox>,
        window: &mut Window,
        cx: &mut App,
    ) {
        self.inherit_colour(window);
        self.0.paint(id, inspector, bounds, layout, hitbox, window, cx)
    }
}

impl IntoElement for Icon {
    type Element = Self;

    fn into_element(self) -> Self {
        self
    }
}

impl Styled for Icon {
    fn style(&mut self) -> &mut StyleRefinement {
        self.0.style()
    }
}

impl InteractiveElement for Icon {
    fn interactivity(&mut self) -> &mut Interactivity {
        self.0.interactivity()
    }
}

/// Every icon the app ships, for checks.
#[cfg(test)]
pub const NAMES: &[&str] = &[
    "add", "app-window", "arrow-down", "arrow-down-to-line", "arrow-left", "arrow-left-right", "arrow-up",
    "arrow-up-down", "arrow-up-to-line", "bookmark", "calendar", "captions", "check", "chevron-down", "chevron-left",
    "chevron-right", "chevron-up", "circle", "circle-alert", "circle-check", "circle-dot", "circle-help",
    "clapperboard", "clock", "cloud", "cloud-off", "copy", "crop-free", "crosshair", "delete-left", "delete-outline",
    "download", "explore", "external", "eye", "eye-off", "file", "file-text", "film", "filter", "filter-x", "folder",
    "forward-10", "gear", "globe", "gps-fixed", "hard-drive", "hash", "heart", "heart-fill", "heart-off", "history",
    "home", "info", "info-circle", "info-fill", "keyboard", "layers", "layout-grid", "link", "list", "list-ordered",
    "list-plus", "loader", "locate", "lock", "maximize", "md-fullscreen", "md-fullscreen-exit", "menu", "minimize",
    "minus", "monitor", "more-horizontal", "move", "music-note", "panel-left", "pause", "pencil", "pip", "play",
    "plus", "qr-code", "radio", "radio-tower", "record-dot", "refresh", "replay-10", "rotate-ccw", "satellite-dish",
    "save", "search", "share", "shuffle", "signal", "skip-back", "skip-forward", "sliders", "sparkles", "star",
    "star-fill", "stop", "sync", "tag", "text-cursor", "trash", "tv", "upload", "videocam", "volume-down",
    "volume-off", "volume-up", "warning", "win-close", "win-max", "win-min", "win-restore", "x", "youtube", "zap",
    "palette", "image", "message-circle", "teletext",
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_icon_is_compiled_in() {
        for name in NAMES {
            assert!(crate::assets::has(&path(name)), "{name} is missing");
        }
    }

}
