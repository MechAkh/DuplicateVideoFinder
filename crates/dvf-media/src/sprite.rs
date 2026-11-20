//! The thumbnail sprite: `SAMPLE_COUNT` frames in one row, in timeline order, one JPEG.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::time::Duration;

use dvf_model::{CancelToken, ErrorKind, MediaError, MediaInfo, SAMPLE_COUNT, sample_times};
use serde_json::Value;

use crate::FfmpegTools;
use crate::extract::{Strategy, extract_raw};
use crate::runner;

/// The largest sprite frame.
pub const SPRITE_MAX_W: u32 = 320;
pub const SPRITE_MAX_H: u32 = 180;
/// The grey level of a frame that could not be decoded.
const MISSING_LEVEL: u8 = 0x20;
const ENCODE_TIMEOUT: Duration = Duration::from_secs(30);

/// The frame size for a display size: fitted into 320×180 at the same aspect, even, ≥ 2.
pub fn sprite_frame_size(display_w: f64, display_h: f64) -> (u32, u32) {
    if !(display_w > 0.0 && display_h > 0.0) {
        return (SPRITE_MAX_W, SPRITE_MAX_H);
    }
    let s = (SPRITE_MAX_W as f64 / display_w).min(SPRITE_MAX_H as f64 / display_h);
    let even = |v: f64, max: u32| (((v / 2.0).round() as u32) * 2).clamp(2, max);
    (
        even(display_w * s, SPRITE_MAX_W),
        even(display_h * s, SPRITE_MAX_H),
    )
}

/// The sample aspect ratio of the first video stream that is not cover art (1.0 when unknown).
fn sample_aspect(t: &FfmpegTools, path: &Path, cancel: &CancelToken) -> Result<f64, MediaError> {
    let mut args = runner::os_args([
        "-v",
        "error",
        "-select_streams",
        "V:0",
        "-show_entries",
        "stream=sample_aspect_ratio",
        "-print_format",
        "json",
        "-i",
    ]);
    args.push(path.as_os_str().to_owned());
    let out = runner::run_capture(&t.ffprobe, &args, crate::probe::PROBE_TIMEOUT, cancel)?;
    let v: Value = serde_json::from_slice(&out).unwrap_or(Value::Null);
    let sar = v
        .get("streams")
        .and_then(|s| s.get(0))
        .and_then(|s| s.get("sample_aspect_ratio"))
        .and_then(Value::as_str)
        .and_then(|s| s.split_once(':'))
        .and_then(|(n, d)| Some((n.parse::<f64>().ok()?, d.parse::<f64>().ok()?)))
        .filter(|(n, d)| *n > 0.0 && *d > 0.0)
        .map(|(n, d)| n / d)
        .unwrap_or(1.0);
    Ok(sar)
}

fn with_suffix(p: &Path, suffix: &str) -> PathBuf {
    let mut s = p.as_os_str().to_owned();
    s.push(suffix);
    PathBuf::from(s)
}

/// Writes the sprite of `path` to `out` (JPEG): `SAMPLE_COUNT` frames at `sample_times`, side by
/// side, each ≤ 320×180 at the display aspect (rotation applied), even sizes. It writes
/// `<out>.tmp` first and renames it over `out`.
pub fn write_sprite(
    t: &FfmpegTools,
    path: &Path,
    media: &MediaInfo,
    out: &Path,
    cancel: &CancelToken,
) -> Result<(), MediaError> {
    let sar = sample_aspect(t, path, cancel)?;
    // MediaInfo holds the display size after rotation; the SAR applies to the coded width.
    let (dw, dh) = if media.rotation.abs() == 90 {
        (media.width as f64, media.height as f64 * sar)
    } else {
        (media.width as f64 * sar, media.height as f64)
    };
    let (fw, fh) = sprite_frame_size(dw, dh);
    let frame_bytes = (fw * fh * 3) as usize;
    let vf = format!("scale={fw}:{fh}:flags=bicubic,setsar=1,format=rgb24");
    let times = sample_times(media.duration);
    let frames = extract_raw(
        t,
        path,
        &times,
        &vf,
        "rgb24",
        frame_bytes,
        crate::fingerprint::pixels(media),
        &Strategy::default(),
        cancel,
    )?;
    if frames.iter().all(Option::is_none) {
        return Err(MediaError::new(
            ErrorKind::TooFewFrames,
            "no frame could be decoded for the sprite",
        ));
    }

    let row = fw as usize * 3;
    let total_w = fw as usize * SAMPLE_COUNT;
    let mut sheet = vec![MISSING_LEVEL; total_w * 3 * fh as usize];
    for (i, f) in frames.iter().enumerate() {
        if let Some(f) = f {
            for y in 0..fh as usize {
                let dst = y * total_w * 3 + i * row;
                sheet[dst..dst + row].copy_from_slice(&f[y * row..(y + 1) * row]);
            }
        }
    }

    let raw = with_suffix(out, ".raw.tmp");
    let tmp = with_suffix(out, ".tmp");
    let io = |e: std::io::Error| MediaError::new(ErrorKind::Io, format!("{}: {e}", out.display()));
    let result = (|| {
        std::fs::write(&raw, &sheet).map_err(io)?;
        let mut args = runner::os_args([
            "-hide_banner",
            "-nostdin",
            "-v",
            "error",
            "-y",
            "-f",
            "rawvideo",
            "-pix_fmt",
            "rgb24",
            "-video_size",
        ]);
        args.push(OsString::from(format!("{total_w}x{fh}")));
        args.push("-i".into());
        args.push(raw.as_os_str().to_owned());
        args.extend(runner::os_args([
            "-frames:v",
            "1",
            "-q:v",
            "3",
            "-f",
            "mjpeg",
        ]));
        args.push(tmp.as_os_str().to_owned());
        runner::run_capture(&t.ffmpeg, &args, ENCODE_TIMEOUT, cancel)?;
        std::fs::rename(&tmp, out).map_err(io)
    })();
    let _ = std::fs::remove_file(&raw);
    if result.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sprite_frame_sizes_keep_aspect_and_are_even() {
        assert_eq!(sprite_frame_size(1920.0, 1080.0), (320, 180));
        assert_eq!(sprite_frame_size(1280.0, 960.0), (240, 180));
        assert_eq!(sprite_frame_size(720.0, 1280.0), (102, 180));
        assert_eq!(sprite_frame_size(4000.0, 100.0), (320, 8));
        let (w, h) = sprite_frame_size(853.0, 480.0);
        assert!(w % 2 == 0 && h % 2 == 0 && w <= 320 && h <= 180);
    }
}
