//! The audio fingerprint, the inverted index, alignment and the visual check (spec §6.6).
//!
//! Finds cut copies: a video that is a trimmed or truncated part of a longer one. The
//! soundtrack gives the candidate pairs and their offset; a visual check at that offset
//! confirms each one. dvf-core uses this crate only through [`dvf_model::CutFinder`].

pub mod align;
pub mod audio;
pub mod index;
pub mod verify;

use std::collections::HashMap;
use std::path::Path;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

use dvf_logic::duration_tolerance;
use dvf_media::FfmpegTools;
use dvf_model::{AudioFp, CancelToken, CutFinder, Edge, MediaError, MediaInfo, VideoRecord};

pub use align::{Alignment, accept, align};
pub use index::{Candidate, candidates, candidates_brute};

/// Only the first 30 min of each file are decoded for the audio fingerprint.
pub const CUT_AUDIO_CAP_SECS: u32 = 1800;
/// A key with more postings than this is a stop word (silence, a tone) and is skipped.
pub const POSTING_CAP: usize = 64;
/// The fewest votes in a pair's best offset bin that make it a candidate (docs/probes-cut.md).
pub const VOTE_MIN: u32 = 12;
/// The sliding window of the bit-error rate, in items.
pub const BER_WINDOW: usize = 32;
/// A window matches when its bit-error rate is at most this.
pub const BER_MAX: f64 = 0.35;
/// The shortest matched span that is accepted, in seconds.
pub const CUT_MIN_SPAN_SECS: f64 = 15.0;
/// The matched span must cover this share of the overlap that could be checked.
pub const CUT_MIN_COVERAGE: f64 = 0.85;
/// The number of frames compared in the visual check.
pub const VERIFY_POINTS: usize = 8;
/// The share of the span skipped at each end by the visual check.
pub const VERIFY_MARGIN: f64 = 0.05;
/// An edge needs at least this visual similarity.
pub const EDGE_MIN_SIMILARITY: f32 = 50.0;

/// The cut-copy finder of the app: Chromaprint audio, an inverted index and a visual check.
#[derive(Clone, Debug)]
pub struct AudioCutFinder {
    pub tools: FfmpegTools,
}

/// The number of visual checks that run at the same time: max(2, cores / 2).
fn verify_workers() -> usize {
    let cores = std::thread::available_parallelism().map_or(2, |n| n.get());
    (cores / 2).max(2)
}

/// True when the pair is a whole copy (durations within the tolerance and an offset near 0),
/// which the whole-copy comparison already handles.
pub fn is_whole_copy(dur_a: f64, dur_b: f64, offset_secs: f64) -> bool {
    let tol = duration_tolerance(dur_a, dur_b);
    (dur_a - dur_b).abs() <= tol && offset_secs.abs() <= tol
}

impl CutFinder for AudioCutFinder {
    fn audio_fingerprint(
        &self,
        path: &Path,
        media: &MediaInfo,
        cancel: &CancelToken,
    ) -> Result<Option<AudioFp>, MediaError> {
        audio::audio_fingerprint(&self.tools, path, media, cancel)
    }

    fn find_edges(
        &self,
        videos: &[VideoRecord],
        cancel: &CancelToken,
        progress: &(dyn Fn(u64, u64) + Sync),
    ) -> Vec<Edge> {
        let by_id: HashMap<u32, &VideoRecord> = videos.iter().map(|v| (v.id, v)).collect();
        let fps: Vec<(u32, &AudioFp)> = videos
            .iter()
            .filter_map(|v| v.audio.as_ref().map(|a| (v.id, a)))
            .collect();
        let cands = index::candidates(&fps);
        let total = cands.len() as u64;
        let done = AtomicU64::new(0);
        progress(0, total);
        let tick = || {
            let d = done.fetch_add(1, Ordering::SeqCst) + 1;
            progress(d, total);
        };

        // The alignment is cheap: run it here, and keep the pairs that need a visual check.
        let mut jobs: Vec<(&VideoRecord, &VideoRecord, Alignment)> = Vec::new();
        for c in &cands {
            if cancel.is_cancelled() {
                return Vec::new();
            }
            let (Some(&va), Some(&vb)) = (by_id.get(&c.a), by_id.get(&c.b)) else {
                tick();
                continue;
            };
            let (Some(fa), Some(fb)) = (va.audio.as_ref(), vb.audio.as_ref()) else {
                tick();
                continue;
            };
            match align::align(fa, fb, va.media.duration, vb.media.duration, c) {
                Some(al)
                    if !is_whole_copy(
                        va.media.duration,
                        vb.media.duration,
                        al.info.offset_secs,
                    ) =>
                {
                    let (short, long) = if al.info.shorter == va.id {
                        (va, vb)
                    } else {
                        (vb, va)
                    };
                    jobs.push((short, long, al));
                }
                _ => tick(),
            }
        }

        let next = AtomicUsize::new(0);
        let edges = Mutex::new(Vec::new());
        let workers = verify_workers().min(jobs.len());
        std::thread::scope(|s| {
            for _ in 0..workers {
                s.spawn(|| {
                    loop {
                        if cancel.is_cancelled() {
                            break;
                        }
                        let i = next.fetch_add(1, Ordering::SeqCst);
                        let Some((short, long, al)) = jobs.get(i) else {
                            break;
                        };
                        let edge = verify::verify(&self.tools, short, long, al, cancel);
                        if cancel.is_cancelled() {
                            break;
                        }
                        if let Some(e) = edge {
                            edges.lock().unwrap_or_else(|p| p.into_inner()).push(e);
                        }
                        tick();
                    }
                });
            }
        });
        let mut edges = edges.into_inner().unwrap_or_else(|p| p.into_inner());
        edges.sort_by_key(|e| (e.a, e.b));
        edges
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn whole_copy_rule() {
        assert!(is_whole_copy(90.0, 90.5, 0.2));
        assert!(is_whole_copy(90.0, 90.0, -1.8));
        assert!(!is_whole_copy(90.0, 90.0, 12.0));
        assert!(!is_whole_copy(90.0, 50.0, 0.0));
    }

    #[test]
    fn at_least_two_workers() {
        assert!(verify_workers() >= 2);
    }
}
