//! The visual check of an aligned pair (spec §6.6 step 4): frames of the shorter file at t and
//! of the longer file at t + offset, compared with the whole-copy similarity.

use dvf_logic::similarity_of;
use dvf_media::{FfmpegTools, samples_at};
use dvf_model::{CancelToken, Edge, Relation, VideoRecord};

use crate::align::Alignment;
use crate::{EDGE_MIN_SIMILARITY, VERIFY_MARGIN, VERIFY_POINTS};

/// The check times in the shorter file: [`VERIFY_POINTS`] times spread over the span, with a
/// [`VERIFY_MARGIN`] share skipped at each end.
pub fn verify_times(span_start: f64, span_len: f64) -> Vec<f64> {
    let last = (VERIFY_POINTS - 1) as f64;
    (0..VERIFY_POINTS)
        .map(|i| {
            span_start + span_len * (VERIFY_MARGIN + (1.0 - 2.0 * VERIFY_MARGIN) * i as f64 / last)
        })
        .collect()
}

/// Keeps a time inside a file of the given duration.
fn clamp(t: f64, duration: f64) -> f64 {
    if duration > 0.1 {
        t.clamp(0.0, duration - 0.05)
    } else {
        t.max(0.0)
    }
}

/// The edge of the pair, or None when the frames do not decode, give no verdict, or the
/// similarity is below 50.
pub fn verify(
    t: &FfmpegTools,
    short: &VideoRecord,
    long: &VideoRecord,
    al: &Alignment,
    cancel: &CancelToken,
) -> Option<Edge> {
    let times = verify_times(al.span_start_secs, al.info.overlap_secs);
    let ts: Vec<f64> = times
        .iter()
        .map(|&x| clamp(x, short.media.duration))
        .collect();
    let tl: Vec<f64> = times
        .iter()
        .map(|&x| clamp(x + al.info.offset_secs, long.media.duration))
        .collect();
    let ss = samples_at(
        t,
        &short.file.path,
        &short.media,
        &ts,
        short.visual.crop,
        cancel,
    )
    .ok()?;
    let sl = samples_at(
        t,
        &long.file.path,
        &long.media,
        &tl,
        long.visual.crop,
        cancel,
    )
    .ok()?;
    let similarity = similarity_of(&ss, &sl)?;
    (similarity >= EDGE_MIN_SIMILARITY).then(|| Edge {
        a: short.id.min(long.id),
        b: short.id.max(long.id),
        relation: Relation::Cut,
        similarity,
        cut: Some(al.info.clone()),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn times_spread_over_the_span_with_margins() {
        let t = verify_times(10.0, 100.0);
        assert_eq!(t.len(), VERIFY_POINTS);
        assert!((t[0] - 15.0).abs() < 1e-9);
        assert!((t[VERIFY_POINTS - 1] - 105.0).abs() < 1e-9);
        assert!(t.windows(2).all(|w| w[0] < w[1]));
    }

    #[test]
    fn clamp_keeps_times_inside() {
        assert_eq!(clamp(-1.0, 10.0), 0.0);
        assert_eq!(clamp(12.0, 10.0), 9.95);
        assert_eq!(clamp(5.0, 10.0), 5.0);
    }
}
