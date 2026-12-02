//! Unit tests of the pipeline with a fake decoder (no ffmpeg).

use super::*;
use crate::testutil::TempDir;
use dvf_logic::settings::SortKey;
use dvf_model::{CropBox, CutInfo, MemberRelation, SAMPLE_COUNT, Sample};
use std::sync::atomic::AtomicU64;

/// A fake decoder. A file "VID <duration> <seed> <noise> [<w>x<h>] ..." gives 16 samples from the
/// seed, with `noise` low bits flipped in each hash; anything else is unreadable. The frame is
/// 640x360 unless the file names one. A duration of 999 blocks the probe until the cancel, 998
/// blocks the fingerprint until the cancel.
struct Fake;

fn parse(path: &Path) -> Result<(f64, u64, u32), MediaError> {
    parse_all(path).map(|(d, s, n, _)| (d, s, n))
}

fn parse_all(path: &Path) -> Result<(f64, u64, u32, (u32, u32)), MediaError> {
    let text = std::fs::read_to_string(path).unwrap_or_default();
    let mut it = text.split_whitespace();
    let bad = || MediaError::new(ErrorKind::Unreadable, "not a fake video");
    if it.next() != Some("VID") {
        return Err(bad());
    }
    let d = it.next().and_then(|s| s.parse().ok()).ok_or_else(bad)?;
    let s = it.next().and_then(|s| s.parse().ok()).ok_or_else(bad)?;
    let n = it.next().and_then(|s| s.parse().ok()).ok_or_else(bad)?;
    let wh = it
        .next()
        .and_then(|t| t.split_once('x'))
        .and_then(|(w, h)| Some((w.parse().ok()?, h.parse().ok()?)))
        .unwrap_or((640, 360));
    Ok((d, s, n, wh))
}

