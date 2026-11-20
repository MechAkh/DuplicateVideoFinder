//! The thumbnail sprites: made on demand with ffmpeg, cached as `thumbs\<key>.jpg`, LRU at 500 MB.
//!
//! - At most [`WORKERS`] sprite jobs run at a time.
//! - A request from the UI (high priority) goes ahead of the background fill (low priority).
//! - Two requests for the same file share one job.
//! - A new scan cancels the queue ([`ThumbService::cancel_all`]).
//!
//! The service deletes only its own `.jpg` files in its own folder.

use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::SystemTime;

use dvf_media::FfmpegTools;
use dvf_model::{CancelToken, FP_VERSION, MediaInfo};

/// The version of the sprite format; a change makes every cached sprite stale.
pub const SPRITE_VERSION: u32 = 1;
/// The most sprite jobs that run at the same time.
pub const WORKERS: usize = 3;
/// The cache folder is pruned to this size, the oldest mtime first.
pub const CACHE_LIMIT: u64 = 500 * 1024 * 1024;

/// The cache key: BLAKE3 of the normalised path (as dvf-core keys its cache), the size, the
/// mtime, `FP_VERSION` and `SPRITE_VERSION`, in hex.
pub fn thumb_key(norm_path: &str, size: u64, mtime_ns: i64) -> String {
    thumb_key_with(norm_path, size, mtime_ns, FP_VERSION, SPRITE_VERSION)
}

pub fn thumb_key_with(
    norm_path: &str,
    size: u64,
    mtime_ns: i64,
    fp_version: u32,
    sprite_version: u32,
) -> String {
    let mut h = blake3::Hasher::new();
    h.update(&(norm_path.len() as u64).to_le_bytes());
    h.update(norm_path.as_bytes());
    h.update(&size.to_le_bytes());
    h.update(&mtime_ns.to_le_bytes());
    h.update(&fp_version.to_le_bytes());
    h.update(&sprite_version.to_le_bytes());
    h.finalize().to_hex().to_string()
}

/// One sprite to make.
#[derive(Clone, Debug)]
pub struct SpriteSpec {
    pub src: PathBuf,
    pub size: u64,
    pub mtime_ns: i64,
    pub media: MediaInfo,
}

impl SpriteSpec {
    pub fn key(&self) -> String {
        thumb_key(
            &dvf_core::cache::normalize(&self.src),
            self.size,
            self.mtime_ns,
        )
    }
}

type JobResult = Result<PathBuf, String>;

pub struct Job {
    key: String,
    spec: SpriteSpec,
    out: PathBuf,
    cancel: CancelToken,
    done: Mutex<Option<JobResult>>,
    cv: Condvar,
}

impl Job {
    fn finish(&self, r: JobResult) {
        let mut d = self.done.lock().unwrap_or_else(|e| e.into_inner());
        if d.is_none() {
            *d = Some(r);
        }
        self.cv.notify_all();
    }

    /// Waits for the job and returns the sprite path.
    pub fn wait(&self) -> JobResult {
        let mut d = self.done.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            if let Some(r) = d.as_ref() {
                return r.clone();
            }
            d = self.cv.wait(d).unwrap_or_else(|e| e.into_inner());
        }
    }
}

/// The result of a request: a cached file, or a job to wait for.
pub enum Ticket {
    Ready(PathBuf),
    Pending(Arc<Job>),
}

impl Ticket {
    pub fn wait(self) -> JobResult {
        match self {
            Ticket::Ready(p) => Ok(p),
            Ticket::Pending(j) => j.wait(),
        }
    }
}

#[derive(Default)]
struct Queue {
    jobs: HashMap<String, Arc<Job>>,
    high: VecDeque<Arc<Job>>,
    low: VecDeque<Arc<Job>>,
    running: usize,
    made_since_prune: usize,
    workers_started: bool,
}

struct Inner {
    dir: PathBuf,
    tools: Mutex<Option<FfmpegTools>>,
    q: Mutex<Queue>,
    cv: Condvar,
    prune_lock: Mutex<()>,
}

/// The sprite maker and cache. Clones share the same service.
#[derive(Clone)]
pub struct ThumbService(Arc<Inner>);

