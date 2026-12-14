//! Playback: FFmpeg demux/decode, video on a shared D3D11 surface (CPU frames elsewhere), WASAPI audio
//! (cpal elsewhere), subtitles and broadcast teletext.

mod audio;
#[cfg(windows)]
pub mod capture;
#[cfg(not(windows))]
#[path = "capture_cpu.rs"]
pub mod capture;
mod clock;
#[cfg(windows)]
mod convert;
#[cfg(windows)]
mod d3d;
mod demux;
mod ffi;
mod player;
mod pixels;
mod queue;
mod record;
pub mod sink;
pub mod subtitle;
pub mod tap;
pub mod teletext;
mod video;
#[cfg(windows)]
#[path = "wasapi.rs"]
mod device;
#[cfg(not(windows))]
#[path = "cpal_sink.rs"]
mod device;

pub use player::{
    AudioOutput, AudioTrack, Event, MediaInfo, Options, Player, Recorder, Shared, State, Stats, SurfaceInfo, VideoTrack,
};
pub use record::Recording;
pub use subtitle::{Cue, Subtitle, SubtitleBitmap, SubtitleTrack};
pub use device::{audio_devices, check_output, AudioDevice};

/// Legacy alias for [`Player`].
pub type VideoPlayer = Player;

pub fn ffmpeg_version() -> String {
    unsafe { std::ffi::CStr::from_ptr(ffmpeg_sys_next::av_version_info()) }.to_string_lossy().into_owned()
}
