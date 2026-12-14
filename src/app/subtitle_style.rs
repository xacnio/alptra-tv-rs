//! How subtitles are to look, as the settings page leaves them. Read in one place so the picture on screen
//! and the sample in the settings are drawn from the same numbers.

/// Index 0 of the colour setting keeps the broadcaster's own colours; the rest follow this list (0xRRGGBB).
pub const TEXT_COLOURS: [u32; 4] = [0xffffff, 0xffde00, 0x00e6e6, 0x3ce63c];
pub const DARK_COLOURS: [u32; 3] = [0x000000, 0x303030, 0x0c1438];
pub const FONTS: [&str; 16] = [
    "Segoe UI",
    "Arial",
    "Verdana",
    "Tahoma",
    "Calibri",
    "Georgia",
    "Arial Black",
    "Arial Narrow",
    "Bahnschrift",
    "Cambria",
    "Candara",
    "Century Gothic",
    "Consolas",
    "Corbel",
    "Times New Roman",
    "Trebuchet MS",
];

/// The setting keys the style is built from; a change to one rebuilds it.
pub const KEYS: [&str; 13] = [
    "subtitle_scale",
    "subtitle_margin",
    "subtitle_color",
    "subtitle_opacity",
    "subtitle_outline",
    "subtitle_outline_width",
    "subtitle_outline_color",
    "subtitle_shadow",
    "subtitle_background",
    "subtitle_background_color",
    "subtitle_background_opacity",
    "subtitle_font",
    "subtitle_bold",
];