impl ThumbService {
    /// A service with its cache in `dir`. The workers start on the first job.
    pub fn new(dir: PathBuf, tools: Option<FfmpegTools>) -> ThumbService {
        ThumbService(Arc::new(Inner {
            dir,
            tools: Mutex::new(tools),
            q: Mutex::new(Queue::default()),
            cv: Condvar::new(),
            prune_lock: Mutex::new(()),
        }))
    }

    /// A service whose workers never start, so jobs stay queued (for the tests).
    #[cfg(test)]
    fn without_workers(dir: PathBuf) -> ThumbService {
        let s = ThumbService::new(dir, None);
        s.lock().workers_started = true;
        s
    }

    pub fn dir(&self) -> &Path {
        &self.0.dir
    }

    pub fn set_tools(&self, tools: Option<FfmpegTools>) {
        *self.0.tools.lock().unwrap_or_else(|e| e.into_inner()) = tools;
    }

    fn lock(&self) -> MutexGuard<'_, Queue> {
        self.0.q.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn path_for(&self, key: &str) -> PathBuf {
        self.0.dir.join(format!("{key}.jpg"))
    }

    /// A UI request: a cached sprite at once (its mtime is updated, for the LRU), else a
    /// high-priority job, shared with any job for the same file.
    pub fn request(&self, spec: SpriteSpec) -> Ticket {
        let key = spec.key();
        let out = self.path_for(&key);
        if out.is_file() {
            touch(&out);
            return Ticket::Ready(out);
        }
        let mut q = self.lock();
        if let Some(job) = q.jobs.get(&key).cloned() {
            // A queued background job moves to the front.
            if let Some(pos) = q.low.iter().position(|j| Arc::ptr_eq(j, &job)) {
                q.low.remove(pos);
                q.high.push_back(Arc::clone(&job));
                self.0.cv.notify_one();
            }
            return Ticket::Pending(job);
        }
        let job = self.new_job(&mut q, key, spec, out);
        q.high.push_back(Arc::clone(&job));
        drop(q);
        self.0.cv.notify_one();
        Ticket::Pending(job)
    }

    /// The background fill: queues the sprites that are not cached, in this order, behind
    /// every UI request.
    pub fn fill(&self, specs: Vec<SpriteSpec>) {
        let mut added = false;
        for spec in specs {
            let key = spec.key();
            let out = self.path_for(&key);
            if out.is_file() {
                continue;
            }
            let mut q = self.lock();
            if q.jobs.contains_key(&key) {
                continue;
            }
            let job = self.new_job(&mut q, key, spec, out);
            q.low.push_back(job);
            added = true;
        }
        if added {
            self.0.cv.notify_all();
        }
    }

    fn new_job(&self, q: &mut Queue, key: String, spec: SpriteSpec, out: PathBuf) -> Arc<Job> {
        let job = Arc::new(Job {
            key: key.clone(),
            spec,
            out,
            cancel: CancelToken::new(),
            done: Mutex::new(None),
            cv: Condvar::new(),
        });
        q.jobs.insert(key, Arc::clone(&job));
        if !q.workers_started {
            q.workers_started = true;
            for i in 0..WORKERS {
                let me = self.clone();
                let _ = std::thread::Builder::new()
                    .name(format!("dvf-thumb-{i}"))
                    .spawn(move || me.worker());
            }
        }
        job
    }

    /// Cancels every queued and running job (a new scan). Waiters get an error.
    pub fn cancel_all(&self) {
        let (queued, running): (Vec<Arc<Job>>, Vec<Arc<Job>>) = {
            let mut guard = self.lock();
            let q = &mut *guard;
            let queued: Vec<Arc<Job>> = q.high.drain(..).chain(q.low.drain(..)).collect();
            let all: Vec<Arc<Job>> = q.jobs.drain().map(|(_, j)| j).collect();
            let running = all
                .into_iter()
                .filter(|j| !queued.iter().any(|x| Arc::ptr_eq(x, j)))
                .collect();
            (queued, running)
        };
        for j in queued {
            j.finish(Err("cancelled".into()));
        }
        for j in running {
            j.cancel.cancel();
        }
    }

