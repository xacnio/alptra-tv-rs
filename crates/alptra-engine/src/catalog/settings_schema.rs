//! Every stored preference as data, so one renderer draws them all. Values, ranges and enum orders follow
//! the native application, so a change means the same thing in both.

use super::{languages, recording_names};

use SettingDefault::{Int, Text};
use SettingKind::{Choice, Language, Number, Secret, Toggle, UtcOffset};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SettingKind {
    Toggle,
    Number,
    Choice,
    Text,
    Secret,
    /// Chosen from a list, stored as the three letter code the broadcast declares.
    Language,
    /// Minutes from UTC, stored as a number, chosen from the offsets there are.
    UtcOffset,
}

/// A schema entry's default, as stored.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SettingDefault {
    Int(i32),
    Text(&'static str),
}

impl SettingDefault {
    pub fn as_int(self) -> i32 {
        match self {
            Self::Int(value) => value,
            Self::Text(text) => text.trim().parse().unwrap_or(0),
        }
    }

    pub fn as_text(self) -> String {
        match self {
            Self::Int(value) => value.to_string(),
            Self::Text(text) => text.to_owned(),
        }
    }
}

/// A setting's current value, typed the way its entry describes it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SettingValue {
    Bool(bool),
    Int(i32),
    Text(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SettingDefinition {
    pub key: &'static str,
    pub group: &'static str,
    pub label: &'static str,
    pub kind: SettingKind,
    pub default: SettingDefault,
    pub description: Option<&'static str>,
    pub minimum: i32,
    pub maximum: i32,
    pub unit: Option<&'static str>,
    pub choices: Option<&'static [&'static str]>,
    /// Shown only while this other key is on. Several keys are separated by
    /// commas, and a key after '!' has to be off.
    pub depends_on: Option<&'static str>,
}

impl SettingDefinition {
    const fn new(
        key: &'static str,
        group: &'static str,
        label: &'static str,
        kind: SettingKind,
        default: SettingDefault,
    ) -> Self {
        Self {
            key,
            group,
            label,
            kind,
            default,
            description: None,
            minimum: 0,
            maximum: 0,
            unit: None,
            choices: None,
            depends_on: None,
        }
    }

    const fn describe(self, description: &'static str) -> Self {
        Self { description: Some(description), ..self }
    }

    const fn range(self, minimum: i32, maximum: i32) -> Self {
        Self { minimum, maximum, ..self }
    }

    const fn unit(self, unit: &'static str) -> Self {
        Self { unit: Some(unit), ..self }
    }

    const fn choices(self, choices: &'static [&'static str]) -> Self {
        Self { choices: Some(choices), ..self }
    }

    const fn depends_on(self, keys: &'static str) -> Self {
        Self { depends_on: Some(keys), ..self }
    }
}

/// The application id registered for Rich Presence; anyone may use their own in Settings.
pub const DEFAULT_DISCORD_APPLICATION_ID: &str = "1551670515788415097";

/// The program as a whole: its language, its clock, what it opens on.
pub const GENERAL: &str = "General";
/// How the program looks: theme, size, panels and the light round the picture.
pub const APPEARANCE: &str = "Appearance";
/// The picture itself: its shape and how it is decoded.
pub const PICTURE: &str = "Picture";
pub const PLAYBACK: &str = "Playback";
pub const SUBTITLES: &str = "Subtitles";
pub const RECORDING: &str = "Recording";
pub const DISCORD: &str = "Discord";
pub const VOD: &str = "VOD";

const fn def(
    key: &'static str,
    group: &'static str,
    label: &'static str,
    kind: SettingKind,
    default: SettingDefault,
) -> SettingDefinition {
    SettingDefinition::new(key, group, label, kind, default)
}

const COLOURS: &[&str] = &["Black", "Dark grey", "Dark blue"];

