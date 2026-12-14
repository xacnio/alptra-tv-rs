//! SponsorBlock for playlist channels that enable it: community-marked segments of the current video are
//! skipped, offered as a button, or ignored, per category. Skips advance the channel clock; a segment that
//! runs to the end advances to the next video.

use std::collections::{HashMap, HashSet};

use alptra_engine::iptv::sponsor_block::{self, SponsorSegment};
use alptra_engine::iptv::youtube_options::{SponsorBlockAction, YoutubeSponsorBlockSettings};
use alptra_player::State;
use gpui::Context;

use super::super::seek::{SeekMark, SeekOwner};
use super::super::tv;
use super::AlptraApp;

#[derive(Default)]
pub struct Sponsor {
    /// Segments by video; None while being fetched.
    segments: HashMap<String, Option<Vec<SponsorSegment>>>,
    /// Segments already skipped in this playback, so seeking back into one does not skip it again.
    handled: HashSet<String>,
    video: Option<String>,
    pub offered: Option<SponsorSegment>,
}

/// SponsorBlock's own colour per category, matching its site.
pub fn colour(category: &str) -> u32 {
    match category {
        "sponsor" => 0x00d400,
        "selfpromo" => 0xffff00,
        "interaction" => 0xcc00ff,
        "intro" => 0x00ffff,
        "outro" => 0x0202ed,
        "preview" => 0x008fd6,
        "hook" => 0x395699,
        "filler" => 0x7300ff,
        "music_offtopic" => 0xff9900,
        _ => 0xaaaaaa,
    }
}

/// Display name of a category, an English key of the string tables.
pub fn category_name(category: &str) -> &'static str {
    match category {
        "sponsor" => "Sponsor",
        "selfpromo" => "Self-promotion",
        "interaction" => "Interaction reminder",
        "intro" => "Intro",
        "outro" => "Endcards and credits",
        "preview" => "Preview and recap",
        "hook" => "Hook and greetings",
        "filler" => "Filler tangent",
        "music_offtopic" => "Non-music section",
        _ => "",
    }
}

/// Among segments containing the position: the strongest action, then the one reaching furthest.
pub fn segment_at<'a>(
    segments: &'a [SponsorSegment],
    at: f64,
    settings: &YoutubeSponsorBlockSettings,
    handled: &HashSet<String>,
) -> Option<&'a SponsorSegment> {
    segments
        .iter()
        .filter(|s| {
            at >= s.start
                && at < s.end - 0.3
                && !(settings.action_for(&s.category) == SponsorBlockAction::SKIP && handled.contains(&s.id))
        })
        .max_by(|a, b| {
            settings
                .action_for(&a.category)
                .cmp(&settings.action_for(&b.category))
                .then(a.end.total_cmp(&b.end))
        })
}

impl AlptraApp {
    /// A video is on screen: fetches its segments and watches them during playback.
    pub(super) fn watch_sponsor_block(&mut self, cx: &mut Context<Self>) {
        let Some(on_air) = self.youtube.on_air.clone() else { return };
        if !on_air.state.sponsor_block.enabled {
            self.stop_sponsor_block();
            return;
        }
        if self.youtube.sponsor.video.as_deref() != Some(on_air.video_id.as_str()) {
            self.youtube.sponsor.video = Some(on_air.video_id.clone());
            self.youtube.sponsor.handled.clear();
            self.hide_sponsor_skip();
        }
        let id = on_air.video_id.clone();
        if self.youtube.sponsor.segments.contains_key(&id) {
            self.sponsor_marks();
            return;
        }
        self.youtube.sponsor.segments.insert(id.clone(), None);
        tv::work(
            cx,
            move || {
                let categories: Vec<&str> = YoutubeSponsorBlockSettings::CATEGORIES.to_vec();
                (sponsor_block::segments(&id, &categories), id)
            },
            |app, (result, id), cx| {
                match result {
                    Ok(segments) => {
                        log::info!("sponsorblock: {} segments in {id}", segments.len());
                        app.youtube.sponsor.segments.insert(id, Some(segments));
                    }
                    Err(e) => {
                        log::info!("sponsorblock: {id} could not be read: {e}");
                        app.youtube.sponsor.segments.insert(id, Some(Vec::new()));
                    }
                }
                app.sponsor_marks();
                cx.notify();
            },
        );
    }

    pub(super) fn stop_sponsor_block(&mut self) {
        self.youtube.sponsor.video = None;
        self.youtube.sponsor.handled.clear();
        self.hide_sponsor_skip();
    }

    pub(super) fn hide_sponsor_skip(&mut self) {
        self.youtube.sponsor.offered = None;
    }

