//! YouTube subtitles. Unlike broadcast subtitles they are not streams in the media but WebVTT URLs reported
//! alongside it: the chosen one is fetched and handed to the player. A menu choice holds for the channel
//! visit; otherwise the language settings decide.

use std::sync::Arc;
use std::time::Duration;

use alptra_engine::iptv::youtube::YoutubeSubtitleTrack;
use alptra_player::Cue;
use gpui::Context;

use super::super::menus::MenuAction;
use super::super::tv;
use super::super::ui::MenuEntry;
use super::controls::MenuChoice;
use super::media;
use super::AlptraApp;
use crate::i18n::t;

#[derive(Default)]
pub struct YoutubeSubtitles {
    /// Language picked from the menu; empty for none; None follows the settings.
    pub choice: Option<String>,
    /// Whether subtitles were shown before the channel opened; restored on leave.
    pub visible_before: bool,
    /// The player and the URL its cues came from.
    applied: Option<(u64, Option<String>)>,
    loading: Option<String>,
    /// Last fetched subtitles, by URL.
    fetched: Option<(String, Arc<Vec<Cue>>)>,
}

fn fetch(url: &str) -> Result<Vec<Cue>, String> {
    let agent = ureq::AgentBuilder::new()
        .timeout(Duration::from_secs(15))
        .user_agent(alptra_engine::iptv::refresher::DEFAULT_USER_AGENT)
        .build();
    let text = agent.get(url).call().map_err(|e| e.to_string())?.into_string().map_err(|e| e.to_string())?;
    Ok(alptra_player::subtitle::parse_webvtt(&text))
}

impl AlptraApp {
    fn youtube_subtitle_wanted(&self) -> Option<YoutubeSubtitleTrack> {
        let media = self.current_media()?;
        media::subtitle_track_for(&media, self.youtube.subtitles.choice.as_deref(), &self.subtitles.languages).cloned()
    }

    /// Subtitles the current video should have, handed to its player once fetched.
    pub(super) fn youtube_subtitles_tick(&mut self, cx: &mut Context<Self>) {
        if !self.youtube_on_screen() {
            return;
        }
        let Some(serial) = self.tv.player.as_ref().map(|p| p.serial) else { return };
        let wanted = self.youtube_subtitle_wanted();
        let url = wanted.as_ref().map(|w| w.url.clone());
        let key = (serial, url.clone());
        if self.youtube.subtitles.applied.as_ref() == Some(&key) {
            return;
        }
        let Some(wanted) = wanted else {
            if let Some(playing) = &self.tv.player {
                playing.player.set_external_subtitles(None);
            }
            self.youtube.subtitles.applied = Some(key);
            return;
        };
        let cues = self.youtube.subtitles.fetched.as_ref().filter(|(at, _)| *at == wanted.url).map(|(_, c)| c.clone());
        if let Some(cues) = cues {
            if let Some(playing) = &self.tv.player {
                playing.player.set_external_subtitles(Some(cues.as_ref().clone()));
            }
            log::info!(
                "youtube: {} subtitles{} ({} cues)",
                wanted.language,
                if wanted.automatic { " (automatic)" } else { "" },
                cues.len()
            );
            self.youtube.subtitles.applied = Some(key);
            self.subtitles.visible = true;
            cx.notify();
            return;
        }
        if self.youtube.subtitles.loading.as_deref() == Some(wanted.url.as_str()) {
            return;
        }
        self.youtube.subtitles.loading = Some(wanted.url.clone());
        let address = wanted.url.clone();
        tv::work(cx, move || fetch(&address), move |app, fetched, _| {
            if app.youtube.subtitles.loading.as_deref() != Some(wanted.url.as_str()) {
                return;
            }
            app.youtube.subtitles.loading = None;
            match fetched {
                Ok(cues) => app.youtube.subtitles.fetched = Some((wanted.url.clone(), Arc::new(cues))),
                Err(why) => {
                    log::info!("youtube: the {} subtitles did not open: {why}", wanted.language);
                    // Not requested again on this player.
                    app.youtube.subtitles.applied = Some(key);
                }
            }
        });
    }

    /// The subtitle part of the track menu.
    pub(super) fn youtube_subtitle_entries(&self, entries: &mut Vec<MenuEntry<MenuAction>>) {
        let Some(media) = self.current_media().filter(|m| !m.subtitles.is_empty()) else { return };
        if !entries.is_empty() {
            entries.push(MenuEntry::separator());
        }
        entries.push(MenuEntry::heading(t("Subtitles")));
        let shown = if self.subtitles.visible { self.youtube_subtitle_wanted().map(|w| w.url) } else { None };
        entries.push(MenuEntry::choice(t("Off"), shown.is_none(), MenuAction::Youtube(MenuChoice::SubtitlesOff)));
        for track in &media.subtitles {
            let label = if track.automatic { format!("{}  ·  {}", track.name, t("automatic")) } else { track.name.clone() };
            entries.push(MenuEntry::choice(
                label,
                shown.as_deref() == Some(track.url.as_str()),
                MenuAction::Youtube(MenuChoice::Subtitles(track.clone())),
            ));
        }
    }

    pub(super) fn choose_youtube_subtitles(&mut self, track: Option<YoutubeSubtitleTrack>, cx: &mut Context<Self>) {
        match track {
            Some(track) => {
                log::info!("youtube: {} subtitles chosen", track.language);
                self.youtube.subtitles.choice = Some(track.language);
                self.subtitles.visible = true;
            }
            None => {
                log::info!("youtube: subtitles off");
                self.youtube.subtitles.choice = Some(String::new());
                self.subtitles.visible = false;
                self.hide_subtitle(cx);
            }
        }
        self.youtube_subtitles_tick(cx);
    }

    /// The channel visit ended: subtitles it enabled are turned off again.
    pub(super) fn youtube_subtitles_left(&mut self, cx: &mut Context<Self>) {
        self.youtube.subtitles.applied = None;
        self.youtube.subtitles.loading = None;
        self.subtitles.visible = self.youtube.subtitles.visible_before;
        if !self.subtitles.visible {
            self.hide_subtitle(cx);
        }
    }
}
