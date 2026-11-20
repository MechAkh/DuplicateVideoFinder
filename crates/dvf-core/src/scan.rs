//! The scan pipeline: discover, hash, fingerprint, audio (optional), compare.

use std::collections::{HashMap, VecDeque};
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use dvf_media::FfmpegTools;
use dvf_model::{
    AudioFp, CancelToken, CutFinder, Edge, ErrorKind, FileEntry, MediaError, MediaInfo, Phase,
    Progress, Relation, SAMPLE_COUNT, ScanError, VideoRecord, VisualFp,
};

use crate::cache::{self, Cache, Key, Row};
use crate::discover::discover;
use crate::exact::{self, Hash32};
use crate::session::Session;
use crate::volume::{self, VolumeClass};

#[derive(Clone, Debug, Default)]
pub struct ScanOptions {
    pub folders: Vec<PathBuf>,
    pub recursive: bool,
    pub use_cache: bool,
    pub find_cut_copies: bool,
}

pub struct ScanEnv {
    pub tools: FfmpegTools,
    pub cache: Option<Cache>,
    pub cut: Option<Arc<dyn CutFinder>>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ScanAbort {
    Cancelled,
    Failed(String),
}

impl fmt::Display for ScanAbort {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ScanAbort::Cancelled => f.write_str("cancelled"),
            ScanAbort::Failed(m) => write!(f, "failed: {m}"),
        }
    }
}

impl std::error::Error for ScanAbort {}

/// The lowest similarity that is stored as an edge.
pub const EDGE_MIN: f32 = 50.0;
/// Above this many candidate pairs, the comparison runs in parallel chunks.
const PARALLEL_PAIRS: usize = 100_000;
/// The most progress events per second (plus one at each phase change and at the end).
const PROGRESS_EVERY: Duration = Duration::from_millis(100);
/// The window of the moving averages.
const RATE_WINDOW: Duration = Duration::from_secs(5);
/// No ETA in the first seconds of a phase.
const ETA_AFTER: Duration = Duration::from_secs(2);
/// Cache writes are batched in transactions of up to this many rows.
const WRITE_BATCH: usize = 256;

/// Probe and fingerprint: ffmpeg in production, a fake in the unit tests.
pub(crate) trait Decoder: Sync {
    fn probe(&self, path: &Path, cancel: &CancelToken) -> Result<MediaInfo, MediaError>;
    fn fingerprint(
        &self,
        path: &Path,
        media: &MediaInfo,
        cancel: &CancelToken,
    ) -> Result<VisualFp, MediaError>;
}

struct Ffmpeg<'a>(&'a FfmpegTools);

impl Decoder for Ffmpeg<'_> {
    fn probe(&self, path: &Path, cancel: &CancelToken) -> Result<MediaInfo, MediaError> {
        dvf_media::probe(self.0, path, cancel)
    }
    fn fingerprint(
        &self,
        path: &Path,
        media: &MediaInfo,
        cancel: &CancelToken,
    ) -> Result<VisualFp, MediaError> {
        dvf_media::visual_fingerprint(self.0, path, media, cancel)
    }
}

/// Runs a whole scan. A cancel gives `Err(ScanAbort::Cancelled)`.
pub fn scan(
    opts: &ScanOptions,
    env: &ScanEnv,
    progress: &(dyn Fn(&Progress) + Sync),
    cancel: &CancelToken,
) -> Result<Session, ScanAbort> {
    scan_with(opts, env, &Ffmpeg(&env.tools), progress, cancel)
}

// ---------------------------------------------------------------------------------------------
// Progress

struct RepState {
    p: Progress,
    last_emit: Option<Instant>,
    phase_start: Instant,
    /// (time, done, bytes_done) samples of the current phase, the oldest first.
    window: VecDeque<(Instant, u64, u64)>,
}

struct Reporter<'a> {
    cb: &'a (dyn Fn(&Progress) + Sync),
    st: Mutex<RepState>,
}

impl<'a> Reporter<'a> {
    fn new(cb: &'a (dyn Fn(&Progress) + Sync)) -> Self {
        let now = Instant::now();
        Reporter {
            cb,
            st: Mutex::new(RepState {
                p: Progress {
                    phase: Phase::Discovering,
                    done: 0,
                    total: 0,
                    bytes_done: 0,
                    current: None,
                    files_per_sec: 0.0,
                    mb_per_sec: 0.0,
                    eta_secs: None,
                    errors: 0,
                    skipped: 0,
                },
                last_emit: None,
                phase_start: now,
                window: VecDeque::new(),
            }),
        }
    }