    /// The number of queued jobs (for the tests).
    pub fn queued(&self) -> usize {
        let q = self.lock();
        q.high.len() + q.low.len()
    }

    fn worker(&self) {
        loop {
            let job = {
                let mut q = self.lock();
                loop {
                    if let Some(j) = q.high.pop_front().or_else(|| q.low.pop_front()) {
                        q.running += 1;
                        break j;
                    }
                    q = self.0.cv.wait(q).unwrap_or_else(|e| e.into_inner());
                }
            };
            let result = self.make(&job);
            let prune = {
                let mut q = self.lock();
                q.running -= 1;
                if q.jobs.get(&job.key).is_some_and(|j| Arc::ptr_eq(j, &job)) {
                    q.jobs.remove(&job.key);
                }
                if result.is_ok() {
                    q.made_since_prune += 1;
                }
                let idle = q.high.is_empty() && q.low.is_empty() && q.running == 0;
                if idle && q.made_since_prune > 0 {
                    q.made_since_prune = 0;
                    true
                } else {
                    false
                }
            };
            job.finish(result);
            if prune {
                self.prune();
            }
        }
    }

    fn make(&self, job: &Job) -> JobResult {
        if job.cancel.is_cancelled() {
            return Err("cancelled".into());
        }
        let tools = self
            .0
            .tools
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
            .ok_or_else(|| "ffmpeg was not found".to_string())?;
        std::fs::create_dir_all(&self.0.dir).map_err(|e| e.to_string())?;
        dvf_media::write_sprite(
            &tools,
            &job.spec.src,
            &job.spec.media,
            &job.out,
            &job.cancel,
        )
        .map_err(|e| e.to_string())?;
        if job.out.is_file() {
            Ok(job.out.clone())
        } else {
            Err("the sprite was not written".into())
        }
    }

    /// Prunes the cache folder to [`CACHE_LIMIT`].
    pub fn prune(&self) {
        let _g = self.0.prune_lock.lock().unwrap_or_else(|e| e.into_inner());
        prune_dir(&self.0.dir, CACHE_LIMIT);
    }
}

/// Sets the file's mtime to now (the LRU order). Errors are ignored.
pub fn touch(p: &Path) {
    if let Ok(f) = std::fs::File::options().write(true).open(p) {
        let _ = f.set_modified(SystemTime::now());
    }
}

