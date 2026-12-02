//! Integration tests with the real ffmpeg and the generated clip set. Each test copies the
//! clips it needs into its own temp folder. When ffmpeg is not found, a test prints
//! `SKIP: ffmpeg not found` and passes. Run the suite under the window guard.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime};

use dvf_core::cache::Cache;
use dvf_core::{ScanAbort, ScanEnv, ScanOptions, Session, scan};
use dvf_logic::settings::SortKey;
use dvf_media::testclips::{self, StandardSet};
use dvf_media::{FfmpegTools, locate, runner};
use dvf_model::{CancelToken, MemberRelation, Phase};

struct Clips {
    tools: FfmpegTools,
    set: StandardSet,
}

fn clips() -> Option<&'static Clips> {
    static CLIPS: OnceLock<Option<Clips>> = OnceLock::new();
    let c = CLIPS
        .get_or_init(|| {
            let tools = locate(None).ok()?;
            let set = testclips::standard_set(&tools, &testclips::default_dir())
                .expect("the standard clip set");
            Some(Clips { tools, set })
        })
        .as_ref();
    if c.is_none() {
        println!("SKIP: ffmpeg not found");
    }
    c
}

/// A temp folder, removed on drop.
struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> TempDir {
        static N: AtomicU32 = AtomicU32::new(0);
        let p = std::env::temp_dir().join(format!(
            "dvf-core-it-{tag}-{}-{}",
            std::process::id(),
            N.fetch_add(1, Ordering::SeqCst)
        ));
        let _ = std::fs::remove_dir_all(&p);
        std::fs::create_dir_all(&p).unwrap();
        TempDir(p)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn copy(src: &Path, dst: &Path) {
    if let Some(d) = dst.parent() {
        std::fs::create_dir_all(d).unwrap();
    }
    std::fs::copy(src, dst).unwrap();
}

fn env(c: &Clips, cache: Option<Cache>) -> ScanEnv {
    ScanEnv {
        tools: c.tools.clone(),
        cache,
        cut: None,
    }
}

fn opts(dir: &Path) -> ScanOptions {
    ScanOptions {
        folders: vec![dir.to_path_buf()],
        recursive: true,
        use_cache: true,
        find_cut_copies: false,
    }
}

fn run(o: &ScanOptions, e: &ScanEnv) -> Session {
    scan(o, e, &|_| {}, &CancelToken::new()).expect("scan")
}

fn file_name(s: &Session, id: u32) -> String {
    let p = &s.videos[id as usize].file.path;
    p.file_name().unwrap().to_string_lossy().into_owned()
}

/// Every group as (reference name, [(member name, relation, similarity)]).
/// (member name, relation, similarity).
type Shown = (String, MemberRelation, f32);

fn describe(s: &Session, threshold: f32) -> Vec<(String, Vec<Shown>)> {
    s.star_groups(threshold, SortKey::Path)
        .iter()
        .map(|g| {
            (
                file_name(s, g.reference),
                g.members
                    .iter()
                    .skip(1)
                    .map(|m| (file_name(s, m.video), m.relation, m.similarity))
                    .collect(),
            )
        })
        .collect()
}

#[test]
fn exact_copies_fingerprinted_once() {
    let Some(c) = clips() else { return };
    let tmp = TempDir::new("exact");
    copy(&c.set.original, &tmp.path().join("a.mp4"));
    copy(&c.set.original, &tmp.path().join("b.mp4"));
    copy(&c.set.original, &tmp.path().join("sub").join("c.mp4"));
    copy(&c.set.reencode_crf30, &tmp.path().join("d.mp4"));
    let s = run(&opts(tmp.path()), &env(c, None));
    assert_eq!(s.decoded, 2, "the identical set is fingerprinted once");
    assert_eq!(s.videos.len(), 4);
    let g = describe(&s, 90.0);
    assert_eq!(g.len(), 1, "{g:?}");
    let exact = g[0]
        .1
        .iter()
        .filter(|m| m.1 == MemberRelation::Exact)
        .count();
    let similar = g[0]
        .1
        .iter()
        .filter(|m| m.1 == MemberRelation::Similar)
        .count();
    assert_eq!((exact, similar), (2, 1), "{g:?}");
}

#[test]
fn cache_hit_skips_decode_and_stale_row_is_ignored() {
    let Some(c) = clips() else { return };
    let tmp = TempDir::new("cache");
    let dir = tmp.path().join("videos");
    copy(&c.set.original, &dir.join("a.mp4"));
    copy(&c.set.resize_480, &dir.join("b.mp4"));
    let e = env(
        c,
        Cache::open(&tmp.path().join("cache").join("cache.sqlite")),
    );
    assert!(e.cache.is_some());

    let s1 = run(&opts(&dir), &e);
    assert_eq!((s1.decoded, s1.cache_hits), (2, 0));
    let s2 = run(&opts(&dir), &e);
    assert_eq!((s2.decoded, s2.cache_hits), (0, 2));
    assert_eq!(s1.videos, s2.videos);
    assert_eq!(describe(&s1, 90.0), describe(&s2, 90.0));
    assert_eq!(describe(&s2, 90.0).len(), 1);

    // A touch of the mtime: that file is decoded again.
    let f = std::fs::OpenOptions::new()
        .write(true)
        .open(dir.join("b.mp4"))
        .unwrap();
    f.set_modified(SystemTime::now() + Duration::from_secs(60))
        .unwrap();
    drop(f);
    let s3 = run(&opts(&dir), &e);
    assert_eq!((s3.decoded, s3.cache_hits), (1, 1));
}

#[test]
fn broken_cache_file_degrades_silently() {
    let Some(c) = clips() else { return };
    let tmp = TempDir::new("brokencache");
    let dir = tmp.path().join("videos");
    copy(&c.set.original, &dir.join("a.mp4"));
    copy(&c.set.remux_mkv, &dir.join("b.mkv"));
    let db = tmp.path().join("cache.sqlite");
    let mut x = 0x2545_F491_4F6C_DD1Du64;
    let junk: Vec<u8> = (0..64 * 1024)
        .map(|_| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            x as u8
        })
        .collect();
    std::fs::write(&db, &junk).unwrap();
    let e = env(c, Cache::open(&db));
    let s = run(&opts(&dir), &e);
    assert!(s.errors.is_empty(), "{:?}", s.errors);
    assert_eq!(describe(&s, 90.0).len(), 1);
    // A second scan works too.
    let s2 = run(&opts(&dir), &e);
    assert_eq!(describe(&s2, 90.0).len(), 1);
}

