//! FFmpeg runner, probe, frames, features, fingerprint, sprite.
//!
//! Every ffmpeg and ffprobe child runs without a window and inside one process-wide
//! kill-on-close Job Object (see [`runner`]).

mod extract;
pub mod features;
mod fingerprint;
mod locate;
pub mod probe;
pub mod runner;
mod sprite;
#[cfg(feature = "testclips")]
pub mod testclips;

pub use extract::{GrayFrame, extract_gray, sampling_timeout};
#[doc(hidden)]
pub use extract::{Strategy, extract_gray_with};
pub use fingerprint::{MIN_SAMPLES, fingerprint_from_frames, samples_at, visual_fingerprint};
pub use locate::{FfmpegTools, locate};
pub use probe::probe;
pub use sprite::{SPRITE_MAX_H, SPRITE_MAX_W, sprite_frame_size, write_sprite};
