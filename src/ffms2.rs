mod av;
mod error;
mod ffi;
mod format;
mod frame;
mod index;
mod scale;
mod source;
mod track;

pub use format::{PixelFormat, PixelLayout};
pub use frame::FilmGrain;
pub use index::{Index, video_times};
pub use source::{Flip, GrainMode, Options, VideoSource};
pub use track::PacketSize;

pub fn silence_ffmpeg() {
    unsafe { ffi::av_log_set_level(ffi::AV_LOG_QUIET) };
}