/// Denies the listing of a folder to Everyone (icacls, through the windowless runner), and
/// takes the deny entry away again on drop.
struct Denied(PathBuf);

fn icacls(args: &[&std::ffi::OsStr]) -> bool {
    let exe = PathBuf::from(std::env::var_os("SystemRoot").unwrap_or_else(|| "C:\\Windows".into()))
        .join("System32")
        .join("icacls.exe");
    let args: Vec<OsString> = args.iter().map(|a| a.to_os_string()).collect();
    runner::run_capture(&exe, &args, Duration::from_secs(20), &CancelToken::new()).is_ok()
}

impl Denied {
    fn new(dir: &Path) -> Option<Denied> {
        icacls(&[
            dir.as_os_str(),
            "/deny".as_ref(),
            "*S-1-1-0:(OI)(CI)(RD)".as_ref(),
        ])
        .then(|| Denied(dir.to_path_buf()))
    }
}

impl Drop for Denied {
    fn drop(&mut self) {
        icacls(&[
            self.0.as_os_str(),
            "/remove:d".as_ref(),
            "*S-1-1-0".as_ref(),
        ]);
    }
}

#[test]
fn junk_and_denied_folders_become_errors() {
    let Some(c) = clips() else { return };
    let tmp = TempDir::new("junk");
    let dir = tmp.path();
    copy(&c.set.original, &dir.join("a.mp4"));
    copy(&c.set.remux_mkv, &dir.join("b.mkv"));
    std::fs::write(dir.join("empty.mp4"), b"").unwrap();
    std::fs::write(dir.join("text.mkv"), b"this is not a video, only text\r\n").unwrap();
    copy(&c.set.truncated, &dir.join("truncated.mp4"));
    let locked = dir.join("locked");
    copy(&c.set.unrelated, &locked.join("inside.mp4"));
    let denied = Denied::new(&locked);
    if denied.is_none() {
        println!("NOTE: icacls failed; the denied-folder part is not checked");
    }

    let s = run(&opts(dir), &env(c, None));
    let names: Vec<String> = s
        .errors
        .iter()
        .map(|e| e.path.file_name().unwrap().to_string_lossy().into_owned())
        .collect();
    for n in ["empty.mp4", "text.mkv", "truncated.mp4"] {
        assert!(names.iter().any(|x| x == n), "{n} not in {names:?}");
    }
    if denied.is_some() {
        assert!(
            s.errors
                .iter()
                .any(|e| e.path == locked && e.kind == dvf_model::ErrorKind::Io),
            "{:?}",
            s.errors
        );
    }
    let g = describe(&s, 90.0);
    assert_eq!(g.len(), 1, "{g:?}");
    assert_eq!(g[0].1.len(), 1);
    drop(denied);
}