fn mix(mut z: u64) -> u64 {
    z = z.wrapping_add(0x9E37_79B9_7F4A_7C15);
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

impl Decoder for Fake {
    fn probe(&self, path: &Path, cancel: &CancelToken) -> Result<MediaInfo, MediaError> {
        let (duration, _, _, (width, height)) = parse_all(path)?;
        if duration == 999.0 {
            return Err(block_until(cancel));
        }
        Ok(MediaInfo {
            duration,
            width,
            height,
            rotation: 0,
            video_codec: "fake".into(),
            fps: 25.0,
            bit_rate: 1000,
            has_audio: true,
            audio_codec: Some("fake".into()),
            container: "mp4".into(),
        })
    }

    fn fingerprint(
        &self,
        path: &Path,
        _media: &MediaInfo,
        cancel: &CancelToken,
    ) -> Result<VisualFp, MediaError> {
        let (duration, seed, noise) = parse(path)?;
        if duration == 998.0 {
            return Err(block_until(cancel));
        }
        let mask = if noise == 0 {
            0
        } else {
            u64::MAX >> (64 - noise)
        };
        let samples = (0..SAMPLE_COUNT as u64)
            .map(|i| {
                Some(Sample {
                    t_ms: i as u32 * 1000,
                    dhash: mix(seed * 100 + i) ^ mask,
                    phash: mix(seed * 100 + i + 50) ^ mask,
                    flat: false,
                })
            })
            .collect();
        Ok(VisualFp {
            samples,
            crop: CropBox::FULL,
        })
    }
}

fn block_until(cancel: &CancelToken) -> MediaError {
    while !cancel.is_cancelled() {
        std::thread::sleep(Duration::from_millis(5));
    }
    MediaError::new(ErrorKind::Cancelled, "cancelled")
}

/// Wraps `Fake` and measures the fingerprints that run at the same time: their count and their
/// decode units. Each fingerprint takes `hold`.
struct Meter {
    total: usize,
    hold: Duration,
    st: Mutex<MeterState>,
}

#[derive(Default)]
struct MeterState {
    running: usize,
    units: usize,
    max_running: usize,
    max_units: usize,
    started: usize,
}

impl Meter {
    fn new(hold: Duration) -> Meter {
        Meter {
            total: decode_budget(cores()),
            hold,
            st: Mutex::new(MeterState::default()),
        }
    }
}

impl Decoder for Meter {
    fn probe(&self, path: &Path, cancel: &CancelToken) -> Result<MediaInfo, MediaError> {
        Fake.probe(path, cancel)
    }

    fn fingerprint(
        &self,
        path: &Path,
        media: &MediaInfo,
        cancel: &CancelToken,
    ) -> Result<VisualFp, MediaError> {
        let w = decode_weight(media, self.total);
        {
            let mut s = lock(&self.st);
            s.running += 1;
            s.units += w;
            s.started += 1;
            s.max_running = s.max_running.max(s.running);
            s.max_units = s.max_units.max(s.units);
        }
        std::thread::sleep(self.hold);
        let r = Fake.fingerprint(path, media, cancel);
        let mut s = lock(&self.st);
        s.running -= 1;
        s.units -= w;
        r
    }
}

/// Writes `n` distinct fake videos of one frame size.
fn sized_videos(dir: &Path, n: u64, duration: f64, size: &str, seed0: u64) {
    for i in 0..n {
        let s = format!("VID {duration} {} 0 {size} ", seed0 + i);
        std::fs::write(dir.join(format!("{size}_{i}.mp4")), s).unwrap();
    }
}

fn env(cache: Option<Cache>, cut: Option<Arc<dyn CutFinder>>) -> ScanEnv {
    ScanEnv {
        tools: FfmpegTools {
            ffmpeg: PathBuf::from("no-ffmpeg.exe"),
            ffprobe: PathBuf::from("no-ffprobe.exe"),
            version: String::new(),
        },
        cache,
        cut,
    }
}

fn opts(dir: &Path, cut: bool) -> ScanOptions {
    ScanOptions {
        folders: vec![dir.to_path_buf()],
        recursive: true,
        use_cache: true,
        find_cut_copies: cut,
    }
}

fn fake_video(path: &Path, duration: f64, seed: u64, noise: u32, pad: usize) {
    let mut s = format!("VID {duration} {seed} {noise} ");
    s.push_str(&"x".repeat(pad));
    std::fs::write(path, s).unwrap();
}

fn run(o: &ScanOptions, e: &ScanEnv) -> Session {
    scan_with(o, e, &Fake, &|_| {}, &CancelToken::new()).unwrap()
}

fn name(s: &Session, id: u32) -> String {
    s.videos[id as usize]
        .file
        .path
        .file_name()
        .unwrap()
        .to_string_lossy()
        .into_owned()
}

fn size_of(p: &Path) -> u64 {
    std::fs::metadata(p).unwrap().len()
}

#[test]
fn identical_sets_are_fingerprinted_once() {
    let tmp = TempDir::new("exactfake");
    for n in ["a.mp4", "b.mkv", "c.mp4"] {
        fake_video(&tmp.path().join(n), 60.0, 1, 0, 300_000);
    }
    fake_video(&tmp.path().join("d.mp4"), 60.0, 1, 3, 100);
    fake_video(&tmp.path().join("e.mp4"), 60.0, 2, 0, 100);
    std::fs::write(tmp.path().join("junk.mkv"), b"just text").unwrap();

    let events = AtomicU64::new(0);
    let t = Instant::now();
    let s = scan_with(
        &opts(tmp.path(), false),
        &env(None, None),
        &Fake,
        &|_| {
            events.fetch_add(1, Ordering::SeqCst);
        },
        &CancelToken::new(),
    )
    .unwrap();
    let n = events.load(Ordering::SeqCst) as f64;
    assert!(n <= t.elapsed().as_secs_f64() * 10.0 + 8.0, "{n} events");

    // a/b/c are one content; d, e and the junk are three more.
    assert_eq!(s.decoded, 3);
    assert_eq!(s.videos.len(), 5);
    assert!(s.videos.iter().enumerate().all(|(i, v)| v.id as usize == i));
    assert_eq!(s.errors.len(), 1, "{:?}", s.errors);
    assert!(s.errors[0].path.ends_with("junk.mkv"));
    let g = s.star_groups(90.0, SortKey::Space);
    assert_eq!(g.len(), 1);
    let rel: Vec<(String, MemberRelation)> = g[0]
        .members
        .iter()
        .map(|m| (name(&s, m.video), m.relation))
        .collect();
    assert_eq!(
        rel,
        [
            ("a.mp4".to_string(), MemberRelation::Reference),
            ("b.mkv".to_string(), MemberRelation::Exact),
            ("c.mp4".to_string(), MemberRelation::Exact),
            ("d.mp4".to_string(), MemberRelation::Similar),
        ]
    );
    assert!(s.videos[0].content_hash.is_some());
    assert_eq!(s.videos[0].content_hash, s.videos[1].content_hash);
    assert!(
        s.edges()
            .iter()
            .filter(|e| e.relation == Relation::Exact)
            .all(|e| e.similarity == 100.0)
    );
    let a = size_of(&tmp.path().join("a.mp4"));
    let d = size_of(&tmp.path().join("d.mp4"));
    assert_eq!(s.reclaimable_bytes(&g[0]), 2 * a + d);
}

#[test]
fn empty_files_never_group() {
    let tmp = TempDir::new("emptyfake");
    std::fs::write(tmp.path().join("a.mp4"), b"").unwrap();
    std::fs::write(tmp.path().join("b.mp4"), b"").unwrap();
    let s = run(&opts(tmp.path(), false), &env(None, None));
    assert_eq!(s.errors.len(), 2);
    assert!(s.videos.is_empty());
    assert!(s.star_groups(50.0, SortKey::Path).is_empty());
    assert_eq!(s.decoded, 0);
}

struct FakeCut {
    audio_calls: AtomicU32,
    edge_calls: AtomicU32,
    seen: Mutex<Vec<(u32, PathBuf)>>,
}

impl FakeCut {
    fn new() -> FakeCut {
        FakeCut {
            audio_calls: AtomicU32::new(0),
            edge_calls: AtomicU32::new(0),
            seen: Mutex::new(Vec::new()),
        }
    }
}

impl CutFinder for FakeCut {
    fn audio_fingerprint(
        &self,
        _path: &Path,
        media: &MediaInfo,
        _cancel: &CancelToken,
    ) -> Result<Option<AudioFp>, MediaError> {
        self.audio_calls.fetch_add(1, Ordering::SeqCst);
        Ok(Some(AudioFp {
            items: vec![1, 2, 3],
            item_secs: 0.124,
            span_secs: media.duration,
        }))
    }

    fn find_edges(
        &self,
        videos: &[VideoRecord],
        _cancel: &CancelToken,
        progress: &(dyn Fn(u64, u64) + Sync),
    ) -> Vec<Edge> {
        self.edge_calls.fetch_add(1, Ordering::SeqCst);
        progress(1, 1);
        assert!(videos.iter().all(|v| v.audio.is_some()));
        *lock(&self.seen) = videos.iter().map(|v| (v.id, v.file.path.clone())).collect();
        vec![Edge {
            a: 0,
            b: 1,
            relation: Relation::Cut,
            similarity: 92.0,
            cut: Some(CutInfo {
                shorter: 1,
                offset_secs: 12.0,
                overlap_secs: 40.0,
                coverage: 0.95,
            }),
        }]
    }
}

#[test]
fn cut_stage_wiring_with_fake_finder() {
    let tmp = TempDir::new("cutfake");
    fake_video(&tmp.path().join("long.mp4"), 60.0, 1, 0, 10);
    fake_video(&tmp.path().join("short.mp4"), 40.0, 7, 0, 20);
    let finder = Arc::new(FakeCut::new());
    let cut: Arc<dyn CutFinder> = finder.clone();

    // Off: the finder is never called, and no group forms.
    let s = run(&opts(tmp.path(), false), &env(None, Some(Arc::clone(&cut))));
    assert_eq!(finder.audio_calls.load(Ordering::SeqCst), 0);
    assert_eq!(finder.edge_calls.load(Ordering::SeqCst), 0);
    assert!(s.star_groups(50.0, SortKey::Path).is_empty());

    // On: one audio call per content, one find_edges call, and the edge shows.
    let s = run(&opts(tmp.path(), true), &env(None, Some(cut)));
    assert_eq!(finder.audio_calls.load(Ordering::SeqCst), 2);
    assert_eq!(finder.edge_calls.load(Ordering::SeqCst), 1);
    let seen = lock(&finder.seen).clone();
    assert_eq!(seen.iter().map(|v| v.0).collect::<Vec<_>>(), [0, 1]);
    let g = s.star_groups(90.0, SortKey::Path);
    assert_eq!(g.len(), 1);
    assert_eq!(name(&s, g[0].reference), "long.mp4");
    let m = &g[0].members[1];
    assert_eq!(m.relation, MemberRelation::Cut);
    assert_eq!(m.similarity, 92.0);
    // `shorter` names the session id of short.mp4.
    let short_id = s
        .videos
        .iter()
        .find(|v| v.file.path.ends_with("short.mp4"))
        .unwrap()
        .id;
    assert_eq!(m.cut.as_ref().unwrap().shorter, short_id);
    assert!(s.star_groups(95.0, SortKey::Path).is_empty());
}

#[test]
fn cache_hits_and_stale_rows() {
    let tmp = TempDir::new("cachefake");
    let dir = tmp.path().join("v");
    std::fs::create_dir_all(&dir).unwrap();
    fake_video(&dir.join("a.mp4"), 60.0, 1, 0, 10);
    fake_video(&dir.join("b.mp4"), 60.0, 1, 0, 10);
    fake_video(&dir.join("c.mp4"), 30.0, 2, 0, 10);
    let db = tmp.path().join("cache").join("c.sqlite");
    let e = env(Cache::open(&db), None);
    let s1 = run(&opts(&dir, false), &e);
    assert_eq!((s1.decoded, s1.cache_hits), (2, 0));
    let s2 = run(&opts(&dir, false), &e);
    assert_eq!((s2.decoded, s2.cache_hits), (0, 2));
    assert_eq!(
        s1.star_groups(90.0, SortKey::Path),
        s2.star_groups(90.0, SortKey::Path)
    );
    assert_eq!(s1.videos, s2.videos);
    assert_eq!(e.cache.as_ref().unwrap().stats().rows, 3);

    // A new mtime makes the row stale.
    let f = std::fs::OpenOptions::new()
        .write(true)
        .open(dir.join("c.mp4"))
        .unwrap();
    f.set_modified(std::time::SystemTime::now() + Duration::from_secs(3600))
        .unwrap();
    drop(f);
    let s3 = run(&opts(&dir, false), &e);
    assert_eq!((s3.decoded, s3.cache_hits), (1, 1));

    // use_cache off: no reads.
    let mut o = opts(&dir, false);
    o.use_cache = false;
    let s4 = run(&o, &e);
    assert_eq!((s4.decoded, s4.cache_hits), (2, 0));
}

#[test]
fn cancel_during_fingerprinting_is_prompt() {
    let tmp = TempDir::new("cancelfake");
    for i in 0..6u64 {
        fake_video(
            &tmp.path().join(format!("{i}.mp4")),
            999.0,
            i,
            0,
            i as usize,
        );
    }
    let cancel = CancelToken::new();
    let c2 = cancel.clone();
    let t = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(300));
        c2.cancel();
        Instant::now()
    });
    let r = scan_with(
        &opts(tmp.path(), false),
        &env(None, None),
        &Fake,
        &|_| {},
        &cancel,
    );
    let end = Instant::now();
    let at = t.join().unwrap();
    assert_eq!(r.unwrap_err(), ScanAbort::Cancelled);
    assert!(end - at < Duration::from_millis(1500));
}

