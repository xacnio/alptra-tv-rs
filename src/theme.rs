//! Colours: a navy ground with an electric blue accent, sky and violet beside it, and a red for live and
//! recording. Dark is the main look; light keeps the same accents on a blue-grey ground.

use gpui::{rgb, Hsla, WindowAppearance};

use crate::settings::ThemeMode;

// The navy ground, deepest first.
pub const NAVY_950: u32 = 0x070b1f;
pub const NAVY_900: u32 = 0x0b1436;
pub const NAVY_800: u32 = 0x16265e;
pub const NAVY_700: u32 = 0x1b3fae;
/// The glass of panels: its lit top and its deep bottom.
pub const PANEL_TOP: u32 = 0x283c82;
pub const PANEL_BOTTOM: u32 = 0x0c1230;
/// The channel panel's darker ground.
pub const SIDE: u32 = 0x05091a;
/// Hairlines and edges are this blue, faint.
pub const LINE: u32 = 0x8caaff;
pub const EDGE: u32 = 0x8cafff;

// Text on navy: bright, and the base of the dim and faint tones.
pub const INK_50: u32 = 0xeef3ff;
pub const INK_200: u32 = 0xdce6ff;

// The accents.
pub const BLUE_400: u32 = 0x5a95ff;
pub const BLUE_500: u32 = 0x2f7bff;
pub const BLUE_600: u32 = 0x1f63e0;
pub const SKY_300: u32 = 0x9cc3ff;
pub const SKY_400: u32 = 0x5fb4ff;
pub const SKY_600: u32 = 0x1f86d6;
pub const VIOLET_500: u32 = 0x7a5cff;
pub const VIOLET_600: u32 = 0x5f43e6;
pub const LIVE_500: u32 = 0xff3b5c;
pub const LIVE_600: u32 = 0xe0223f;
/// The window's close button under the pointer.
pub const CLOSE_RED: u32 = 0xc42b1c;

// The light theme's ground.
pub const MIST_50: u32 = 0xf3f6fc;
pub const MIST_100: u32 = 0xe8eef8;
pub const MIST_200: u32 = 0xd8e2f2;

// Status colours.
pub const AMBER_400: u32 = 0xfbbf24;
pub const AMBER_700: u32 = 0xb45309;
pub const RED_400: u32 = 0xff6b82;
pub const RED_600: u32 = LIVE_600;
pub const EMERALD_400: u32 = 0x34d399;
pub const EMERALD_700: u32 = 0x047857;
pub const WHITE: u32 = 0xffffff;
pub const BLACK: u32 = 0x000000;

/// The plate behind a channel's logo: a mid slate blue, so light and dark logos both read.
pub const LOGO_PLATE: u32 = 0x6f7a96;

pub fn c(hex: u32) -> Hsla {
    rgb(hex).into()
}

pub fn a(hex: u32, alpha: f32) -> Hsla {
    let mut color = c(hex);
    color.a = alpha;
    color
}

/// The theme's colours by role. Surfaces built from them (glass, gradients, glows) are in `app::glass`.
#[derive(Clone, Copy, Debug)]
pub struct Palette {
    pub dark: bool,
    /// The window's ground as one plain colour, where no gradient or backdrop shows.
    pub window: Hsla,
    /// A faint fill for a control or pane at rest.
    pub layer: Hsla,
    /// The thin edge round glass surfaces and controls.
    pub stroke: Hsla,
    pub text: Hsla,
    /// Secondary text: meta lines, labels, icons at rest.
    pub text_secondary: Hsla,
    /// Faint text: numbers, hints, placeholders.
    pub text_tertiary: Hsla,
    /// A control under the pointer, and pressed.
    pub caption_hover: Hsla,
    pub caption_pressed: Hsla,
    pub close_hover: Hsla,
    /// The picture's ground.
    pub stage: Hsla,
    /// The accent as a fill: switches, primary buttons, progress.
    pub accent: Hsla,
    /// The accent as text or an icon on this ground; also the focus ring.
    pub focus: Hsla,
    /// Text on an accent fill.
    pub on_accent: Hsla,
    /// Lines between rows of a card.
    pub separator: Hsla,
    /// The empty part of a progress bar or a level.
    pub track: Hsla,
    /// A switch turned off, a slider's empty part.
    pub track_strong: Hsla,
    /// A sunken ground: the track of a segmented control.
    pub well: Hsla,
    /// A small raised fill: badges, a channel's number tag.
    pub raised: Hsla,
    /// The second accent: progress fills, the selected row's bar, the signal ring.
    pub sky: Hsla,
    /// The gradient's far end, after the blue.
    pub violet: Hsla,
    /// Live and recording.
    pub live: Hsla,
    /// Hairlines: under the title bar, beside the channel panel, between groups.
    pub line: Hsla,
}