#[test]
fn cancel_mid_scan_returns_promptly() {
    let Some(c) = clips() else { return };
    let tmp = TempDir::new("cancel");
    let set = &c.set;
    for (i, p) in [
        &set.original,
        &set.reencode_crf30,
        &set.resize_480,
        &set.remux_webm,
        &set.letterbox,
        &set.rotated_physical,
        &set.unrelated,
        &set.black_heavy_unrelated,
        &set.remux_mkv,
        &set.remux_mov,
        &set.remux_avi,
        &set.rotated_flag,
    ]
    .iter()
    .enumerate()
    {
        let ext = p.extension().unwrap().to_string_lossy().into_owned();
        copy(p, &tmp.path().join(format!("{i:02}.{ext}")));
    }
    let cancel = CancelToken::new();
    let fingerprinting_since: Mutex<Option<Instant>> = Mutex::new(None);
    let cancelled_at: Mutex<Option<Instant>> = Mutex::new(None);
    let r = scan(
        &opts(tmp.path()),
        &env(c, None),
        &|p| {
            if p.phase != Phase::Fingerprinting {
                return;
            }
            let mut since = fingerprinting_since.lock().unwrap();
            let t0 = *since.get_or_insert_with(Instant::now);
            if t0.elapsed() >= Duration::from_millis(400) && !cancel.is_cancelled() {
                *cancelled_at.lock().unwrap() = Some(Instant::now());
                cancel.cancel();
            }
        },
        &cancel,
    );
    let end = Instant::now();
    let at = cancelled_at
        .lock()
        .unwrap()
        .expect("the scan reached the fingerprinting phase");
    assert_eq!(r.unwrap_err(), ScanAbort::Cancelled);
    let took = end - at;
    println!("returned {took:?} after the cancel");
    assert!(took <= Duration::from_millis(1500), "{took:?}");
}

#[test]
fn standard_set_groups() {
    let Some(c) = clips() else { return };
    let tmp = TempDir::new("standard");
    for p in std::fs::read_dir(&c.set.dir).unwrap() {
        let p = p.unwrap().path();
        if p.is_file() {
            copy(&p, &tmp.path().join(p.file_name().unwrap()));
        }
    }
    let s = run(&opts(tmp.path()), &env(c, None));
    let g = describe(&s, 90.0);
    for (r, m) in &g {
        println!("group {r}");
        for x in m {
            println!("    {:?} {:.1} {}", x.1, x.2, x.0);
        }
    }
    for e in &s.errors {
        println!("error {}: {:?} {}", e.path.display(), e.kind, e.message);
    }
    let mut errs: Vec<String> = s
        .errors
        .iter()
        .map(|e| e.path.file_name().unwrap().to_string_lossy().into_owned())
        .collect();
    errs.sort();
    assert_eq!(errs, ["corrupt.mp4", "truncated.mp4"]);

    // The whole result at 90: the original with its copies, the two rotations, and nothing else
    // (so the two unrelated clips are in no group).
    let mut groups: Vec<Vec<String>> = g
        .iter()
        .map(|(r, m)| {
            let mut v: Vec<String> = std::iter::once(r.clone())
                .chain(m.iter().map(|x| x.0.clone()))
                .collect();
            v.sort();
            v
        })
        .collect();
    groups.sort();
    let want: Vec<Vec<&str>> = vec![
        vec![
            "letterbox.mp4",
            "original.mp4",
            "reencode_crf30.mp4",
            "remux.avi",
            "remux.mkv",
            "remux.mov",
            "remux.webm",
            "resize_480.mp4",
        ],
        vec!["rotated_flag.mp4", "rotated_physical.mp4"],
    ];
    assert_eq!(groups, want);
}