    fn lock(&self) -> MutexGuard<'_, RepState> {
        self.st.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Starts a phase and always emits.
    fn phase(&self, phase: Phase, total: u64) {
        let mut s = self.lock();
        let now = Instant::now();
        s.p.phase = phase;
        s.p.done = 0;
        s.p.total = total;
        s.p.bytes_done = 0;
        s.p.current = None;
        s.phase_start = now;
        s.window.clear();
        s.window.push_back((now, 0, 0));
        self.emit(&mut s, now);
    }

    /// Changes the progress; emits when the last event is at least 100 ms old.
    fn update(&self, f: impl FnOnce(&mut Progress)) {
        let mut s = self.lock();
        f(&mut s.p);
        let now = Instant::now();
        let (done, bytes) = (s.p.done, s.p.bytes_done);
        if s.window
            .back()
            .is_none_or(|b| now - b.0 >= Duration::from_millis(50))
        {
            s.window.push_back((now, done, bytes));
        }
        if s.last_emit.is_none_or(|t| now - t >= PROGRESS_EVERY) {
            self.emit(&mut s, now);
        }
    }

    /// Always emits.
    fn flush(&self) {
        let mut s = self.lock();
        let now = Instant::now();
        self.emit(&mut s, now);
    }

    fn emit(&self, s: &mut RepState, now: Instant) {
        while s.window.len() > 1 && now - s.window[1].0 >= RATE_WINDOW {
            s.window.pop_front();
        }
        let (t0, d0, b0) = s.window.front().copied().unwrap_or((now, 0, 0));
        let dt = (now - t0).as_secs_f64();
        if dt > 0.0 {
            s.p.files_per_sec = s.p.done.saturating_sub(d0) as f64 / dt;
            s.p.mb_per_sec = s.p.bytes_done.saturating_sub(b0) as f64 / dt / 1e6;
        } else {
            s.p.files_per_sec = 0.0;
            s.p.mb_per_sec = 0.0;
        }
        s.p.eta_secs =
            if now - s.phase_start >= ETA_AFTER && s.p.files_per_sec > 0.0 && s.p.total >= s.p.done
            {
                Some((s.p.total - s.p.done) as f64 / s.p.files_per_sec)
            } else {
                None
            };
        s.last_emit = Some(now);
        (self.cb)(&s.p);
    }
}

// ---------------------------------------------------------------------------------------------
// Volumes and the worker pool

struct Volumes {
    /// The volume index of each file.
    of_file: Vec<usize>,
    classes: Vec<VolumeClass>,
}

impl Volumes {
    fn of(files: &[FileEntry]) -> Volumes {
        let mut by_dir: HashMap<PathBuf, usize> = HashMap::new();
        let mut by_root: HashMap<PathBuf, usize> = HashMap::new();
        let mut classes = Vec::new();
        let mut of_file = Vec::with_capacity(files.len());
        for f in files {
            let dir = f.path.parent().unwrap_or(&f.path).to_path_buf();
            let v = *by_dir.entry(dir.clone()).or_insert_with(|| {
                let root = volume::volume_root(&dir).unwrap_or_default();
                *by_root.entry(root.clone()).or_insert_with(|| {
                    let class = if root.as_os_str().is_empty() {
                        VolumeClass::Unknown
                    } else {
                        volume::classify_root(&root)
                    };
                    log::debug!("volume {}: {class:?}", root.display());
                    classes.push(class);
                    classes.len() - 1
                })
            });
            of_file.push(v);
        }
        Volumes { of_file, classes }
    }

    fn slots(&self, cores: usize) -> Vec<usize> {
        self.classes
            .iter()
            .map(|&c| volume::concurrency(c, cores))
            .collect()
    }

    /// The hashing slots: an HDD reads one file at a time.
    fn hash_slots(&self, cores: usize) -> Vec<usize> {
        self.classes
            .iter()
            .map(|&c| {
                if c == VolumeClass::Hdd {
                    1
                } else {
                    volume::concurrency(c, cores)
                }
            })
            .collect()
    }
}

fn cores() -> usize {
    std::thread::available_parallelism().map_or(4, |n| n.get())
}