    /// Segments of the current video as coloured ranges on the timeline.
    pub(super) fn sponsor_marks(&mut self) {
        if self.seek.owner != Some(SeekOwner::Youtube) {
            return;
        }
        let Some(on_air) = self.youtube.on_air.as_ref() else { return };
        let segments = match self.youtube.sponsor.segments.get(&on_air.video_id) {
            Some(Some(segments)) if on_air.state.sponsor_block.enabled => segments.clone(),
            _ => Vec::new(),
        };
        self.seek.marks = segments
            .iter()
            .map(|s| SeekMark {
                start: s.start,
                end: s.end,
                colour: colour(&s.category),
                label: crate::i18n::t_owned(category_name(&s.category)),
            })
            .collect();
    }

    /// Four times a second: skips or offers the segment the position is in.
    pub(super) fn sponsor_tick(&mut self, cx: &mut Context<Self>) {
        let generation = self.tv.generation();
        let Some(on_air) = self.youtube.on_air.clone() else { return };
        let playing = self.tv.player.as_ref().is_some_and(|p| p.player.state() == State::Playing);
        if !on_air.state.sponsor_block.enabled
            || on_air.generation != generation
            || self.youtube.changing_video
            || self.youtube.opening_switch == Some(generation)
            || self.tv.paused
            || !playing
            || self.youtube.clock.held()
        {
            return;
        }
        let Some(Some(segments)) = self.youtube.sponsor.segments.get(&on_air.video_id) else { return };
        let Some(at) = self.picture_position() else { return };
        let settings = &on_air.state.sponsor_block;
        let Some(inside) = segment_at(segments, at, settings, &self.youtube.sponsor.handled).cloned() else {
            if self.youtube.sponsor.offered.take().is_some() {
                cx.notify();
            }
            return;
        };
        match settings.action_for(&inside.category) {
            SponsorBlockAction::SKIP if self.youtube.sponsor.handled.insert(inside.id.clone()) => {
                self.skip_segment(&inside, cx);
            }
            SponsorBlockAction::BUTTON => {
                if self.youtube.sponsor.offered.as_ref().is_none_or(|o| o.id != inside.id) {
                    self.youtube.sponsor.offered = Some(inside);
                    cx.notify();
                }
            }
            _ => self.hide_sponsor_skip(),
        }
    }

    /// The offered segment skipped from its button.
    pub(super) fn skip_offered_segment(&mut self, cx: &mut Context<Self>) {
        if let Some(segment) = self.youtube.sponsor.offered.clone() {
            self.youtube.sponsor.handled.insert(segment.id.clone());
            self.skip_segment(&segment, cx);
        }
    }

    /// Skips past a segment: seeks to its end and advances the clock, or the next video at the end.
    fn skip_segment(&mut self, segment: &SponsorSegment, cx: &mut Context<Self>) {
        let Some(on_air) = self.youtube.on_air.clone() else { return };
        let Some(at) = self.picture_position() else { return };
        let duration = self
            .tv
            .player
            .as_ref()
            .and_then(|p| p.player.duration())
            .filter(|d| *d > 0.0)
            .unwrap_or(f64::from(on_air.video().seconds));
        self.hide_sponsor_skip();
        if segment.end >= duration - 1.5 {
            self.move_clock((duration - at).max(0.0), cx);
            log::info!("sponsorblock: {} to the end of {} skipped; the next video", segment.category, on_air.video_id);
            self.forget_preparation();
            self.reopen_playlist(on_air, cx);
            return;
        }
        self.move_clock(segment.end - at, cx);
        log::info!(
            "sponsorblock: {} {:.1}-{:.1} s of {} skipped",
            segment.category,
            segment.start,
            segment.end,
            on_air.video_id
        );
        self.youtube.seeked_at = Some(std::time::Instant::now());
        if let Some(playing) = &self.tv.player {
            playing.player.seek(segment.end);
        }
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn segment(id: &str, category: &str, start: f64, end: f64) -> SponsorSegment {
        SponsorSegment { id: id.into(), category: category.into(), start, end }
    }

    #[test]
    fn the_strongest_segment_wins() {
        let settings = YoutubeSponsorBlockSettings { enabled: true, ..YoutubeSponsorBlockSettings::off() };
        let segments =
            [segment("o", "outro", 100.0, 200.0), segment("s", "sponsor", 120.0, 150.0), segment("f", "filler", 0.0, 300.0)];
        let mut handled = HashSet::new();
        assert_eq!(segment_at(&segments, 130.0, &settings, &handled).map(|s| s.id.as_str()), Some("s"));
        assert_eq!(segment_at(&segments, 110.0, &settings, &handled).map(|s| s.id.as_str()), Some("o"));
        handled.insert("s".to_owned());
        assert_eq!(segment_at(&segments, 130.0, &settings, &handled).map(|s| s.id.as_str()), Some("o"));
        // The last moments of a segment are left to play.
        assert_eq!(segment_at(&segments, 199.8, &settings, &handled).map(|s| s.id.as_str()), Some("f"));
        assert!(segment_at(&segments, 400.0, &settings, &handled).is_none());
        assert_eq!(category_name("selfpromo"), "Self-promotion");
        assert_eq!(colour("sponsor"), 0x00d400);
    }
}
