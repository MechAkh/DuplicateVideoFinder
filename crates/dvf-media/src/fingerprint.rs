//! The visual fingerprint (spec §6.4).

use std::path::Path;

use dvf_model::{
    CancelToken, CropBox, ErrorKind, MediaError, MediaInfo, SAMPLE_COUNT, Sample, VisualFp,
    sample_times,
};

use crate::extract::extract_gray;
use crate::features::{crop_box, sample_from};
use crate::{FfmpegTools, GrayFrame};

/// A fingerprint needs at least this many decodable samples.
pub const MIN_SAMPLES: usize = 4;

fn t_ms(t: f64) -> u32 {
    (t.max(0.0) * 1000.0).round().min(u32::MAX as f64) as u32
}

/// Builds the fingerprint from frames that are already extracted (one per sample time).
/// A missing frame stays None at its own index; it never shifts the later samples.
pub fn fingerprint_from_frames(
    frames: &[Option<GrayFrame>],
    times: &[f64],
) -> Result<VisualFp, MediaError> {
    let decodable: Vec<&GrayFrame> = frames.iter().flatten().collect();
    if decodable.len() < MIN_SAMPLES {
        return Err(MediaError::new(
            ErrorKind::TooFewFrames,
            format!(
                "only {} of {} samples could be decoded",
                decodable.len(),
                frames.len()
            ),
        ));
    }
    let crop = crop_box(&decodable);
    let samples = frames
        .iter()
        .zip(times)
        .map(|(f, &t)| f.as_ref().map(|f| sample_from(f, crop, t_ms(t))))
        .collect();
    Ok(VisualFp { samples, crop })
}

/// Samples the file at `sample_times(media.duration)`. Fewer than 4 decodable samples gives
/// `TooFewFrames`. The timeout is 20 s + 3 s per sample, scaled with the frame size.
pub fn visual_fingerprint(
    t: &FfmpegTools,
    path: &Path,
    media: &MediaInfo,
    cancel: &CancelToken,
) -> Result<VisualFp, MediaError> {
    let times = sample_times(media.duration);
    let frames = extract_gray(t, path, &times, pixels(media), cancel)?;
    debug_assert_eq!(frames.len(), SAMPLE_COUNT);
    fingerprint_from_frames(&frames, &times)
}

/// The display pixel count of a file, for the sampling timeout.
pub(crate) fn pixels(media: &MediaInfo) -> u64 {
    media.width as u64 * media.height as u64
}

/// The same work at the given times, with the given crop.
pub fn samples_at(
    t: &FfmpegTools,
    path: &Path,
    media: &MediaInfo,
    times: &[f64],
    crop: CropBox,
    cancel: &CancelToken,
) -> Result<Vec<Option<Sample>>, MediaError> {
    let frames = extract_gray(t, path, times, pixels(media), cancel)?;
    Ok(frames
        .iter()
        .zip(times)
        .map(|(f, &tm)| f.as_ref().map(|f| sample_from(f, crop, t_ms(tm))))
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use dvf_model::ANALYSIS_SIZE;

    fn frame(seed: u32) -> GrayFrame {
        let n = ANALYSIS_SIZE;
        let data = (0..n * n)
            .map(|i| ((i.wrapping_mul(2_654_435_761) ^ seed) >> 7) as u8)
            .collect();
        GrayFrame { w: n, h: n, data }
    }

    #[test]
    fn missing_samples_keep_their_index() {
        let times = sample_times(100.0);
        let mut frames: Vec<Option<GrayFrame>> =
            (0..SAMPLE_COUNT as u32).map(|i| Some(frame(i))).collect();
        let full = fingerprint_from_frames(&frames, &times).unwrap();
        frames[2] = None;
        frames[9] = None;
        let fp = fingerprint_from_frames(&frames, &times).unwrap();
        assert_eq!(fp.samples.len(), SAMPLE_COUNT);
        assert!(fp.samples[2].is_none() && fp.samples[9].is_none());
        for i in [0, 1, 3, 8, 10, 15] {
            assert_eq!(fp.samples[i], full.samples[i], "sample {i} moved");
        }
        assert_eq!(fp.samples[3].unwrap().t_ms, t_ms(times[3]));
    }

    #[test]
    fn too_few_frames_is_an_error() {
        let times = sample_times(10.0);
        let mut frames: Vec<Option<GrayFrame>> = vec![None; SAMPLE_COUNT];
        for f in frames.iter_mut().take(3) {
            *f = Some(frame(1));
        }
        let e = fingerprint_from_frames(&frames, &times).unwrap_err();
        assert_eq!(e.kind, ErrorKind::TooFewFrames);
        frames[10] = Some(frame(2));
        assert!(fingerprint_from_frames(&frames, &times).is_ok());
    }
}