#[test]
fn progress_phases_in_order() {
    let tmp = TempDir::new("phasefake");
    fake_video(&tmp.path().join("a.mp4"), 60.0, 1, 0, 10);
    fake_video(&tmp.path().join("b.mp4"), 60.0, 1, 0, 10);
    let phases = Mutex::new(Vec::<Phase>::new());
    let finder: Arc<dyn CutFinder> = Arc::new(FakeCut::new());
    scan_with(
        &opts(tmp.path(), true),
        &env(None, Some(finder)),
        &Fake,
        &|p| {
            let mut v = lock(&phases);
            if v.last() != Some(&p.phase) {
                v.push(p.phase);
            }
        },
        &CancelToken::new(),
    )
    .unwrap();
    assert_eq!(
        *lock(&phases),
        [
            Phase::Discovering,
            Phase::Hashing,
            Phase::Fingerprinting,
            Phase::Audio,
            Phase::Comparing
        ]
    );
}

#[test]
fn reporter_rates_and_eta() {
    let got = Mutex::new(Vec::<Progress>::new());
    let cb = |p: &Progress| lock(&got).push(p.clone());
    let rep = Reporter::new(&cb);
    rep.phase(Phase::Fingerprinting, 100);
    for _ in 0..50 {
        rep.update(|p| {
            p.done += 1;
            p.bytes_done += 1_000_000;
        });
    }
    rep.flush();
    let v = lock(&got);
    // The phase event and the flush always go out; the 50 fast updates give at most a few.
    assert!(v.len() <= 4, "{}", v.len());
    let last = v.last().unwrap();
    assert_eq!(last.done, 50);
    assert!(last.eta_secs.is_none(), "no ETA in the first 2 s");
    assert!(last.files_per_sec > 0.0);
}

