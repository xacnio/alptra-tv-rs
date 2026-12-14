//! A playlist channel's choices: how it plays, and what is done with SponsorBlock's segments.

use std::collections::HashMap;

use serde_json::{Map, Value};

/// How a playlist channel plays.
pub struct YoutubeChannelMode;

impl YoutubeChannelMode {
    /// As a television channel: round the clock from when it was added, watched or not.
    pub const LIVE: i32 = 0;
    /// On from where it was left the last time it was watched.
    pub const RESUME: i32 = 1;
}

/// What is done with one kind of SponsorBlock segment.
pub struct SponsorBlockAction;

impl SponsorBlockAction {
    pub const NOTHING: i32 = 0;
    pub const BUTTON: i32 = 1;
    pub const SKIP: i32 = 2;
}

/// Whether SponsorBlock is used at all, and for each kind of segment what is done with it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct YoutubeSponsorBlockSettings {
    pub enabled: bool,
    pub actions: HashMap<String, i32>,
}

impl YoutubeSponsorBlockSettings {
    /// The kinds of segment, in the order the settings show them.
    pub const CATEGORIES: [&'static str; 9] =
        ["sponsor", "selfpromo", "interaction", "intro", "outro", "preview", "hook", "filler", "music_offtopic"];

    /// What each kind does until it is chosen otherwise: sponsors skipped, the rest offered.
    fn default_action(category: &str) -> i32 {
        match category {
            "sponsor" => SponsorBlockAction::SKIP,
            "selfpromo" | "interaction" | "intro" | "outro" => SponsorBlockAction::BUTTON,
            _ => SponsorBlockAction::NOTHING,
        }
    }

    fn defaults() -> HashMap<String, i32> {
        Self::CATEGORIES.iter().map(|c| ((*c).to_owned(), Self::default_action(c))).collect()
    }

    pub fn off() -> Self {
        Self { enabled: false, actions: Self::defaults() }
    }

    pub fn action_for(&self, category: &str) -> i32 {
        self.actions.get(category).copied().unwrap_or_else(|| Self::default_action(category))
    }

    /// The kinds that are skipped or offered; the ones to ask SponsorBlock for.
    pub fn active_categories(&self) -> Vec<&'static str> {
        Self::CATEGORIES.iter().copied().filter(|c| self.action_for(c) != SponsorBlockAction::NOTHING).collect()
    }

    pub fn to_json(&self) -> String {
        let mut actions = Map::new();
        for category in Self::CATEGORIES {
            actions.insert(category.to_owned(), Value::from(self.action_for(category)));
        }
        let mut root = Map::new();
        root.insert("enabled".into(), Value::Bool(self.enabled));
        root.insert("actions".into(), Value::Object(actions));
        Value::Object(root).to_string()
    }

    pub fn parse(json: &str) -> Self {
        if json.trim().is_empty() {
            return Self::off();
        }
        let Ok(Value::Object(root)) = serde_json::from_str::<Value>(json) else {
            return Self::off();
        };
        let enabled = matches!(root.get("enabled"), Some(Value::Bool(true)));
        let mut actions = Self::defaults();
        if let Some(Value::Object(stored)) = root.get("actions") {
            for (name, value) in stored {
                if let Some(action) = value.as_i64().and_then(|n| i32::try_from(n).ok()) {
                    actions.insert(name.clone(), action.clamp(SponsorBlockAction::NOTHING, SponsorBlockAction::SKIP));
                }
            }
        }
        Self { enabled, actions }
    }
}

impl Default for YoutubeSponsorBlockSettings {
    fn default() -> Self {
        Self::off()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips_and_clamps() {
        let parsed = YoutubeSponsorBlockSettings::parse(r#"{"enabled":true,"actions":{"intro":7,"hook":1,"x":2.5}}"#);
        assert!(parsed.enabled);
        assert_eq!(parsed.action_for("intro"), SponsorBlockAction::SKIP);
        assert_eq!(parsed.action_for("hook"), SponsorBlockAction::BUTTON);
        assert_eq!(parsed.action_for("sponsor"), SponsorBlockAction::SKIP);
        assert_eq!(parsed.action_for("filler"), SponsorBlockAction::NOTHING);
        let json = parsed.to_json();
        assert!(json.starts_with(r#"{"enabled":true,"actions":{"sponsor":2,"selfpromo":1,"#));
        assert_eq!(YoutubeSponsorBlockSettings::parse(&json), parsed_known(&parsed));
        assert_eq!(YoutubeSponsorBlockSettings::parse("not json"), YoutubeSponsorBlockSettings::off());
        assert_eq!(
            YoutubeSponsorBlockSettings::off().active_categories(),
            vec!["sponsor", "selfpromo", "interaction", "intro", "outro"]
        );
    }

    fn parsed_known(settings: &YoutubeSponsorBlockSettings) -> YoutubeSponsorBlockSettings {
        let mut known = settings.clone();
        known.actions.retain(|k, _| YoutubeSponsorBlockSettings::CATEGORIES.contains(&k.as_str()));
        known
    }
}