pub static ALL: &[SettingDefinition] = &[
    def("language", GENERAL, "Interface language", Choice, Int(0)).choices(&["Türkçe", "English", "Deutsch"]),
    def("timezone_offset_minutes", GENERAL, "Time zone offset", UtcOffset, Int(180))
        .describe("Applied to the clock the satellite broadcasts.")
        .range(-720, 840),
    // This application's own; the native one always opens its last channel.
    def("open_last_channel", GENERAL, "Open the last channel at start", Toggle, Int(1))
        .describe("The channel that was on when the application closed opens again."),
    // A satellite channel of the mixed list and its internet source (synced).
    def("fallback_no_receiver", GENERAL, "Use the internet source with no receiver", Toggle, Int(1))
        .describe("With no receiver connected, a satellite channel of the mixed list opens from its internet source."),
    def("fallback_on_failure", GENERAL, "Go over the internet when the dish fails", Toggle, Int(1)).describe(
        "No signal, the receiver in use, no picture or a channel that cannot be decrypted: the channel goes on from its internet source.",
    ),
    def("discord_presence", DISCORD, "Discord Rich Presence", Toggle, Int(0))
        .describe("Show what you are watching in your Discord profile. Discord must be running on this computer."),
    def("discord_application_id", DISCORD, "Discord Application ID", SettingKind::Text, Text(DEFAULT_DISCORD_APPLICATION_ID))
        .describe("You can use an application of your own from the Discord Developer Portal.")
        .depends_on("discord_presence"),
    def("discord_show_channel", DISCORD, "Show channel name", Toggle, Int(1))
        .describe("Shows the television channel, playlist or streamer.")
        .depends_on("discord_presence"),
    def("discord_show_content", DISCORD, "Show programme or video", Toggle, Int(1))
        .describe("Shows the current programme, YouTube video or live-stream category.")
        .depends_on("discord_presence"),
    def("discord_show_image", DISCORD, "Show channel or video image", Toggle, Int(1))
        .describe("Uses a channel logo or YouTube thumbnail when Discord can reach it.")
        .depends_on("discord_presence"),
    def("discord_show_elapsed", DISCORD, "Show watching time", Toggle, Int(1))
        .describe("Shows how long the current channel or video has been open.")
        .depends_on("discord_presence"),
    def("discord_show_link", DISCORD, "Show Alptra TV button", Toggle, Int(1))
        .describe(
            "Adds a button to Alptra TV's page under your activity. Others see it; Discord does not show it on your own profile.",
        )
        .depends_on("discord_presence"),
    // This application's own; the native one never reads it.
    def("app_theme", APPEARANCE, "Theme", Choice, Int(0)).choices(&["Use system setting", "Light", "Dark"]),
    def("font_scale", APPEARANCE, "Interface size", Number, Int(130))
        .describe("Scales the whole interface.")
        .range(80, 200)
        .unit("%"),
    def("panel_width", APPEARANCE, "Channel list width", Number, Int(26)).range(15, 50).unit("%"),
    def("transparency", APPEARANCE, "Panel transparency", Number, Int(20)).range(0, 90).unit("%"),
    // Held in memory only while a channel is on; 0 disables it (pausing freezes the picture).
    def("timeshift_mb", PLAYBACK, "Hold the broadcast to pause it", Number, Int(128))
        .describe(
            "Memory kept for the last few minutes of the channel, so it can be paused and gone back over. \
             Nothing is written to the disk. Around two minutes of a television channel for every hundred megabytes; \
             zero holds nothing.",
        )
        .range(0, 1024)
        .unit("MB"),
    // This application's own. Every stored value but 0 reads as on (legacy 1 = bands, 2 = whole window).
    def("ambient_light", APPEARANCE, "Ambient light", Toggle, Int(1))
        .describe("The picture's own colours behind the whole window."),
    def("ambient_dim", APPEARANCE, "Ambient light dimming", Number, Int(0))
        .describe(
            "How much of the light is taken away: towards black in a dark theme, towards the window's light ground in a light one.",
        )
        .range(0, 90)
        .unit("%")
        .depends_on("ambient_light"),
    // The native key and meaning: black while the next channel opens, rather than the last frame.
    def("blank_on_switch", APPEARANCE, "Black screen on channel change", Toggle, Int(0)).describe(
        "Clears the picture to black while the next channel opens, instead of keeping the previous channel's last frame.",
    ),
    // This application's own; the native one never reads it.
    def("channel_transition", APPEARANCE, "Channel change effect", Choice, Int(1))
        .describe(
            "How the picture goes from one channel to the next, on satellite and internet channels. It starts once the next channel's picture is there, so a change is no slower. To a higher channel number the new picture comes in from the right. YouTube playlist channels use it between videos too.",
        )
        .choices(&["Off", "Crossfade", "Fade through black", "Slide", "Zoom", "Wipe"])
        .depends_on("!blank_on_switch"),
    def("channel_transition_speed", APPEARANCE, "Channel change effect speed", Choice, Int(1))
        .choices(&["Fast", "Normal", "Slow"])
        .depends_on("channel_transition,!blank_on_switch"),
    // This application's own; the native one never reads it.
    def("full_screen_controls", APPEARANCE, "Controls over the picture", Choice, Int(0))
        .describe(
            "What brings the control bar up in full screen and in a window without a frame. A click on the picture always shows or hides it.",
        )
        .choices(&["When the pointer moves", "When the picture is clicked"]),
    def("video_aspect", PICTURE, "Aspect ratio", Choice, Int(1))
        .choices(&["Original", "Fill", "16:9", "4:3", "As broadcast", "Zoom"]),
    // This application's own; the native one never reads it.
    def("window_follows_picture", PICTURE, "Fit the window to the picture", Toggle, Int(1)).describe(
        "The window takes the shape of each channel's picture. When off, the picture keeps a 16:9 frame in the window, a picture of another shape is shown in it with black bands, and the window's size does not change with the channel.",
    ),
    def("animate_window_shape", PICTURE, "Animate window resizing", Toggle, Int(1))
        .describe("When the picture's shape changes, the window widens or narrows smoothly instead of at once.")
        .depends_on("window_follows_picture"),
    def("hwdec_mode", PICTURE, "Hardware decoding", Choice, Int(0))
        .describe(
            "A failing hardware decoder looks like a reception fault: green, blocky or frozen. Software decoding rules it out.",
        )
        .choices(&["Automatic", "D3D11VA", "DXVA2", "Software only"]),
    // This application's own; the native one never reads it.
    def("copyright_mode", PICTURE, "Copyright mode", Toggle, Int(0)).describe(
        "Blurs the broadcast's picture, teletext and subtitles, for screenshots and screen recordings that are shared. The program, channel names and logos stay sharp.",
    ),
    def("volume", PLAYBACK, "Volume", Number, Int(100)).range(0, 100).unit("%"),
    def("muted", PLAYBACK, "Muted", Toggle, Int(0)),
    // Two preferences each: the first one the channel carries is opened, otherwise it plays as broadcast.
    // The first audio key is the native application's.
    def("default_audio_language_code", PLAYBACK, "Audio language, first choice", Language, Text(languages::NO_PREFERENCE))
        .describe("Opened when the channel carries it."),
    def("audio_language_2", PLAYBACK, "Audio language, second choice", Language, Text(languages::NO_PREFERENCE))
        .describe("Opened when the first choice is not there."),
    def(
        "default_subtitle_language_code",
        SUBTITLES,
        "Subtitle language, first choice",
        Language,
        Text(languages::NO_PREFERENCE),
    )
    .describe("Shown when the channel carries it. No preference leaves subtitles off."),
    def("subtitle_language_2", SUBTITLES, "Subtitle language, second choice", Language, Text(languages::NO_PREFERENCE))
        .describe("Shown when the first choice is not there."),
    // DVB subtitles are recovered as words before drawing, so face and weight apply too.
    def("subtitle_scale", SUBTITLES, "Size", Number, Int(100)).range(50, 200).unit("%"),
    // Lifted a little by default, above the channel's own captions and tickers.
    def("subtitle_margin", SUBTITLES, "Bottom margin", Number, Int(8))
        .describe("Zero leaves the subtitle where the broadcast puts it.")
        .range(0, 40)
        .unit("%"),
    def("subtitle_color", SUBTITLES, "Text colour", Choice, Int(0))
        .choices(&["Broadcaster's own", "White", "Yellow", "Cyan", "Green"]),
    def("subtitle_opacity", SUBTITLES, "Opacity", Number, Int(100)).range(30, 100).unit("%"),
    def("subtitle_outline", SUBTITLES, "Outline", Toggle, Int(1)),
    def("subtitle_outline_width", SUBTITLES, "Outline thickness", Choice, Int(1))
        .choices(&["Thin", "Medium", "Thick"])
        .depends_on("subtitle_outline"),
    def("subtitle_outline_color", SUBTITLES, "Outline colour", Choice, Int(0))
        .choices(COLOURS)
        .depends_on("subtitle_outline"),
    def("subtitle_shadow", SUBTITLES, "Shadow", Toggle, Int(0)),
    def("subtitle_background", SUBTITLES, "Background box", Toggle, Int(0)),
    def("subtitle_background_color", SUBTITLES, "Box colour", Choice, Int(0))
        .choices(COLOURS)
        .depends_on("subtitle_background"),
    def("subtitle_background_opacity", SUBTITLES, "Box opacity", Number, Int(60))
        .range(10, 100)
        .unit("%")
        .depends_on("subtitle_background"),
    def("subtitle_font", SUBTITLES, "Font", Choice, Int(0))
        .describe("Also applies to DVB subtitles recovered as text.")
        .choices(&[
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
        ]),
    def("subtitle_bold", SUBTITLES, "Bold", Toggle, Int(1)),
    // The folder is the native application's key, read by both; the rest are this application's own.
    def(recording_names::DIRECTORY_KEY, RECORDING, "Recording folder", SettingKind::Text, Text(""))
        .describe("Where recordings are written. Empty is the folder beside the channel database."),
    def(recording_names::FOLDERS_KEY, RECORDING, "Folders inside it", Choice, Int(0))
        .describe("Files kept together in one folder, or sorted into folders of their own as they are recorded.")
        .choices(&["None", "One per channel", "One per day", "One per channel, then per day"]),
    def(recording_names::FORMAT_KEY, RECORDING, "File name", SettingKind::Text, Text(recording_names::DEFAULT_FORMAT))
        .describe(
            "{channel}, {number} and {title} are the channel and the programme; anything else in braces is the start's date and time, as {yyyy-MM-dd} or {HH.mm}.",
        ),
    def("recording_pre_minutes", RECORDING, "Start early by", Number, Int(5))
        .describe("Scheduled recordings begin this far before the listed time.")
        .range(0, 30)
        .unit("min"),
    def("recording_post_minutes", RECORDING, "Stop late by", Number, Int(6)).range(0, 60).unit("min"),
    def("tmdb_enabled", VOD, "Use TMDB", Toggle, Int(1)).describe(
        "Ratings, genres, plot summaries and wide pictures from themoviedb.org. Turned off, nothing is asked of TMDB and what it gave is not shown; the key is kept for when it is turned on again.",
    ),
    def("tmdb_api_key", VOD, "TMDB API key", Secret, Text(""))
        .describe(
            "Picks the film and series catalogue's featured titles by a trustworthy rating and shows a proper wide picture behind them, rather than a provider's own often unreliable rating and a stretched poster. A free key is read from your own account at themoviedb.org, under Settings, API. Left empty, the featured titles fall back to the provider's own rating and poster.",
        )
        .depends_on("tmdb_enabled"),
    def("omdb_enabled", VOD, "Use OMDb", Toggle, Int(1)).describe(
        "IMDb ratings from omdbapi.com for titles TMDB has none for. Turned off, nothing is asked of OMDb and what it gave is not shown; the key is kept for when it is turned on again.",
    ),
    def("omdb_api_key", VOD, "OMDb API key", Secret, Text(""))
        .describe(
            "A second, extra rating source for a title TMDB does not carry one for. Limited to 1,000 lookups a day by OMDb itself, so it fills in slowly rather than all at once. A free key is read from your own account at omdbapi.com, under API Key.",
        )
        .depends_on("omdb_enabled"),
    def("vod_show_unverified_rating", VOD, "Show the provider's own rating where TMDB/OMDb has none", Toggle, Int(0))
        .describe(
            "Off by default: a title neither TMDB nor OMDb could confirm shows no rating at all, rather than the provider's own -- sometimes on the wrong scale, sometimes simply wrong (a trailer or a fan upload rated a perfect 10 by a provider that treats it as a real film).",
        ),
];

/// The groups in the order their first setting appears.
pub fn groups() -> Vec<&'static str> {
    let mut groups: Vec<&'static str> = Vec::new();
    for setting in ALL {
        if !groups.contains(&setting.group) {
            groups.push(setting.group);
        }
    }
    groups
}

pub fn find(key: &str) -> Option<&'static SettingDefinition> {
    ALL.iter().find(|s| s.key == key)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_are_unique_and_groups_ordered() {
        for (at, setting) in ALL.iter().enumerate() {
            assert!(ALL[at + 1..].iter().all(|s| s.key != setting.key), "{}", setting.key);
        }
        assert_eq!(groups(), [GENERAL, DISCORD, APPEARANCE, PLAYBACK, PICTURE, SUBTITLES, RECORDING, VOD]);
        assert_eq!(find("recording_name_format").unwrap().default, Text(recording_names::DEFAULT_FORMAT));
        assert_eq!(ALL.len(), 57);
    }
}