#[test]
fn decode_weight_counts_1080p_units() {
    let m = |width, height| MediaInfo {
        duration: 1.0,
        width,
        height,
        rotation: 0,
        video_codec: String::new(),
        fps: 0.0,
        bit_rate: 0,
        has_audio: false,
        audio_codec: None,
        container: String::new(),
    };
    assert_eq!(decode_weight(&m(0, 0), 8), 1);
    assert_eq!(decode_weight(&m(640, 360), 8), 1);
    assert_eq!(decode_weight(&m(1920, 1080), 8), 1);
    assert_eq!(decode_weight(&m(1920, 1081), 8), 2);
    assert_eq!(decode_weight(&m(3840, 2160), 8), 4);
    assert_eq!(decode_weight(&m(7680, 4320), 8), 8);
    assert_eq!(decode_weight(&m(7680, 4320), 2), 2);
    assert_eq!(decode_budget(1), 2);
    assert_eq!(decode_budget(8), 4);
    assert_eq!(decode_budget(64), 8);
}

/// The fingerprints that the per-volume slots allow at once in a temporary folder.
fn slots_of(dir: &Path) -> usize {
    volume::concurrency(volume::classify(dir), cores())
}

#[test]
fn decode_units_never_exceed_the_budget() {
    let tmp = TempDir::new("budgetmix");
    sized_videos(tmp.path(), 6, 60.0, "3840x2160", 100);
    sized_videos(tmp.path(), 6, 60.0, "2560x1440", 200);
    sized_videos(tmp.path(), 8, 60.0, "1920x1080", 300);
    sized_videos(tmp.path(), 4, 60.0, "1280x720", 400);
    let m = Meter::new(Duration::from_millis(30));
    let s = scan_with(
        &opts(tmp.path(), false),
        &env(None, None),
        &m,
        &|_| {},
        &CancelToken::new(),
    )
    .unwrap();
    assert_eq!(s.decoded, 24);
    let st = lock(&m.st);
    assert!(st.max_units <= m.total, "{} > {}", st.max_units, m.total);
    assert_eq!((st.running, st.units), (0, 0));
}