/// Runs `work` on each job, with at most `slots[v]` jobs of volume v at a time. All volumes run
/// at the same time. No new job starts after a cancel.
fn pool<J: Sync>(
    jobs: &[J],
    vol_of: &dyn Fn(&J) -> usize,
    slots: &[usize],
    cancel: &CancelToken,
    work: &(dyn Fn(&J) + Sync),
) -> Result<(), ScanAbort> {
    let mut per_vol: Vec<Vec<&J>> = vec![Vec::new(); slots.len()];
    for j in jobs {
        per_vol[vol_of(j)].push(j);
    }
    std::thread::scope(|s| {
        let mut handles = Vec::new();
        for (v, list) in per_vol.iter().enumerate() {
            if list.is_empty() {
                continue;
            }
            let next = Arc::new(AtomicUsize::new(0));
            for _ in 0..slots[v].clamp(1, list.len()) {
                let next = Arc::clone(&next);
                handles.push(s.spawn(move || {
                    loop {
                        if cancel.is_cancelled() {
                            return;
                        }
                        let i = next.fetch_add(1, Ordering::SeqCst);
                        let Some(j) = list.get(i) else { return };
                        work(j);
                    }
                }));
            }
        }
        let mut failed = false;
        for h in handles {
            failed |= h.join().is_err();
        }
        if failed {
            Err(ScanAbort::Failed("a worker thread panicked".into()))
        } else {
            Ok(())
        }
    })
}

/// The pixels of one decode unit: a 1080p frame.
const UNIT_PIXELS: u64 = 1920 * 1080;
/// How often a job that waits for decode units looks at the cancel token.
const BUDGET_POLL: Duration = Duration::from_millis(50);

/// The decode units that all volumes share.
pub(crate) fn decode_budget(cores: usize) -> usize {
    (cores / 2).clamp(2, 8)
}

/// The decode units of one fingerprint: one per started 1080p frame of pixels, at most `total`.
pub(crate) fn decode_weight(media: &MediaInfo, total: usize) -> usize {
    let pixels = (u64::from(media.width) * u64::from(media.height)).max(1);
    (pixels.div_ceil(UNIT_PIXELS) as usize).clamp(1, total.max(1))
}

/// A budget of decode units, shared by all fingerprint jobs.
struct Budget {
    total: usize,
    used: Mutex<usize>,
    freed: Condvar,
}

/// Gives the units back on drop, also on an error or a panic.
struct Units<'a> {
    budget: &'a Budget,
    n: usize,
}

impl Budget {
    fn new(total: usize) -> Budget {
        Budget {
            total,
            used: Mutex::new(0),
            freed: Condvar::new(),
        }
    }

    /// Waits for `n` units; `None` after a cancel.
    fn take(&self, n: usize, cancel: &CancelToken) -> Option<Units<'_>> {
        let n = n.clamp(1, self.total);
        let mut used = lock(&self.used);
        loop {
            if cancel.is_cancelled() {
                return None;
            }
            if *used + n <= self.total {
                *used += n;
                return Some(Units { budget: self, n });
            }
            used = self
                .freed
                .wait_timeout(used, BUDGET_POLL)
                .unwrap_or_else(|e| e.into_inner())
                .0;
        }
    }
}

impl Drop for Units<'_> {
    fn drop(&mut self) {
        let mut used = lock(&self.budget.used);
        *used -= self.n;
        drop(used);
        self.budget.freed.notify_all();
    }
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

fn check(cancel: &CancelToken) -> Result<(), ScanAbort> {
    if cancel.is_cancelled() {
        Err(ScanAbort::Cancelled)
    } else {
        Ok(())
    }
}

