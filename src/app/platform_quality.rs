//! The picture of a Kick or Twitch channel: the heights its live playlist lists, the one playing,
//! and the viewer's limit, which holds for the session.

use std::sync::{Arc, Weak};

use alptra_engine::iptv::live_ts::LiveTransportStream;
use gpui::{AnyElement, Context};

use super::menus::MenuAction;
use super::ui::MenuEntry;
use super::AlptraApp;
use crate::i18n::{f, t};
use crate::theme::Palette;

#[derive(Default)]
pub struct PlatformQuality {
    /// The highest picture wanted; 0 is the best there is.
    pub choice: i32,
    /// The switch that opened the platform stream; news from another is dropped.
    pub opened: Option<u64>,
    /// The stream it describes: shown while that one is on screen, through a jump to live or a pause.
    pub live: Option<Weak<LiveTransportStream>>,
    pub current: i32,
    pub heights: Vec<i32>,
}

/// What the stream reader says about its picture, on its own thread.
pub enum QualityNews {
    Current(i32),
    Heights(Vec<i32>),
}

impl AlptraApp {
    /// A platform stream is opened for this switch: its picture starts unknown.
    pub(super) fn platform_quality_opened(&mut self, generation: u64) {
        let quality = &mut self.platform_quality;
        quality.opened = Some(generation);
        quality.live = None;
        quality.current = 0;
        quality.heights.clear();
    }

    /// The stream of that switch is reading.
    pub(super) fn platform_quality_live(&mut self, generation: u64, live: &Arc<LiveTransportStream>) {
        if self.platform_quality.opened == Some(generation) {
            self.platform_quality.live = Some(Arc::downgrade(live));
        }
    }

    pub(super) fn platform_quality_news(&mut self, generation: u64, news: QualityNews, cx: &mut Context<Self>) {
        if self.platform_quality.opened != Some(generation) {
            return;
        }
        match news {
            QualityNews::Current(height) if height > 0 => {
                if self.platform_quality.current != height {
                    log::info!("platform: picture {height}p");
                }
                self.platform_quality.current = height;
            }
            QualityNews::Current(_) => {}
            QualityNews::Heights(mut heights) => {
                heights.retain(|h| *h > 0);
                heights.sort_unstable_by(|a, b| b.cmp(a));
                heights.dedup();
                self.platform_quality.heights = heights;
            }
        }
        cx.notify();
    }

    pub(in crate::app) fn platform_quality_on_screen(&self) -> bool {
        let ours = self.platform_quality.live.as_ref().and_then(Weak::upgrade);
        ours.is_some_and(|ours| self.tv.live.as_ref().is_some_and(|live| Arc::ptr_eq(live, &ours)))
    }

    fn platform_quality_height(&self) -> String {
        let height = self.platform_quality.current;
        if height > 0 { format!("{height}p") } else { "—".to_owned() }
    }

    /// The quality button, for a Kick or Twitch channel on screen.
    pub(in crate::app) fn platform_bar_buttons(&mut self, palette: &Palette, cx: &mut Context<Self>) -> Vec<AnyElement> {
        if !self.platform_quality_on_screen() {
            return Vec::new();
        }
        let shown = self.platform_quality_height();
        let text = if self.tv.dock_tight || self.platform_quality.choice > 0 { shown } else { f("Auto {0}", &[&shown]) };
        vec![self.quality_chip(text, palette, cx)]
    }

    pub(in crate::app) fn platform_quality_entries(&self, entries: &mut Vec<MenuEntry<MenuAction>>) {
        let choice = self.platform_quality.choice;
        entries.push(MenuEntry::choice(t("Automatic"), choice <= 0, MenuAction::PlatformHeight(0)));
        entries.push(MenuEntry::separator());
        if self.platform_quality.heights.is_empty() {
            entries.push(MenuEntry::heading(t("Quality information is loading")));
            return;
        }
        for height in &self.platform_quality.heights {
            entries.push(MenuEntry::choice(format!("{height}p"), choice == *height, MenuAction::PlatformHeight(*height)));
        }
    }

    /// A limit chosen: the channel opens again at it, from the live edge.
    pub(in crate::app) fn choose_platform_height(&mut self, height: i32, cx: &mut Context<Self>) {
        if !self.platform_quality_on_screen() || self.platform_quality.choice == height {
            return;
        }
        let Some(channel) = self.tv.current_internet().cloned() else { return };
        self.platform_quality.choice = height;
        log::info!("platform: quality chosen {}", if height > 0 { format!("{height}p") } else { "automatic".into() });
        let generation = self.tv.next_generation();
        self.open_iptv_stream(channel, generation, cx);
    }
}