#[test]
fn only_4k_runs_a_quarter_of_the_budget() {
    let tmp = TempDir::new("budget4k");
    sized_videos(tmp.path(), 12, 60.0, "3840x2160", 1);
    let m = Meter::new(Duration::from_millis(40));
    let s = scan_with(
        &opts(tmp.path(), false),
        &env(None, None),
        &m,
        &|_| {},
        &CancelToken::new(),
    )
    .unwrap();
    assert_eq!(s.decoded, 12);
    let limit = (m.total / 4).max(1);
    let st = lock(&m.st);
    assert!(st.max_running <= limit, "{} > {limit}", st.max_running);
    assert_eq!(st.max_running, limit, "the budget should still be used");
}

#[test]
fn only_1080p_runs_the_whole_budget() {
    let tmp = TempDir::new("budget1080");
    sized_videos(tmp.path(), 24, 60.0, "1920x1080", 1);
    let m = Meter::new(Duration::from_millis(60));
    let s = scan_with(
        &opts(tmp.path(), false),
        &env(None, None),
        &m,
        &|_| {},
        &CancelToken::new(),
    )
    .unwrap();
    assert_eq!(s.decoded, 24);
    let want = m.total.min(slots_of(tmp.path()));
    assert_eq!(lock(&m.st).max_running, want);
}

