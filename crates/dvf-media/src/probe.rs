//! ffprobe: duration, video stream, rotation, audio (spec §6.3).
//!
//! The duration ladder: the video stream duration, then the stream `DURATION` tag (MKV,
//! `HH:MM:SS.nnnnnnnnn`), then the format duration, then a scan of the video packets (slow,
//! only when the first three fail).
//!
//! Rotation is the counter-clockwise angle of the display matrix, as ffprobe reports it, in
//! `(-180, 180]`. The legacy `rotate` tag is clockwise, so its value is negated. Width and
//! height are the display size: swapped for ±90.

use std::ffi::OsString;
use std::path::Path;
use std::time::Duration;

use dvf_model::{CancelToken, ErrorKind, MediaError, MediaInfo};
use serde_json::Value;

use crate::FfmpegTools;
use crate::runner;

/// The probe timeout (spec §6.10). The packet scan gets its own budget of the same size.
pub const PROBE_TIMEOUT: Duration = Duration::from_secs(30);

/// Probes `path`. No video stream gives `NoVideo`; no usable duration gives `NoDuration`;
/// a file that ffprobe cannot read gives `Unreadable`.
pub fn probe(t: &FfmpegTools, path: &Path, cancel: &CancelToken) -> Result<MediaInfo, MediaError> {
    let mut args = runner::os_args([
        "-v",
        "error",
        "-print_format",
        "json",
        "-show_format",
        "-show_streams",
    ]);
    args.push(OsString::from("-i"));
    args.push(path.as_os_str().to_owned());
    let out = runner::run_capture(&t.ffprobe, &args, PROBE_TIMEOUT, cancel).map_err(unreadable)?;
    let text = String::from_utf8_lossy(&out);
    let (mut info, duration) = parse_streams(&text, &container_of(path))?;
    info.duration = match duration {
        Some(d) => d,
        None => packet_scan(t, path, cancel)?,
    };
    Ok(info)
}

/// ffmpeg errors from a probe mean the file cannot be read; cancel and timeout stay as they are.
fn unreadable(e: MediaError) -> MediaError {
    match e.kind {
        ErrorKind::Other => MediaError::new(ErrorKind::Unreadable, e.message),
        _ => e,
    }
}

/// The slow fallback: the end of the last video packet.
fn packet_scan(t: &FfmpegTools, path: &Path, cancel: &CancelToken) -> Result<f64, MediaError> {
    let mut args = runner::os_args([
        "-v",
        "error",
        "-select_streams",
        // `V`: video streams that are not attached pictures (cover art).
        "V:0",
        "-show_entries",
        "packet=pts_time,duration_time",
        "-print_format",
        "json",
    ]);
    args.push(OsString::from("-i"));
    args.push(path.as_os_str().to_owned());
    let out = runner::run_capture(&t.ffprobe, &args, PROBE_TIMEOUT, cancel).map_err(unreadable)?;
    parse_packet_scan(&String::from_utf8_lossy(&out))
        .ok_or_else(|| MediaError::new(ErrorKind::NoDuration, "no usable duration"))
}

/// The lower-case file extension, or an empty string.
pub fn container_of(path: &Path) -> String {
    path.extension()
        .map(|e| e.to_string_lossy().to_lowercase())
        .unwrap_or_default()
}

/// Parses the `-show_format -show_streams` JSON. Duration ladder steps 1–3 only; `NoDuration`
/// when they all fail (the caller then runs the packet scan).
pub fn parse_probe_json(json: &str, container: &str) -> Result<MediaInfo, MediaError> {
    let (mut info, duration) = parse_streams(json, container)?;
    info.duration =
        duration.ok_or_else(|| MediaError::new(ErrorKind::NoDuration, "no usable duration"))?;
    Ok(info)
}

/// Parses the packet-scan JSON: the largest `pts_time + duration_time`, when it is > 0.
pub fn parse_packet_scan(json: &str) -> Option<f64> {
    let v: Value = serde_json::from_str(json).ok()?;
    let end = v
        .get("packets")?
        .as_array()?
        .iter()
        .filter_map(|p| {
            let pts = num(p.get("pts_time"))?;
            Some(pts + num(p.get("duration_time")).unwrap_or(0.0))
        })
        .fold(f64::NEG_INFINITY, f64::max);
    (end.is_finite() && end > 0.0).then_some(end)
}