pub fn owns(key: &str) -> bool {
    KEYS.contains(&key)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SubtitleStyle {
    pub scale_percent: i32,
    pub bottom_margin_percent: i32,
    pub colour_index: i32,
    pub opacity_percent: i32,
    pub outline: bool,
    pub outline_width_index: i32,
    pub outline_colour_index: i32,
    pub shadow: bool,
    pub background: bool,
    pub background_colour_index: i32,
    pub background_opacity_percent: i32,
    pub font_index: i32,
    pub bold: bool,
}

impl Default for SubtitleStyle {
    fn default() -> Self {
        Self::read(|_| None)
    }
}

impl SubtitleStyle {
    /// Built from wherever the values come from; anything missing takes its default.
    pub fn read(value: impl Fn(&str) -> Option<i32>) -> Self {
        let get = |key: &str, fallback: i32| value(key).unwrap_or(fallback);
        Self {
            scale_percent: get("subtitle_scale", 100).clamp(50, 200),
            bottom_margin_percent: get("subtitle_margin", 8).clamp(0, 40),
            colour_index: get("subtitle_color", 0).clamp(0, TEXT_COLOURS.len() as i32),
            opacity_percent: get("subtitle_opacity", 100).clamp(30, 100),
            outline: get("subtitle_outline", 1) != 0,
            outline_width_index: get("subtitle_outline_width", 1).clamp(0, 2),
            outline_colour_index: get("subtitle_outline_color", 0).clamp(0, DARK_COLOURS.len() as i32 - 1),
            shadow: get("subtitle_shadow", 0) != 0,
            background: get("subtitle_background", 0) != 0,
            background_colour_index: get("subtitle_background_color", 0).clamp(0, DARK_COLOURS.len() as i32 - 1),
            background_opacity_percent: get("subtitle_background_opacity", 60).clamp(10, 100),
            font_index: get("subtitle_font", 0).clamp(0, FONTS.len() as i32 - 1),
            bold: get("subtitle_bold", 1) != 0,
        }
    }

    /// The same with one value replaced, as while its slider moves.
    pub fn with(&self, key: &str, value: i32) -> Self {
        let mut values = self.values();
        if let Some(slot) = values.iter_mut().find(|(k, _)| *k == key) {
            slot.1 = value;
        }
        Self::read(|key| values.iter().find(|(k, _)| *k == key).map(|(_, v)| *v))
    }

    fn values(&self) -> [(&'static str, i32); 13] {
        [
            ("subtitle_scale", self.scale_percent),
            ("subtitle_margin", self.bottom_margin_percent),
            ("subtitle_color", self.colour_index),
            ("subtitle_opacity", self.opacity_percent),
            ("subtitle_outline", self.outline as i32),
            ("subtitle_outline_width", self.outline_width_index),
            ("subtitle_outline_color", self.outline_colour_index),
            ("subtitle_shadow", self.shadow as i32),
            ("subtitle_background", self.background as i32),
            ("subtitle_background_color", self.background_colour_index),
            ("subtitle_background_opacity", self.background_opacity_percent),
            ("subtitle_font", self.font_index),
            ("subtitle_bold", self.bold as i32),
        ]
    }

    /// False while the lettering keeps the colours it was broadcast in.
    pub fn recolour_text(&self) -> bool {
        self.colour_index > 0
    }

    pub fn text_colour(&self) -> u32 {
        TEXT_COLOURS[(self.colour_index - 1).max(0) as usize]
    }

    pub fn outline_colour(&self) -> u32 {
        DARK_COLOURS[self.outline_colour_index as usize]
    }

    pub fn background_colour(&self) -> u32 {
        DARK_COLOURS[self.background_colour_index as usize]
    }

    /// How far the edge is grown, in the picture's own pixels.
    pub fn outline_width(&self) -> i32 {
        if self.outline {
            self.outline_width_index + 1
        } else {
            0
        }
    }

    pub fn font_name(&self) -> &'static str {
        FONTS[self.font_index as usize]
    }

    /// Whether going from `self` to `other` changes a drawn subtitle's pixels, rather than only its place,
    /// size, opacity or the box behind it.
    pub fn changes_bitmap(&self, other: &Self) -> bool {
        self.colour_index != other.colour_index
            || self.outline != other.outline
            || self.outline_width_index != other.outline_width_index
            || self.outline_colour_index != other.outline_colour_index
            || self.shadow != other.shadow
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_and_ranges() {
        let style = SubtitleStyle::default();
        assert_eq!(style.scale_percent, 100);
        assert_eq!(style.bottom_margin_percent, 8);
        assert!(style.outline && style.bold && !style.shadow && !style.background);
        assert_eq!(style.outline_width(), 2);
        assert_eq!(style.background_opacity_percent, 60);
        assert_eq!(style.font_name(), "Segoe UI");
        assert!(!style.recolour_text());
        assert_eq!(style.text_colour(), 0xffffff);

        let read = SubtitleStyle::read(|key| match key {
            "subtitle_scale" => Some(999),
            "subtitle_color" => Some(2),
            "subtitle_outline" => Some(0),
            "subtitle_font" => Some(40),
            "subtitle_background_color" => Some(-3),
            _ => None,
        });
        assert_eq!(read.scale_percent, 200);
        assert!(read.recolour_text());
        assert_eq!(read.text_colour(), 0xffde00);
        assert_eq!(read.outline_width(), 0);
        assert_eq!(read.font_name(), "Trebuchet MS");
        assert_eq!(read.background_colour(), 0x000000);
        // The last colour choice is reachable: the index runs one past the list's first entry.
        assert_eq!(SubtitleStyle::read(|k| (k == "subtitle_color").then_some(4)).text_colour(), 0x3ce63c);
    }

    #[test]
    fn one_value_replaced_and_what_redraws() {
        let style = SubtitleStyle::default();
        let bigger = style.with("subtitle_scale", 150);
        assert_eq!(bigger.scale_percent, 150);
        assert!(!style.changes_bitmap(&bigger));
        assert!(style.changes_bitmap(&style.with("subtitle_shadow", 1)));
        assert!(style.changes_bitmap(&style.with("subtitle_outline_color", 2)));
        assert!(!style.changes_bitmap(&style.with("subtitle_background", 1)));
        assert!(owns("subtitle_bold") && !owns("volume"));
    }
}