/// The cache writer: batches the rows it receives into transactions.
fn write_rows(cache: &Cache, rx: mpsc::Receiver<(Key, Row)>) {
    let mut batch = Vec::new();
    loop {
        match rx.recv_timeout(Duration::from_millis(250)) {
            Ok(r) => {
                batch.push(r);
                if batch.len() >= WRITE_BATCH {
                    cache.store(&batch);
                    batch.clear();
                }
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {
                cache.store(&batch);
                batch.clear();
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        }
    }
    cache.store(&batch);
}

/// A write of the audio phase.
enum AudioWrite {
    /// The row is current: only `last_seen` moves.
    Touch(Key),
    /// No current row: store the fingerprint.
    Store(Key, AudioFp),
}

/// The audio cache writer: batches the writes it receives into transactions, as `write_rows`.
fn write_audio(cache: &Cache, rx: mpsc::Receiver<AudioWrite>) {
    let mut touch = Vec::new();
    let mut store = Vec::new();
    let flush = |touch: &mut Vec<Key>, store: &mut Vec<(Key, AudioFp)>| {
        cache.touch_audio(touch);
        cache.store_audio(store);
        touch.clear();
        store.clear();
    };
    loop {
        match rx.recv_timeout(Duration::from_millis(250)) {
            Ok(w) => {
                match w {
                    AudioWrite::Touch(k) => touch.push(k),
                    AudioWrite::Store(k, a) => store.push((k, a)),
                }
                if touch.len() + store.len() >= WRITE_BATCH {
                    flush(&mut touch, &mut store);
                }
            }
            Err(mpsc::RecvTimeoutError::Timeout) => flush(&mut touch, &mut store),
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        }
    }
    flush(&mut touch, &mut store);
}

// ---------------------------------------------------------------------------------------------
// The pipeline

/// One unique content: a single file, or a set of byte-identical files.
struct Content {
    /// File indices, ascending (so `members[0]` has the smallest path).
    members: Vec<usize>,
    full: Option<Hash32>,
}

type FpResult = Result<(MediaInfo, VisualFp), MediaError>;
/// A compared pair of unique contents with its similarity.
type Scored = (u32, u32, f32);

/// The record parts of a file that ffprobe or the fingerprint cannot read: all zero,
/// no codecs and no samples, so it can never be compared or match anything.
fn unreadable_parts() -> (MediaInfo, VisualFp) {
    (
        MediaInfo {
            duration: 0.0,
            width: 0,
            height: 0,
            rotation: 0,
            video_codec: String::new(),
            fps: 0.0,
            bit_rate: 0,
            has_audio: false,
            audio_codec: None,
            container: String::new(),
        },
        VisualFp {
            samples: vec![None; SAMPLE_COUNT],
            crop: dvf_model::CropBox::FULL,
        },
    )
}

fn scan_error(path: &Path, e: &MediaError) -> ScanError {
    ScanError {
        path: path.to_path_buf(),
        kind: e.kind,
        message: e.message.clone(),
    }
}

pub(crate) fn scan_with(
    opts: &ScanOptions,
    env: &ScanEnv,
    dec: &dyn Decoder,
    progress: &(dyn Fn(&Progress) + Sync),
    cancel: &CancelToken,
) -> Result<Session, ScanAbort> {
    let start = Instant::now();
    let rep = Reporter::new(progress);
    let cache = if opts.use_cache {
        env.cache.as_ref()
    } else {
        None
    };
    let cores = cores();
    let errors: Mutex<Vec<ScanError>> = Mutex::new(Vec::new());
    let add_error = |e: ScanError| {
        lock(&errors).push(e);
        rep.update(|p| p.errors += 1);
    };

    // 1. Discovering.
    rep.phase(Phase::Discovering, 0);
    let disc = discover(&opts.folders, opts.recursive, cancel, &mut |n| {
        rep.update(|p| {
            p.done = n as u64;
            p.total = n as u64;
        })
    });
    check(cancel)?;
    if disc.skipped_online > 0 {
        rep.update(|p| p.skipped = disc.skipped_online);
    }
    for e in disc.errors {
        add_error(e);
    }
    let files = disc.files;
    let vols = Volumes::of(&files);

    // 2. Hashing.
    let keys: Vec<Key> = match cache {
        Some(_) => files
            .iter()
            .map(|f| Key {
                key: cache::normalize(&f.path),
                size: f.size,
                mtime_ns: f.mtime_ns,
            })
            .collect(),
        None => Vec::new(),
    };
    let rows: Vec<Option<Row>> = match cache {
        Some(c) => c.load(&keys),
        None => vec![None; files.len()],
    };
    check(cancel)?;

    let mut by_size: HashMap<u64, Vec<usize>> = HashMap::new();
    for (i, f) in files.iter().enumerate() {
        by_size.entry(f.size).or_default().push(i);
    }
    let mut quick_jobs: Vec<usize> = by_size
        .values()
        .filter(|v| v.len() >= 2)
        .flatten()
        .copied()
        .collect();
    quick_jobs.sort_unstable();
    rep.phase(Phase::Hashing, quick_jobs.len() as u64);

    let failed: Vec<AtomicU32> = (0..files.len()).map(|_| AtomicU32::new(0)).collect();
    let quick: Vec<Mutex<Option<Hash32>>> = rows
        .iter()
        .map(|r| Mutex::new(r.as_ref().and_then(|r| r.quick)))
        .collect();
    let full: Vec<Mutex<Option<Hash32>>> = rows
        .iter()
        .map(|r| Mutex::new(r.as_ref().and_then(|r| r.full)))
        .collect();
    let hash_slots = vols.hash_slots(cores);
    let vol_of = |i: &usize| vols.of_file[*i];

    pool(&quick_jobs, &vol_of, &hash_slots, cancel, &|&i| {
        let f = &files[i];
        let mut read = 0;
        if lock(&quick[i]).is_none() {
            match exact::quick_hash(&f.path, f.size) {
                Ok((h, n)) => {
                    *lock(&quick[i]) = Some(h);
                    read = n;
                }
                Err(e) => {
                    failed[i].store(1, Ordering::SeqCst);
                    add_error(ScanError {
                        path: f.path.clone(),
                        kind: ErrorKind::Io,
                        message: format!("cannot read the file: {e}"),
                    });
                }
            }
        }
        rep.update(|p| {
            p.done += 1;
            p.bytes_done += read;
            p.current = Some(f.path.clone());
        });
    })?;
    check(cancel)?;

    let quick_keys: Vec<(usize, (u64, Hash32))> = quick_jobs
        .iter()
        .filter(|&&i| failed[i].load(Ordering::SeqCst) == 0)
        .filter_map(|&i| lock(&quick[i]).map(|h| (i, (files[i].size, h))))
        .collect();
    let full_jobs: Vec<usize> = exact::colliding(&quick_keys)
        .into_iter()
        .flatten()
        .collect();
    rep.update(|p| p.total += full_jobs.len() as u64);
    pool(&full_jobs, &vol_of, &hash_slots, cancel, &|&i| {
        let f = &files[i];
        if lock(&full[i]).is_none() {
            let r = exact::full_hash(&f.path, cancel, &mut |n| {
                rep.update(|p| {
                    p.bytes_done += n;
                    p.current = Some(f.path.clone());
                })
            });
            match r {
                Ok(h) => *lock(&full[i]) = Some(h),
                Err(_) if cancel.is_cancelled() => {}
                Err(e) => {
                    failed[i].store(1, Ordering::SeqCst);
                    add_error(ScanError {
                        path: f.path.clone(),
                        kind: ErrorKind::Io,
                        message: format!("cannot read the file: {e}"),
                    });
                }
            }
        }
        rep.update(|p| p.done += 1);
    })?;
    check(cancel)?;

    // The unique contents, in path order of their first member.
    let full_keys: Vec<(usize, Hash32)> = full_jobs
        .iter()
        .filter(|&&i| failed[i].load(Ordering::SeqCst) == 0)
        .filter_map(|&i| lock(&full[i]).map(|h| (i, h)))
        .collect();
    let mut in_set = vec![false; files.len()];
    let mut contents: Vec<Content> = Vec::new();
    for mut set in exact::colliding(&full_keys) {
        set.sort_unstable();
        for &i in &set {
            in_set[i] = true;
        }
        let h = *lock(&full[set[0]]);
        contents.push(Content {
            members: set,
            full: h,
        });
    }
    for i in 0..files.len() {
        if !in_set[i] && failed[i].load(Ordering::SeqCst) == 0 {
            contents.push(Content {
                members: vec![i],
                full: None,
            });
        }
    }
    contents.sort_unstable_by_key(|c| c.members[0]);

    // 3. Fingerprinting.
    rep.phase(Phase::Fingerprinting, contents.len() as u64);
    let results: Vec<Mutex<Option<FpResult>>> =
        (0..contents.len()).map(|_| Mutex::new(None)).collect();
    let mut jobs: Vec<usize> = Vec::new();
    let mut cache_hits = 0u32;
    let row_for = |i: usize, media: &MediaInfo, visual: &VisualFp, c: &Content| -> (Key, Row) {
        (
            keys[i].clone(),
            Row {
                media: Some(media.clone()),
                visual: Some(visual.clone()),
                quick: *lock(&quick[i]),
                full: c.full.or(*lock(&full[i])),
            },
        )
    };
    let decoded = AtomicU32::new(0);
    std::thread::scope(|s| -> Result<(), ScanAbort> {
        let (tx, writer) = match cache {
            Some(c) => {
                let (tx, rx) = mpsc::channel::<(Key, Row)>();
                (Some(tx), Some(s.spawn(move || write_rows(c, rx))))
            }
            None => (None, None),
        };
        for (ci, c) in contents.iter().enumerate() {
            let hit = c.members.iter().find_map(|&i| {
                rows[i]
                    .as_ref()
                    .and_then(|r| Some((r.media.clone()?, r.visual.clone()?)))
            });
            match hit {
                Some((m, v)) => {
                    if let Some(tx) = &tx {
                        for &i in &c.members {
                            let _ = tx.send(row_for(i, &m, &v, c));
                        }
                    }
                    *lock(&results[ci]) = Some(Ok((m, v)));
                    cache_hits += 1;
                }
                None => jobs.push(ci),
            }
        }
        rep.update(|p| p.done = u64::from(cache_hits));

        let tx_shared = tx.map(Mutex::new);
        let vol_of_content = |ci: &usize| vols.of_file[contents[*ci].members[0]];
        let budget = Budget::new(decode_budget(cores));
        let r = pool(&jobs, &vol_of_content, &vols.slots(cores), cancel, &|&ci| {
            let c = &contents[ci];
            let f = &files[c.members[0]];
            rep.update(|p| p.current = Some(f.path.clone()));
            let r = dec.probe(&f.path, cancel).and_then(|m| {
                let Some(_units) = budget.take(decode_weight(&m, budget.total), cancel) else {
                    return Err(MediaError::new(ErrorKind::Cancelled, "cancelled"));
                };
                dec.fingerprint(&f.path, &m, cancel).map(|v| (m, v))
            });
            if let Ok((m, v)) = &r {
                decoded.fetch_add(1, Ordering::SeqCst);
                if let Some(tx) = &tx_shared {
                    let tx = lock(tx);
                    for &i in &c.members {
                        let _ = tx.send(row_for(i, m, v, c));
                    }
                }
            }
            *lock(&results[ci]) = Some(r);
            rep.update(|p| {
                p.done += 1;
                p.bytes_done += f.size;
            });
        });
        drop(tx_shared);
        if let Some(w) = writer
            && w.join().is_err()
        {
            log::debug!("cache: the writer thread panicked");
        }
        r
    })?;
    check(cancel)?;

    // The records, in path order; ids follow that order.
    let mut content_of_file: Vec<Option<usize>> = vec![None; files.len()];
    let mut media_of: Vec<Option<(MediaInfo, VisualFp)>> = Vec::with_capacity(contents.len());
    // A byte-identical set (2 or more files) that cannot be read still forms an exact group:
    // its members stay in the errors and get zeroed records that are never compared.
    let mut unreadable_content = vec![false; contents.len()];
    for (ci, c) in contents.iter().enumerate() {
        match lock(&results[ci]).take() {
            Some(Ok(mv)) => {
                for &i in &c.members {
                    content_of_file[i] = Some(ci);
                }
                media_of.push(Some(mv));
            }
            Some(Err(e)) => {
                if e.kind == ErrorKind::Cancelled {
                    return Err(ScanAbort::Cancelled);
                }
                for &i in &c.members {
                    add_error(scan_error(&files[i].path, &e));
                }
                if c.members.len() >= 2 && c.full.is_some() {
                    for &i in &c.members {
                        content_of_file[i] = Some(ci);
                    }
                    unreadable_content[ci] = true;
                    media_of.push(Some(unreadable_parts()));
                } else {
                    media_of.push(None);
                }
            }
            None => {
                check(cancel)?;
                media_of.push(None);
            }
        }
    }
    let mut videos: Vec<VideoRecord> = Vec::new();
    let mut unreadable_ids: Vec<u32> = Vec::new();
    let mut content_videos: Vec<Vec<u32>> = vec![Vec::new(); contents.len()];
    for (i, f) in files.iter().enumerate() {
        let Some(ci) = content_of_file[i] else {
            continue;
        };
        let (m, v) = media_of[ci].as_ref().expect("a content with a result");
        let id = videos.len() as u32;
        content_videos[ci].push(id);
        if unreadable_content[ci] {
            unreadable_ids.push(id);
        }
        videos.push(VideoRecord {
            id,
            file: f.clone(),
            media: m.clone(),
            visual: v.clone(),
            content_hash: contents[ci].full.or(*lock(&full[i])),
            audio: None,
        });
    }
    // The unique contents with a fingerprint, as (content index, its first video). An
    // unreadable set has none: it takes part only through its exact edges.
    let uniq: Vec<(usize, u32)> = content_videos
        .iter()
        .enumerate()
        .filter(|&(ci, _)| !unreadable_content[ci])
        .filter_map(|(ci, v)| v.first().map(|&id| (ci, id)))
        .collect();

    let expand = |ca: usize, cb: usize, e: &Edge, out: &mut Vec<Edge>| {
        for &va in &content_videos[ca] {
            for &vb in &content_videos[cb] {
                let cut = e.cut.clone().map(|mut c| {
                    c.shorter = if c.shorter == e.a { va } else { vb };
                    c
                });
                out.push(Edge {
                    a: va.min(vb),
                    b: va.max(vb),
                    relation: e.relation,
                    similarity: e.similarity,
                    cut,
                });
            }
        }
    };
    let mut edges: Vec<Edge> = Vec::new();

    // 4. Audio (cut copies).
    if opts.find_cut_copies
        && let Some(cut) = env.cut.as_ref()
    {
        let with_audio: Vec<(usize, u32)> = uniq
            .iter()
            .copied()
            .filter(|&(_, id)| videos[id as usize].media.has_audio)
            .collect();
        rep.phase(Phase::Audio, with_audio.len() as u64);
        let audio_keys = |ci: usize| -> Vec<Key> {
            contents[ci]
                .members
                .iter()
                .map(|&i| keys[i].clone())
                .collect()
        };
        let audio: Vec<Mutex<Option<AudioFp>>> =
            (0..with_audio.len()).map(|_| Mutex::new(None)).collect();
        std::thread::scope(|s| -> Result<(), ScanAbort> {
            let (tx, writer) = match cache {
                Some(c) => {
                    let (tx, rx) = mpsc::channel::<AudioWrite>();
                    (Some(tx), Some(s.spawn(move || write_audio(c, rx))))
                }
                None => (None, None),
            };
            let mut jobs = Vec::new();
            for (k, &(ci, _)) in with_audio.iter().enumerate() {
                // `keys` is empty without a cache, so `audio_keys` runs only with one.
                let keys = if cache.is_some() {
                    audio_keys(ci)
                } else {
                    Vec::new()
                };
                let current = cache.map(|c| c.load_audio(&keys)).unwrap_or_default();
                let hit = current.iter().flatten().next().cloned();
                match hit {
                    Some(a) => {
                        // Touch the members whose row is current; store only the others.
                        if let Some(tx) = &tx {
                            for (key, cur) in keys.into_iter().zip(&current) {
                                let w = match cur {
                                    Some(_) => AudioWrite::Touch(key),
                                    None => AudioWrite::Store(key, a.clone()),
                                };
                                let _ = tx.send(w);
                            }
                        }
                        *lock(&audio[k]) = Some(a);
                        rep.update(|p| p.done += 1);
                    }
                    None => jobs.push(k),
                }
            }
            let tx_shared = tx.map(Mutex::new);
            let vol_of_audio = |k: &usize| vols.of_file[contents[with_audio[*k].0].members[0]];
            let r = pool(&jobs, &vol_of_audio, &vols.slots(cores), cancel, &|&k| {
                let (ci, id) = with_audio[k];
                let v = &videos[id as usize];
                rep.update(|p| p.current = Some(v.file.path.clone()));
                match cut.audio_fingerprint(&v.file.path, &v.media, cancel) {
                    Ok(Some(a)) => {
                        if let Some(tx) = &tx_shared {
                            let tx = lock(tx);
                            for key in audio_keys(ci) {
                                let _ = tx.send(AudioWrite::Store(key, a.clone()));
                            }
                        }
                        *lock(&audio[k]) = Some(a);
                    }
                    Ok(None) => {}
                    Err(e) if e.kind == ErrorKind::Cancelled || cancel.is_cancelled() => {}
                    Err(e) => {
                        for &vid in &content_videos[ci] {
                            add_error(scan_error(&videos[vid as usize].file.path, &e));
                        }
                    }
                }
                rep.update(|p| {
                    p.done += 1;
                    p.bytes_done += v.file.size;
                });
            });
            drop(tx_shared);
            if let Some(w) = writer
                && w.join().is_err()
            {
                log::debug!("cache: the audio writer thread panicked");
            }
            r
        })?;
        check(cancel)?;

        // The cut finder sees one record per content, with `id` = its index in the slice.
        let mut reps: Vec<VideoRecord> = Vec::new();
        let mut rep_content: Vec<usize> = Vec::new();
        for (k, &(ci, id)) in with_audio.iter().enumerate() {
            if let Some(a) = lock(&audio[k]).take() {
                let mut r = videos[id as usize].clone();
                r.id = reps.len() as u32;
                r.audio = Some(a);
                reps.push(r);
                rep_content.push(ci);
            }
        }
        // The finder counts its own work from 0: that restarts the phase, so `done` never goes
        // down inside a phase.
        let cut_edges = cut.find_edges(&reps, cancel, &|done, total| {
            if done == 0 {
                rep.phase(Phase::Audio, total);
            } else {
                rep.update(|p| {
                    p.done = done;
                    p.total = total;
                })
            }
        });
        check(cancel)?;
        for e in &cut_edges {
            let (Some(&ca), Some(&cb)) =
                (rep_content.get(e.a as usize), rep_content.get(e.b as usize))
            else {
                continue;
            };
            if ca != cb && e.similarity >= EDGE_MIN {
                expand(
                    ca,
                    cb,
                    &Edge {
                        relation: Relation::Cut,
                        ..e.clone()
                    },
                    &mut edges,
                );
            }
        }
    }

    // 5. Comparing.
    let durations: Vec<f64> = uniq
        .iter()
        .map(|&(_, id)| videos[id as usize].media.duration)
        .collect();
    let pairs = dvf_logic::duration_candidates(&durations);
    rep.phase(Phase::Comparing, pairs.len() as u64);
    let compare = |chunk: &[(u32, u32)]| -> Vec<Scored> {
        let mut out = Vec::new();
        for &(x, y) in chunk {
            let (a, b) = (
                &videos[uniq[x as usize].1 as usize],
                &videos[uniq[y as usize].1 as usize],
            );
            if let Some(s) = dvf_logic::similarity(&a.visual, &b.visual)
                && s >= EDGE_MIN
            {
                out.push((x, y, s));
            }
        }
        out
    };
    let similar: Vec<Scored> = if pairs.len() > PARALLEL_PAIRS {
        let chunk = 16_384;
        let next = AtomicUsize::new(0);
        let parts: Mutex<Vec<(usize, Vec<Scored>)>> = Mutex::new(Vec::new());
        std::thread::scope(|s| {
            for _ in 0..cores {
                s.spawn(|| {
                    loop {
                        if cancel.is_cancelled() {
                            return;
                        }
                        let k = next.fetch_add(1, Ordering::SeqCst);
                        let lo = k * chunk;
                        if lo >= pairs.len() {
                            return;
                        }
                        let hi = (lo + chunk).min(pairs.len());
                        let r = compare(&pairs[lo..hi]);
                        lock(&parts).push((k, r));
                        rep.update(|p| p.done += (hi - lo) as u64);
                    }
                });
            }
        });
        check(cancel)?;
        let mut parts = parts.into_inner().unwrap_or_else(|e| e.into_inner());
        parts.sort_unstable_by_key(|p| p.0);
        parts.into_iter().flat_map(|p| p.1).collect()
    } else {
        let mut out = Vec::new();
        for c in pairs.chunks(1024) {
            check(cancel)?;
            out.extend(compare(c));
            rep.update(|p| p.done += c.len() as u64);
        }
        out
    };
    for (x, y, s) in similar {
        let (ca, cb) = (uniq[x as usize].0, uniq[y as usize].0);
        let e = Edge {
            a: 0,
            b: 1,
            relation: Relation::Similar,
            similarity: s,
            cut: None,
        };
        expand(ca, cb, &e, &mut edges);
    }
    // Every pair inside an identical set; exact edges carry 100.
    for ids in &content_videos {
        for (k, &a) in ids.iter().enumerate() {
            for &b in &ids[k + 1..] {
                edges.push(Edge {
                    a,
                    b,
                    relation: Relation::Exact,
                    similarity: 100.0,
                    cut: None,
                });
            }
        }
    }
    edges.sort_by_key(|x| (x.a, x.b));
    rep.flush();

    if let Some(c) = cache {
        c.prune();
    }
    let mut errors = errors.into_inner().unwrap_or_else(|e| e.into_inner());
    errors.sort_by(|a, b| a.path.cmp(&b.path).then(a.message.cmp(&b.message)));
    let mut session = Session::new(videos, edges);
    session.set_unreadable(&unreadable_ids);
    session.errors = errors;
    session.skipped_same_file = disc.skipped_same_file;
    session.skipped_online = disc.skipped_online;
    session.cache_hits = cache_hits;
    session.decoded = decoded.into_inner();
    session.elapsed_secs = start.elapsed().as_secs_f64();
    Ok(session)
}

#[cfg(test)]
mod tests;