/// The stream information, and the duration from ladder steps 1–3 (None when they all fail).
fn parse_streams(json: &str, container: &str) -> Result<(MediaInfo, Option<f64>), MediaError> {
    let v: Value = serde_json::from_str(json)
        .map_err(|e| MediaError::new(ErrorKind::Unreadable, format!("bad ffprobe JSON: {e}")))?;
    let empty = Vec::new();
    let streams = v.get("streams").and_then(Value::as_array).unwrap_or(&empty);
    let is_type = |s: &Value, t: &str| s.get("codec_type").and_then(Value::as_str) == Some(t);
    let attached_pic = |s: &Value| {
        s.get("disposition")
            .and_then(|d| d.get("attached_pic"))
            .and_then(Value::as_i64)
            == Some(1)
    };
    let video = streams
        .iter()
        .find(|s| is_type(s, "video") && !attached_pic(s))
        .ok_or_else(|| MediaError::new(ErrorKind::NoVideo, "no video stream"))?;
    let audio = streams.iter().find(|s| is_type(s, "audio"));
    let format = v.get("format");

    let coded_w = video.get("width").and_then(Value::as_u64).unwrap_or(0) as u32;
    let coded_h = video.get("height").and_then(Value::as_u64).unwrap_or(0) as u32;
    let rotation = rotation_of(video);
    let (width, height) = if rotation.abs() == 90 {
        (coded_h, coded_w)
    } else {
        (coded_w, coded_h)
    };

    let fps = [video.get("avg_frame_rate"), video.get("r_frame_rate")]
        .into_iter()
        .filter_map(|r| r.and_then(Value::as_str).and_then(parse_rate))
        .find(|r| *r > 0.0)
        .unwrap_or(0.0);
    let bit_rate = [
        format.and_then(|f| f.get("bit_rate")),
        video.get("bit_rate"),
    ]
    .into_iter()
    .filter_map(num)
    .find(|b| *b > 0.0)
    .unwrap_or(0.0) as u64;

    let positive = |d: Option<f64>| d.filter(|d| d.is_finite() && *d > 0.0);
    let duration = positive(num(video.get("duration")))
        .or_else(|| positive(duration_tag(video)))
        .or_else(|| positive(num(format.and_then(|f| f.get("duration")))));

    let info = MediaInfo {
        duration: 0.0,
        width,
        height,
        rotation,
        video_codec: str_of(video.get("codec_name")),
        fps,
        bit_rate,
        has_audio: audio.is_some(),
        audio_codec: audio.map(|a| str_of(a.get("codec_name"))),
        container: container.to_string(),
    };
    Ok((info, duration))
}

fn str_of(v: Option<&Value>) -> String {
    v.and_then(Value::as_str).unwrap_or("").to_string()
}

/// A number that ffprobe gives as a JSON string or a JSON number.
fn num(v: Option<&Value>) -> Option<f64> {
    match v? {
        Value::String(s) => s.trim().parse().ok(),
        Value::Number(n) => n.as_f64(),
        _ => None,
    }
}

/// "30000/1001" or "25".
fn parse_rate(s: &str) -> Option<f64> {
    match s.split_once('/') {
        Some((n, d)) => {
            let n: f64 = n.trim().parse().ok()?;
            let d: f64 = d.trim().parse().ok()?;
            (d != 0.0).then(|| n / d)
        }
        None => s.trim().parse().ok(),
    }
}

/// The stream `DURATION` tag (any case, also `DURATION-eng`), `HH:MM:SS.nnnnnnnnn`.
fn duration_tag(stream: &Value) -> Option<f64> {
    let tags = stream.get("tags")?.as_object()?;
    tags.iter()
        .find(|(k, _)| k.to_ascii_uppercase().starts_with("DURATION"))
        .and_then(|(_, v)| v.as_str())
        .and_then(parse_hms)
}

/// `HH:MM:SS.fff`, `MM:SS.fff` or `SS.fff` to seconds.
pub fn parse_hms(s: &str) -> Option<f64> {
    let mut total = 0.0;
    for part in s.trim().split(':') {
        let v: f64 = part.trim().parse().ok()?;
        if !v.is_finite() || v < 0.0 {
            return None;
        }
        total = total * 60.0 + v;
    }
    Some(total)
}