#[test]
fn cancel_while_jobs_wait_for_units_is_prompt() {
    // Each 4K fingerprint blocks until the cancel, so the other jobs wait for decode units.
    let tmp = TempDir::new("budgetcancel");
    sized_videos(tmp.path(), 10, 998.0, "3840x2160", 1);
    let m = Meter::new(Duration::ZERO);
    let cancel = CancelToken::new();
    let c2 = cancel.clone();
    let t = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(300));
        c2.cancel();
        Instant::now()
    });
    let r = scan_with(
        &opts(tmp.path(), false),
        &env(None, None),
        &m,
        &|_| {},
        &cancel,
    );
    let end = Instant::now();
    let at = t.join().unwrap();
    assert_eq!(r.unwrap_err(), ScanAbort::Cancelled);
    let started = lock(&m.st).started;
    assert!(
        started <= (m.total / 4).max(1),
        "{started} fingerprints started"
    );
    assert!(
        end - at < Duration::from_millis(250),
        "{} ms after the cancel",
        (end - at).as_millis()
    );
}

/// A cut finder that reports its own progress from 0, after the audio fingerprints.
struct StepCut;

impl CutFinder for StepCut {
    fn audio_fingerprint(
        &self,
        _path: &Path,
        media: &MediaInfo,
        _cancel: &CancelToken,
    ) -> Result<Option<AudioFp>, MediaError> {
        // Past the 100 ms rate limit, so a `done` > 0 of the fingerprints is emitted.
        std::thread::sleep(Duration::from_millis(120));
        Ok(Some(AudioFp {
            items: vec![1, 2, 3],
            item_secs: 0.124,
            span_secs: media.duration,
        }))
    }

    fn find_edges(
        &self,
        _videos: &[VideoRecord],
        _cancel: &CancelToken,
        progress: &(dyn Fn(u64, u64) + Sync),
    ) -> Vec<Edge> {
        // Each step waits past the 100 ms rate limit, so each one is emitted.
        for done in [0, 1, 2, 10] {
            std::thread::sleep(Duration::from_millis(120));
            progress(done, 10);
        }
        Vec::new()
    }
}

#[test]
fn audio_progress_never_goes_down_inside_a_phase() {
    let tmp = TempDir::new("stepcut");
    for i in 0..4u64 {
        fake_video(&tmp.path().join(format!("{i}.mp4")), 60.0, i + 1, 0, 1000);
    }
    let got = Mutex::new(Vec::<Progress>::new());
    scan_with(
        &opts(tmp.path(), true),
        &env(None, Some(Arc::new(StepCut))),
        &Fake,
        &|p| lock(&got).push(p.clone()),
        &CancelToken::new(),
    )
    .unwrap();
    let audio: Vec<Progress> = lock(&got)
        .iter()
        .filter(|p| p.phase == Phase::Audio)
        .cloned()
        .collect();
    assert!(
        audio.iter().any(|p| p.total == 4),
        "the fingerprint part of the phase"
    );
    assert!(
        audio.iter().any(|p| p.done == 10 && p.total == 10),
        "the finder ran"
    );
    // A drop in `done` is only a phase start: done, bytes and the rates all start from 0.
    for w in audio.windows(2) {
        if w[1].done < w[0].done {
            assert_eq!(
                (w[1].done, w[1].bytes_done, w[1].eta_secs),
                (0, 0, None),
                "{:?} after {:?}",
                w[1],
                w[0]
            );
        }
    }
}