impl Palette {
    pub fn new(dark: bool) -> Self {
        if dark {
            Self {
                dark,
                window: c(NAVY_900),
                layer: a(WHITE, 0.05),
                stroke: a(EDGE, 0.16),
                text: c(INK_50),
                text_secondary: a(INK_200, 0.64),
                text_tertiary: a(INK_200, 0.38),
                caption_hover: a(WHITE, 0.07),
                caption_pressed: a(WHITE, 0.11),
                close_hover: c(CLOSE_RED),
                stage: c(0x03060f),
                accent: c(BLUE_500),
                focus: c(SKY_400),
                on_accent: c(WHITE),
                separator: a(LINE, 0.12),
                track: a(WHITE, 0.1),
                track_strong: a(WHITE, 0.14),
                well: a(SIDE, 0.45),
                raised: a(WHITE, 0.08),
                sky: c(SKY_400),
                violet: c(VIOLET_500),
                live: c(LIVE_500),
                line: a(LINE, 0.12),
            }
        } else {
            Self {
                dark,
                window: c(MIST_100),
                layer: a(NAVY_700, 0.05),
                stroke: a(NAVY_700, 0.16),
                text: c(NAVY_900),
                text_secondary: a(NAVY_900, 0.66),
                text_tertiary: a(NAVY_900, 0.44),
                caption_hover: a(NAVY_700, 0.08),
                caption_pressed: a(NAVY_700, 0.13),
                close_hover: c(CLOSE_RED),
                stage: c(0x03060f),
                accent: c(BLUE_500),
                focus: c(BLUE_600),
                on_accent: c(WHITE),
                separator: a(NAVY_700, 0.12),
                track: a(NAVY_700, 0.12),
                track_strong: a(NAVY_700, 0.18),
                well: a(NAVY_700, 0.06),
                raised: a(NAVY_700, 0.07),
                sky: c(SKY_600),
                violet: c(VIOLET_600),
                live: c(LIVE_600),
                line: a(NAVY_700, 0.14),
            }
        }
    }

    /// The palette over the picture, where text stays light whatever the theme.
    pub fn picture() -> Self {
        Self::new(true)
    }

    /// The same palette over the picture.
    pub fn on_picture(&self) -> Self {
        Self::picture()
    }
}

/// Whether the window is dark: the stored choice, else Windows' app mode.
pub fn is_dark(mode: ThemeMode, system: WindowAppearance) -> bool {
    match mode {
        ThemeMode::Light => false,
        ThemeMode::Dark => true,
        ThemeMode::System => matches!(system, WindowAppearance::Dark | WindowAppearance::VibrantDark),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stored_choice_wins_over_windows() {
        assert!(is_dark(ThemeMode::Dark, WindowAppearance::Light));
        assert!(!is_dark(ThemeMode::Light, WindowAppearance::Dark));
        assert!(is_dark(ThemeMode::System, WindowAppearance::VibrantDark));
        assert!(!is_dark(ThemeMode::System, WindowAppearance::Light));
    }

    #[test]
    fn text_contrasts_with_its_ground() {
        for dark in [true, false] {
            let palette = Palette::new(dark);
            assert!((palette.text.l - palette.window.l).abs() > 0.6);
            assert!((palette.on_accent.l - palette.accent.l).abs() > 0.35);
        }
    }

    #[test]
    fn picture_palette_is_light_on_dark() {
        let over = Palette::new(false).on_picture();
        assert!(over.dark && over.text.l > 0.9);
    }
}
