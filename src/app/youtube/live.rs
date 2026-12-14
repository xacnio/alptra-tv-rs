//! A YouTube channel's live broadcast: its /live page names the current video, which is opened at the live edge.

use std::sync::atomic::AtomicBool;

use alptra_engine::iptv::youtube::{self, YoutubeLiveChannel, YoutubeMedia};
use alptra_engine::iptv::IptvChannel;
use gpui::Context;

use super::super::playback::Source;
use super::super::tv;
use super::media::MediaError;
use super::{setup, AlptraApp};
use crate::i18n::{t, t_owned};

impl AlptraApp {
    pub(super) fn open_youtube_live(&mut self, channel: IptvChannel, handle: String, generation: u64, cx: &mut Context<Self>) {
        self.tv.stage_text = t("Opening the YouTube live channel").into();
        cx.notify();
        let height = self.effective_max_height();
        let fixed = youtube::quality_mode() == youtube::FIXED_QUALITY;
        tv::work(
            cx,
            move || -> Result<(YoutubeLiveChannel, Option<YoutubeMedia>), MediaError> {
                setup();
                let cancel = AtomicBool::new(false);
                let live = youtube::get_live_channel(&handle, &cancel).map_err(|e| MediaError::from_error(&e))?;
                let Some(video) = live.video_id.clone() else { return Ok((live, None)) };
                // Live stream URLs expire: resolved every time.
                let media = youtube::resolve(&video, height, fixed, false, &cancel).map_err(|e| MediaError::from_error(&e))?;
                Ok((live, Some(media)))
            },
            move |app, result, cx| {
                if app.tv.generation() != generation {
                    return;
                }
                match result {
                    Ok((live, None)) => {
                        log::info!("youtube live {}: offline", live.handle);
                        app.show_message(
                            t("The YouTube channel is offline"),
                            t("Try opening it again when the channel is live."),
                            cx,
                        );
                    }
                    Ok((live, Some(media))) => {
                        log::info!("switch {generation}: youtube live {} \"{}\" at {}p", live.handle, live.title, media.height);
                        let mut options = app.media_options(&channel, &media);
                        options.force_format = None;
                        app.tv.stage_text = t("Opening the YouTube channel").into();
                        app.start_player(Source::Url(media.video_url.clone()), options, generation, cx);
                    }
                    Err(e) => {
                        log::info!("youtube live: {}", e.spelled);
                        if e.limiting {
                            app.note_limited("live");
                        }
                        app.show_message(t("The YouTube channel could not be opened"), &t_owned(&e.spelled), cx);
                    }
                }
            },
        );
    }
}
