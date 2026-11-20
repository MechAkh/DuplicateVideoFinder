//! The shared model: constants, data types, the cancel token and the cut-finder trait.

use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

use serde::{Deserialize, Serialize};

/// The version of the visual fingerprint format. A cache entry with another version is stale.
pub const FP_VERSION: u32 = 1;
/// The number of frames sampled from each video.
pub const SAMPLE_COUNT: usize = 16;
/// The share of the duration skipped at the start and at the end.
pub const SAMPLE_MARGIN: f64 = 0.08;
/// The side of the square analysis frame, in pixels.
pub const ANALYSIS_SIZE: u32 = 128;

/// The sample times in seconds: element i = duration * (m + (1 - 2m) * i / (K - 1)).
pub fn sample_times(duration: f64) -> [f64; SAMPLE_COUNT] {
    let m = SAMPLE_MARGIN;
    let last = (SAMPLE_COUNT - 1) as f64;
    std::array::from_fn(|i| duration * (m + (1.0 - 2.0 * m) * i as f64 / last))
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct MediaInfo {
    pub duration: f64,
    pub width: u32,
    pub height: u32,
    pub rotation: i32,
    pub video_codec: String,
    pub fps: f64,
    pub bit_rate: u64,
    pub has_audio: bool,
    pub audio_codec: Option<String>,
    pub container: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Sample {
    pub t_ms: u32,
    pub dhash: u64,
    pub phash: u64,
    pub flat: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct CropBox {
    pub x: u16,
    pub y: u16,
    pub w: u16,
    pub h: u16,
}

impl CropBox {
    /// The whole analysis frame.
    pub const FULL: CropBox = CropBox {
        x: 0,
        y: 0,
        w: ANALYSIS_SIZE as u16,
        h: ANALYSIS_SIZE as u16,
    };
}

/// `samples.len() == SAMPLE_COUNT`; `None` marks a sample that could not be decoded.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct VisualFp {
    pub samples: Vec<Option<Sample>>,
    pub crop: CropBox,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AudioFp {
    pub items: Vec<u32>,
    pub item_secs: f64,
    pub span_secs: f64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct FileEntry {
    pub path: PathBuf,
    pub size: u64,
    pub mtime_ns: i64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct VideoRecord {
    pub id: u32,
    pub file: FileEntry,
    pub media: MediaInfo,
    pub visual: VisualFp,
    pub content_hash: Option<[u8; 32]>,
    pub audio: Option<AudioFp>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Relation {
    Exact,
    Similar,
    Cut,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CutInfo {
    pub shorter: u32,
    pub offset_secs: f64,
    pub overlap_secs: f64,
    pub coverage: f64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Edge {
    pub a: u32,
    pub b: u32,
    pub relation: Relation,
    pub similarity: f32,
    pub cut: Option<CutInfo>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MemberRelation {
    Reference,
    Exact,
    Similar,
    Cut,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Member {
    pub video: u32,
    pub relation: MemberRelation,
    pub similarity: f32,
    pub cut: Option<CutInfo>,
}

/// `members[0]` is the reference.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Group {
    pub reference: u32,
    pub members: Vec<Member>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorKind {
    Unreadable,
    NoVideo,
    NoDuration,
    TooFewFrames,
    Timeout,
    Io,
    Cancelled,
    Other,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct MediaError {
    pub kind: ErrorKind,
    pub message: String,
}

impl MediaError {
    pub fn new(kind: ErrorKind, message: impl Into<String>) -> Self {
        MediaError {
            kind,
            message: message.into(),
        }
    }
}

impl fmt::Display for MediaError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:?}: {}", self.kind, self.message)
    }
}

impl std::error::Error for MediaError {}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ScanError {
    pub path: PathBuf,
    pub kind: ErrorKind,
    pub message: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Phase {
    Discovering,
    Hashing,
    Fingerprinting,
    Audio,
    Comparing,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Progress {
    pub phase: Phase,
    pub done: u64,
    pub total: u64,
    pub bytes_done: u64,
    pub current: Option<PathBuf>,
    pub files_per_sec: f64,
    pub mb_per_sec: f64,
    pub eta_secs: Option<f64>,
    pub errors: u32,
    /// Online-only (cloud placeholder) files skipped so far; never read, not errors.
    pub skipped: u32,
}

type Callback = Box<dyn FnOnce() + Send>;

#[derive(Default)]
struct CancelState {
    next_id: u64,
    callbacks: Vec<(u64, Callback)>,
}

#[derive(Default)]
struct CancelInner {
    cancelled: AtomicBool,
    state: Mutex<CancelState>,
}

impl CancelInner {
    /// A panicking callback never runs under the lock, but recover from poison anyway.
    fn lock(&self) -> MutexGuard<'_, CancelState> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }
}

/// A shared cancel flag with callbacks. Clones share the same state.
#[derive(Clone, Default)]
pub struct CancelToken(Arc<CancelInner>);

impl CancelToken {
    pub fn new() -> Self {
        Self::default()
    }

    /// Sets the flag and runs each registered callback once, on this thread.
    /// Later calls do nothing.
    pub fn cancel(&self) {
        let callbacks = {
            let mut state = self.0.lock();
            self.0.cancelled.store(true, Ordering::SeqCst);
            std::mem::take(&mut state.callbacks)
        };
        for (_, f) in callbacks {
            f();
        }
    }

    pub fn is_cancelled(&self) -> bool {
        self.0.cancelled.load(Ordering::SeqCst)
    }

    /// Runs f when cancel() is called. When the token is already cancelled, it runs f at once.
    /// Dropping the returned guard unregisters f.
    pub fn on_cancel(&self, f: Box<dyn FnOnce() + Send>) -> CancelGuard {
        let mut state = self.0.lock();
        // The flag is set under the lock, so a callback pushed here is always seen by cancel().
        if self.0.cancelled.load(Ordering::SeqCst) {
            drop(state);
            f();
            return CancelGuard { slot: None };
        }
        let id = state.next_id;
        state.next_id += 1;
        state.callbacks.push((id, f));
        CancelGuard {
            slot: Some((Arc::clone(&self.0), id)),
        }
    }
}

impl fmt::Debug for CancelToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CancelToken")
            .field("cancelled", &self.is_cancelled())
            .finish()
    }
}

/// Unregisters its callback on drop, if the callback has not run yet.
#[must_use = "dropping the guard unregisters the callback"]
pub struct CancelGuard {
    slot: Option<(Arc<CancelInner>, u64)>,
}

impl Drop for CancelGuard {
    fn drop(&mut self) {
        if let Some((inner, id)) = self.slot.take() {
            // Take the callback out under the lock and drop it after the lock is released.
            let removed = {
                let mut state = inner.lock();
                state
                    .callbacks
                    .iter()
                    .position(|(i, _)| *i == id)
                    .map(|pos| state.callbacks.swap_remove(pos))
            };
            drop(removed);
        }
    }
}

impl fmt::Debug for CancelGuard {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CancelGuard")
            .field("registered", &self.slot.is_some())
            .finish()
    }
}

pub trait CutFinder: Send + Sync {
    /// Ok(None) when the file has no audio stream.
    fn audio_fingerprint(
        &self,
        path: &Path,
        media: &MediaInfo,
        cancel: &CancelToken,
    ) -> Result<Option<AudioFp>, MediaError>;
    /// Every cut-copy edge with a visual similarity >= 50.0.
    /// `videos[i].audio` is Some for the videos that have audio.
    fn find_edges(
        &self,
        videos: &[VideoRecord],
        cancel: &CancelToken,
        progress: &(dyn Fn(u64, u64) + Sync),
    ) -> Vec<Edge>;
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Barrier;
    use std::sync::atomic::AtomicUsize;

    fn counter() -> (Arc<AtomicUsize>, Box<dyn FnOnce() + Send>) {
        let n = Arc::new(AtomicUsize::new(0));
        let c = Arc::clone(&n);
        (
            n,
            Box::new(move || {
                c.fetch_add(1, Ordering::SeqCst);
            }),
        )
    }

    #[test]
    fn sample_times_spans_margins() {
        let t = sample_times(100.0);
        assert_eq!(t[0], 8.0);
        assert_eq!(t[SAMPLE_COUNT - 1], 92.0);
        assert!(t.windows(2).all(|w| w[0] < w[1]));
    }

    #[test]
    fn cancel_runs_registered_callbacks_once() {
        let token = CancelToken::new();
        let (before, f) = counter();
        let _guard = token.on_cancel(f);
        let (dropped, g) = counter();
        drop(token.on_cancel(g));
        assert!(!token.is_cancelled());
        assert_eq!(before.load(Ordering::SeqCst), 0);

        token.cancel();
        token.cancel();
        assert!(token.is_cancelled());
        assert_eq!(before.load(Ordering::SeqCst), 1);
        assert_eq!(dropped.load(Ordering::SeqCst), 0);

        let (after, h) = counter();
        let _late = token.on_cancel(h);
        assert_eq!(after.load(Ordering::SeqCst), 1);

        // A callback may use the token itself without a deadlock.
        let reentrant = CancelToken::new();
        let inner = reentrant.clone();
        let (nested, k) = counter();
        let _g = reentrant.on_cancel(Box::new(move || {
            assert!(inner.is_cancelled());
            let _ = inner.on_cancel(k);
        }));
        reentrant.cancel();
        assert_eq!(nested.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn cancel_is_idempotent_and_thread_safe() {
        for _ in 0..100 {
            let token = CancelToken::new();
            let (count, f) = counter();
            let _guard = token.on_cancel(f);
            let barrier = Arc::new(Barrier::new(2));
            let handles: Vec<_> = (0..2)
                .map(|_| {
                    let t = token.clone();
                    let b = Arc::clone(&barrier);
                    std::thread::spawn(move || {
                        b.wait();
                        t.cancel();
                    })
                })
                .collect();
            for h in handles {
                h.join().unwrap();
            }
            assert!(token.is_cancelled());
            assert_eq!(count.load(Ordering::SeqCst), 1);
        }
    }

    #[test]
    fn cut_finder_is_object_safe() {
        fn _takes(_: Arc<dyn CutFinder>) {}
    }

    #[test]
    fn model_types_roundtrip_json() {
        let mut samples = vec![None; SAMPLE_COUNT];
        samples[3] = Some(Sample {
            t_ms: 12_345,
            dhash: u64::MAX,
            phash: 0x0123_4567_89ab_cdef,
            flat: true,
        });
        let record = VideoRecord {
            id: 7,
            file: FileEntry {
                path: PathBuf::from(r"C:\Videos\a b [1] & ünï.mp4"),
                size: 1 << 40,
                mtime_ns: -1_234_567_890_123,
            },
            media: MediaInfo {
                duration: 61.25,
                width: 1920,
                height: 1080,
                rotation: -90,
                video_codec: "h264".into(),
                fps: 29.97,
                bit_rate: 8_000_000,
                has_audio: true,
                audio_codec: Some("aac".into()),
                container: "mov,mp4,m4a,3gp,3g2,mj2".into(),
            },
            visual: VisualFp {
                samples,
                crop: CropBox::FULL,
            },
            content_hash: Some([0xab; 32]),
            audio: Some(AudioFp {
                items: vec![1, 2, u32::MAX],
                item_secs: 0.128,
                span_secs: 60.0,
            }),
        };
        let json = serde_json::to_string(&record).unwrap();
        assert_eq!(serde_json::from_str::<VideoRecord>(&json).unwrap(), record);

        let cut = CutInfo {
            shorter: 9,
            offset_secs: 12.5,
            overlap_secs: 40.0,
            coverage: 0.95,
        };
        let group = Group {
            reference: 7,
            members: vec![
                Member {
                    video: 7,
                    relation: MemberRelation::Reference,
                    similarity: 100.0,
                    cut: None,
                },
                Member {
                    video: 9,
                    relation: MemberRelation::Cut,
                    similarity: 91.5,
                    cut: Some(cut),
                },
            ],
        };
        let json = serde_json::to_string(&group).unwrap();
        assert!(json.contains("\"reference\"") && json.contains("\"cut\""));
        assert_eq!(serde_json::from_str::<Group>(&json).unwrap(), group);
        assert_eq!(
            serde_json::to_string(&ErrorKind::TooFewFrames).unwrap(),
            "\"too_few_frames\""
        );
        assert_eq!(
            MediaError::new(ErrorKind::NoVideo, "x").to_string(),
            "NoVideo: x"
        );
    }
}