/// Deletes the oldest `.jpg` files in `dir` (by mtime) until the `.jpg` files total at most
/// `limit` bytes. Only plain `.jpg` files directly in `dir` are ever deleted. Returns the
/// number of deleted files.
pub fn prune_dir(dir: &Path, limit: u64) -> usize {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return 0;
    };
    let mut files: Vec<(SystemTime, u64, PathBuf)> = rd
        .filter_map(Result::ok)
        .filter_map(|e| {
            let p = e.path();
            let is_jpg = p.extension().is_some_and(|x| x.eq_ignore_ascii_case("jpg"));
            let md = e.metadata().ok()?;
            (is_jpg && md.is_file())
                .then(|| (md.modified().unwrap_or(SystemTime::UNIX_EPOCH), md.len(), p))
        })
        .collect();
    let mut total: u64 = files.iter().map(|f| f.1).sum();
    if total <= limit {
        return 0;
    }
    files.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.2.cmp(&b.2)));
    let mut deleted = 0;
    for (_, len, p) in files {
        if total <= limit {
            break;
        }
        if std::fs::remove_file(&p).is_ok() {
            total -= len;
            deleted += 1;
        }
    }
    deleted
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::TempDir;
    use std::time::Duration;

    #[test]
    fn thumb_cache_key_stable() {
        let k = thumb_key(r"c:\videos\a b.mp4", 1000, 123_456_789);
        assert_eq!(k, thumb_key(r"c:\videos\a b.mp4", 1000, 123_456_789));
        assert_eq!(k.len(), 64);
        assert!(k.chars().all(|c| c.is_ascii_hexdigit()));
        assert_ne!(k, thumb_key(r"c:\videos\a b.mp4", 1001, 123_456_789));
        assert_ne!(k, thumb_key(r"c:\videos\a b.mp4", 1000, 123_456_790));
        assert_ne!(k, thumb_key(r"c:\videos\a c.mp4", 1000, 123_456_789));
        assert_ne!(
            k,
            thumb_key_with(
                r"c:\videos\a b.mp4",
                1000,
                123_456_789,
                FP_VERSION + 1,
                SPRITE_VERSION
            )
        );
        assert_ne!(
            k,
            thumb_key_with(
                r"c:\videos\a b.mp4",
                1000,
                123_456_789,
                FP_VERSION,
                SPRITE_VERSION + 1
            )
        );
    }

    #[test]
    fn prune_deletes_oldest_jpg_only() {
        let d = TempDir::new("prune");
        let now = SystemTime::now();
        for (i, name) in ["a.jpg", "b.jpg", "c.jpg"].iter().enumerate() {
            let p = d.path().join(name);
            std::fs::write(&p, vec![0u8; 100]).unwrap();
            let f = std::fs::File::options().write(true).open(&p).unwrap();
            f.set_modified(now - Duration::from_secs(100 - i as u64 * 10))
                .unwrap();
        }
        std::fs::write(d.path().join("keep.txt"), vec![0u8; 1000]).unwrap();
        std::fs::write(d.path().join("x.jpg.tmp"), vec![0u8; 1000]).unwrap();
        assert_eq!(prune_dir(d.path(), 1000), 0);
        assert_eq!(prune_dir(d.path(), 150), 2);
        assert!(!d.path().join("a.jpg").exists());
        assert!(!d.path().join("b.jpg").exists());
        assert!(d.path().join("c.jpg").exists());
        assert!(d.path().join("keep.txt").exists());
        assert!(d.path().join("x.jpg.tmp").exists());
    }

    fn spec(path: &Path) -> SpriteSpec {
        SpriteSpec {
            src: path.to_path_buf(),
            size: 1,
            mtime_ns: 1,
            media: crate::testutil::media(),
        }
    }

    #[test]
    fn same_file_shares_one_job_and_cancel_releases_waiters() {
        let d = TempDir::new("share");
        let svc = ThumbService::without_workers(d.path().join("thumbs"));
        let src = d.path().join("v.mp4");
        // A background job first; the UI request for the same file moves it to the front.
        svc.fill(vec![spec(&src), spec(&d.path().join("w.mp4"))]);
        assert_eq!(svc.queued(), 2);
        let a = svc.request(spec(&src));
        let b = svc.request(spec(&src));
        match (&a, &b) {
            (Ticket::Pending(x), Ticket::Pending(y)) => assert!(Arc::ptr_eq(x, y)),
            _ => panic!("expected pending jobs"),
        }
        {
            let q = svc.lock();
            assert_eq!((q.high.len(), q.low.len()), (1, 1));
        }
        svc.cancel_all();
        assert_eq!(svc.queued(), 0);
        assert_eq!(a.wait(), Err("cancelled".to_string()));
        assert_eq!(b.wait(), Err("cancelled".to_string()));
    }

    #[test]
    fn job_without_ffmpeg_fails() {
        let d = TempDir::new("noff");
        let svc = ThumbService::new(d.path().join("thumbs"), None);
        let r = svc.request(spec(&d.path().join("v.mp4"))).wait();
        assert_eq!(r, Err("ffmpeg was not found".to_string()));
    }

    #[test]
    fn cached_sprite_is_ready_and_touched() {
        let d = TempDir::new("ready");
        let svc = ThumbService::new(d.path().to_path_buf(), None);
        let s = spec(&d.path().join("v.mp4"));
        let out = d.path().join(format!("{}.jpg", s.key()));
        std::fs::write(&out, b"jpg").unwrap();
        let old = SystemTime::now() - Duration::from_secs(3600);
        std::fs::File::options()
            .write(true)
            .open(&out)
            .unwrap()
            .set_modified(old)
            .unwrap();
        match svc.request(s) {
            Ticket::Ready(p) => assert_eq!(p, out),
            Ticket::Pending(_) => panic!("expected a cache hit"),
        }
        let m = std::fs::metadata(&out).unwrap().modified().unwrap();
        assert!(m > old + Duration::from_secs(1800));
    }
}