#[test]
fn audio_cache_hit_touches_and_does_not_refingerprint() {
    let tmp = TempDir::new("audiotouch");
    let dir = tmp.path().join("v");
    std::fs::create_dir_all(&dir).unwrap();
    fake_video(&dir.join("a.mp4"), 60.0, 1, 0, 10);
    fake_video(&dir.join("b.mp4"), 40.0, 2, 0, 10);
    let finder = Arc::new(FakeCut::new());
    let cut: Arc<dyn CutFinder> = finder.clone();
    let e = env(
        Cache::open(&tmp.path().join("cache").join("c.sqlite")),
        Some(cut),
    );
    run(&opts(&dir, true), &e);
    assert_eq!(finder.audio_calls.load(Ordering::SeqCst), 2);
    let c = e.cache.as_ref().unwrap();
    let ka = cache::normalize(&dir.join("a.mp4"));
    let (blob, _) = c.audio_row(&ka).unwrap();
    c.set_audio_last_seen(&ka, 1);

    run(&opts(&dir, true), &e);
    assert_eq!(
        finder.audio_calls.load(Ordering::SeqCst),
        2,
        "a hit is not refingerprinted"
    );
    let (blob2, seen) = c.audio_row(&ka).unwrap();
    assert!(seen > 1, "{seen}");
    assert_eq!(blob2, blob);
}

#[test]
fn unreadable_exact_copies_form_a_group() {
    let tmp = TempDir::new("unreadable");
    let garbage: Vec<u8> = (0..5000u32).map(|i| (i * 7 + 3) as u8).collect();
    std::fs::write(tmp.path().join("bad_a.mp4"), &garbage).unwrap();
    std::fs::write(tmp.path().join("bad_b.mp4"), &garbage).unwrap();
    // The same size, other bytes: unreadable and unique.
    let mut other = garbage.clone();
    other[0] ^= 0xFF;
    std::fs::write(tmp.path().join("bad_c.mp4"), &other).unwrap();
    // Two real clips that match each other.
    fake_video(&tmp.path().join("real_1.mp4"), 60.0, 1, 0, 100);
    fake_video(&tmp.path().join("real_2.mp4"), 60.0, 1, 2, 100);

    let s = run(&opts(tmp.path(), false), &env(None, None));
    // All three unreadable files are errors; only the identical pair is in the records.
    assert_eq!(s.errors.len(), 3, "{:?}", s.errors);
    let names: Vec<String> = (0..s.videos.len() as u32).map(|i| name(&s, i)).collect();
    assert_eq!(
        names,
        ["bad_a.mp4", "bad_b.mp4", "real_1.mp4", "real_2.mp4"]
    );
    assert!(s.videos.iter().enumerate().all(|(i, v)| v.id as usize == i));
    assert!(!s.is_readable(0) && !s.is_readable(1));
    assert!(s.is_readable(2) && s.is_readable(3));
    assert_eq!(s.videos[0].media.duration, 0.0);
    assert_eq!(s.videos[0].media.width, 0);
    assert!(s.videos[0].media.video_codec.is_empty());
    // The unreadable pair is never compared with the real clips.
    for e in s.edges() {
        assert_eq!(e.a < 2, e.b < 2, "{e:?}");
    }

    let bad_group = |th: f32| {
        let gs = s.star_groups(th, SortKey::Path);
        let g = gs
            .iter()
            .find(|g| g.members.iter().any(|m| m.video == 0))
            .cloned()
            .expect("the unreadable pair is a group");
        let mut ids: Vec<u32> = g.members.iter().map(|m| m.video).collect();
        ids.sort_unstable();
        assert_eq!(ids, [0, 1]);
        assert_eq!(g.members[1].relation, MemberRelation::Exact);
        gs.len()
    };
    assert_eq!(bad_group(60.0), 2);
    // A regroup at 100 keeps the exact pair (the real pair is not exact).
    assert_eq!(bad_group(100.0), 1);
    assert_eq!(bad_group(60.0), 2);

    // Every keep rule keeps exactly one of the pair.
    for rule in dvf_logic::KeepRule::ALL {
        let del = s.autoselect(60.0, rule, None);
        let bad: Vec<u32> = del.iter().copied().filter(|&id| id < 2).collect();
        assert_eq!(bad.len(), 1, "{rule:?}: {del:?}");
    }
}