/// The display-matrix rotation (counter-clockwise), else the negated legacy `rotate` tag,
/// normalised to (-180, 180] and rounded to whole degrees.
fn rotation_of(stream: &Value) -> i32 {
    let from_side_data = stream
        .get("side_data_list")
        .and_then(Value::as_array)
        .and_then(|list| {
            list.iter()
                .filter(|sd| {
                    sd.get("side_data_type").and_then(Value::as_str) == Some("Display Matrix")
                        || sd.get("rotation").is_some()
                })
                .find_map(|sd| num(sd.get("rotation")))
        });
    let angle = from_side_data.or_else(|| {
        stream
            .get("tags")
            .and_then(|t| t.get("rotate"))
            .and_then(|r| num(Some(r)))
            .map(|r| -r)
    });
    match angle {
        Some(a) if a.is_finite() => {
            let mut r = a.round() as i64 % 360;
            if r <= -180 {
                r += 360;
            } else if r > 180 {
                r -= 360;
            }
            r as i32
        }
        _ => 0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MP4_ROTATED: &str = r#"{
      "streams": [
        { "index": 0, "codec_name": "h264", "codec_type": "video", "width": 1280, "height": 720,
          "avg_frame_rate": "30/1", "r_frame_rate": "30/1", "duration": "60.000000",
          "side_data_list": [ { "side_data_type": "Display Matrix",
              "displaymatrix": "\n00000000: 0 65536 0\n", "rotation": -90 } ] },
        { "index": 1, "codec_name": "aac", "codec_type": "audio", "duration": "60.010000" }
      ],
      "format": { "format_name": "mov,mp4,m4a,3gp,3g2,mj2", "duration": "60.010000",
                  "bit_rate": "1234567" }
    }"#;

    const MKV_TAG_ONLY: &str = r#"{
      "streams": [
        { "index": 0, "codec_name": "hevc", "codec_type": "video", "width": 1920, "height": 1080,
          "avg_frame_rate": "30000/1001",
          "tags": { "DURATION": "00:20:00.033000000" } }
      ],
      "format": { "format_name": "matroska,webm" }
    }"#;

    const NO_VIDEO: &str = r#"{
      "streams": [ { "index": 0, "codec_name": "mp3", "codec_type": "audio" },
                   { "index": 1, "codec_name": "mjpeg", "codec_type": "video", "width": 300,
                     "height": 300, "disposition": { "attached_pic": 1 } } ],
      "format": { "duration": "200.0" }
    }"#;

    const LEGACY_ROTATE_FORMAT_DURATION: &str = r#"{
      "streams": [ { "codec_name": "mpeg4", "codec_type": "video", "width": 640, "height": 480,
                     "avg_frame_rate": "0/0", "r_frame_rate": "25/1",
                     "tags": { "rotate": "90" } } ],
      "format": { "duration": "12.5", "bit_rate": "N/A" }
    }"#;

    const NO_DURATION: &str = r#"{
      "streams": [ { "codec_name": "h264", "codec_type": "video", "width": 320, "height": 240,
                     "duration": "N/A" } ],
      "format": { "duration": "0.000000" }
    }"#;

    #[test]
    fn probe_json_parsing() {
        let m = parse_probe_json(MP4_ROTATED, "mp4").unwrap();
        assert_eq!(m.duration, 60.0);
        assert_eq!((m.width, m.height, m.rotation), (720, 1280, -90));
        assert_eq!(m.video_codec, "h264");
        assert_eq!(m.fps, 30.0);
        assert_eq!(m.bit_rate, 1_234_567);
        assert!(m.has_audio);
        assert_eq!(m.audio_codec.as_deref(), Some("aac"));
        assert_eq!(m.container, "mp4");

        let m = parse_probe_json(MKV_TAG_ONLY, "mkv").unwrap();
        assert!((m.duration - 1200.033).abs() < 1e-9);
        assert_eq!((m.width, m.height, m.rotation), (1920, 1080, 0));
        assert!((m.fps - 29.97).abs() < 0.01);
        assert!(!m.has_audio);
        assert_eq!(m.audio_codec, None);
        assert_eq!(m.bit_rate, 0);

        let e = parse_probe_json(NO_VIDEO, "mp3").unwrap_err();
        assert_eq!(e.kind, ErrorKind::NoVideo);

        let m = parse_probe_json(LEGACY_ROTATE_FORMAT_DURATION, "avi").unwrap();
        assert_eq!(m.duration, 12.5);
        assert_eq!((m.width, m.height, m.rotation), (480, 640, -90));
        assert_eq!(m.fps, 25.0);

        let e = parse_probe_json(NO_DURATION, "mp4").unwrap_err();
        assert_eq!(e.kind, ErrorKind::NoDuration);

        let e = parse_probe_json("not json", "mkv").unwrap_err();
        assert_eq!(e.kind, ErrorKind::Unreadable);
    }

    #[test]
    fn packet_scan_and_hms_parsing() {
        let json = r#"{ "packets": [
            { "pts_time": "0.000000", "duration_time": "0.033333" },
            { "pts_time": "0.100000", "duration_time": "0.033333" },
            { "pts_time": "0.066667", "duration_time": "0.033333" },
            { "pts_time": "N/A" } ] }"#;
        assert!((parse_packet_scan(json).unwrap() - 0.133333).abs() < 1e-9);
        assert_eq!(parse_packet_scan(r#"{ "packets": [] }"#), None);
        assert_eq!(parse_hms("01:02:03.5"), Some(3723.5));
        assert_eq!(parse_hms("bad"), None);
        assert_eq!(container_of(Path::new(r"C:\a b\Clip.MKV")), "mkv");
    }
}
