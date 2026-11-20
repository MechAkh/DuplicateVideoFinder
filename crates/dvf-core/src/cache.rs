//! The fingerprint cache (spec §6.9): SQLite, WAL, one writer.
//!
//! Every SQLite failure is logged at debug level and becomes a no-op: a broken cache only
//! removes the speed-up, it never stops a scan.

use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use dvf_model::{AudioFp, FP_VERSION, MediaInfo, VisualFp};
use rusqlite::{Connection, OptionalExtension, params};

use crate::exact::Hash32;

/// The cache keeps at most this many rows in each table, the most recently seen.
pub const MAX_ROWS: u64 = 100_000;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CacheStats {
    pub rows: u64,
    pub bytes: u64,
}

pub struct Cache {
    path: PathBuf,
    conn: Mutex<Connection>,
}

/// The validity key of one file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Key {
    pub key: String,
    pub size: u64,
    pub mtime_ns: i64,
}

/// One cached file. Any field may be unknown.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Row {
    pub media: Option<MediaInfo>,
    pub visual: Option<VisualFp>,
    pub quick: Option<Hash32>,
    pub full: Option<Hash32>,
}

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS files (
    key TEXT PRIMARY KEY NOT NULL,
    size INTEGER NOT NULL,
    mtime_ns INTEGER NOT NULL,
    fp_version INTEGER NOT NULL,
    media TEXT,
    visual TEXT,
    quick BLOB,
    full BLOB,
    last_seen INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS files_last_seen ON files(last_seen);
CREATE TABLE IF NOT EXISTS audio (
    key TEXT PRIMARY KEY NOT NULL,
    size INTEGER NOT NULL,
    mtime_ns INTEGER NOT NULL,
    fp_version INTEGER NOT NULL,
    items BLOB NOT NULL,
    item_secs REAL NOT NULL,
    span_secs REAL NOT NULL,
    last_seen INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS audio_last_seen ON audio(last_seen);
";

fn now_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

fn logged<T>(what: &str, r: rusqlite::Result<T>) -> Option<T> {
    match r {
        Ok(v) => Some(v),
        Err(e) => {
            log::debug!("cache: {what}: {e}");
            None
        }
    }
}

fn hash_of(b: Option<Vec<u8>>) -> Option<Hash32> {
    b.and_then(|v| <Hash32>::try_from(v.as_slice()).ok())
}

/// The cache key of a file: its canonical path without the `\\?\` prefix, in lower case.
pub fn normalize(path: &Path) -> String {
    let p = std::fs::canonicalize(path)
        .or_else(|_| std::path::absolute(path))
        .unwrap_or_else(|_| path.to_path_buf());
    let s = p.to_string_lossy();
    let s = if let Some(rest) = s.strip_prefix(r"\\?\UNC\") {
        format!(r"\\{rest}")
    } else if let Some(rest) = s.strip_prefix(r"\\?\") {
        rest.to_string()
    } else {
        s.into_owned()
    };
    s.to_lowercase()
}

/// True for the errors that mean "this file is not a usable database": the only
/// ones that make [`Cache::open`] set the file aside and start a new one.
fn is_corrupt(e: &rusqlite::Error) -> bool {
    matches!(
        e.sqlite_error_code(),
        Some(rusqlite::ErrorCode::NotADatabase | rusqlite::ErrorCode::DatabaseCorrupt)
    )
}

/// `path` with `suffix` appended to its file name.
fn with_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut s = path.as_os_str().to_owned();
    s.push(suffix);
    PathBuf::from(s)
}

/// Renames the cache file and its `-wal` and `-shm` side files to `<name>.corrupt`,
/// replacing older ones. A `.corrupt` copy of a side file that is not there now is
/// removed, so the set aside files always belong together. False when the main
/// file cannot be renamed.
fn set_aside(path: &Path) -> bool {
    for side in ["-wal", "-shm"] {
        let from = with_suffix(path, side);
        let to = with_suffix(&from, ".corrupt");
        if from.exists() {
            if let Err(e) = std::fs::rename(&from, &to) {
                log::debug!("cache: set aside {}: {e}", from.display());
            }
        } else {
            let _ = std::fs::remove_file(&to);
        }
    }
    let to = with_suffix(path, ".corrupt");
    match std::fs::rename(path, &to) {
        Ok(()) => true,
        Err(e) => {
            log::debug!("cache: set aside {}: {e}", path.display());
            false
        }
    }
}

/// True when the file has bytes but not the SQLite header. SQLite itself would say
/// "not a database", but its failed open already deletes the `-wal` and `-shm` side
/// files, so this check runs first to set them aside too. A file that cannot be read
/// here is left to SQLite.
fn has_foreign_header(path: &Path) -> bool {
    use std::io::Read;
    let Ok(mut f) = std::fs::File::open(path) else {
        return false;
    };
    let mut head = [0u8; 16];
    let mut n = 0;
    while n < head.len() {
        match f.read(&mut head[n..]) {
            Ok(0) => break,
            Ok(k) => n += k,
            Err(_) => return false,
        }
    }
    n > 0 && head[..n] != b"SQLite format 3\0"[..]
}

/// Opens the connection and reads the schema. The error is kept, so that the caller
/// can tell a corrupt file from any other failure.
fn try_open(path: &Path) -> rusqlite::Result<Connection> {
    let conn = Connection::open(path)?;
    conn.busy_timeout(Duration::from_secs(5))?;
    // The first statement that reads the file finds a file that is not a database.
    conn.query_row("PRAGMA journal_mode=WAL", [], |r| r.get::<_, String>(0))?;
    conn.execute_batch("PRAGMA synchronous=NORMAL")?;
    conn.execute_batch(SCHEMA)?;
    Ok(conn)
}

impl Cache {
    /// Opens or creates the cache. A file that is not a database, or is corrupt, is
    /// renamed to `<name>.corrupt` (with its side files) and a new cache is made. Any
    /// other failure (locked, no permission) gives None and leaves the file as it is.
    pub fn open(path: &Path) -> Option<Cache> {
        if let Some(dir) = path.parent()
            && !dir.as_os_str().is_empty()
            && let Err(e) = std::fs::create_dir_all(dir)
        {
            log::debug!("cache: create {}: {e}", dir.display());
            return None;
        }
        if has_foreign_header(path) {
            log::debug!(
                "cache: {} is not a database; it is set aside",
                path.display()
            );
            if !set_aside(path) {
                return None;
            }
        }
        let conn = match try_open(path) {
            Ok(c) => c,
            Err(e) if is_corrupt(&e) => {
                log::debug!("cache: open: {e}; the file is set aside");
                // The failed connection is dropped inside try_open, so the file is closed.
                if !set_aside(path) {
                    return None;
                }
                logged("open after set aside", try_open(path))?
            }
            Err(e) => {
                log::debug!("cache: open: {e}");
                return None;
            }
        };
        Some(Cache {
            path: path.to_path_buf(),
            conn: Mutex::new(conn),
        })
    }

    fn lock(&self) -> MutexGuard<'_, Connection> {
        self.conn.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Removes every row. Returns the stats after the clear.
    pub fn clear(&self) -> CacheStats {
        {
            let conn = self.lock();
            logged(
                "clear",
                conn.execute_batch("DELETE FROM files; DELETE FROM audio;"),
            );
            logged("vacuum", conn.execute_batch("VACUUM"));
            logged(
                "checkpoint",
                conn.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(())),
            );
        }
        self.stats()
    }

    /// The number of cached files and the size of the database files.
    pub fn stats(&self) -> CacheStats {
        let rows = {
            let conn = self.lock();
            logged(
                "count",
                conn.query_row("SELECT COUNT(*) FROM files", [], |r| r.get::<_, i64>(0)),
            )
            .unwrap_or(0)
            .max(0) as u64
        };
        let mut bytes = 0;
        for suffix in ["", "-wal"] {
            let mut p = self.path.clone().into_os_string();
            p.push(suffix);
            bytes += std::fs::metadata(&p).map(|m| m.len()).unwrap_or(0);
        }
        CacheStats { rows, bytes }
    }

    /// The current row of each key: the size, the mtime and FP_VERSION must all match.
    pub(crate) fn load(&self, keys: &[Key]) -> Vec<Option<Row>> {
        let conn = self.lock();
        let mut out = vec![None; keys.len()];
        let Some(mut st) = logged(
            "prepare load",
            conn.prepare_cached(
                "SELECT media, visual, quick, full FROM files
                 WHERE key = ?1 AND size = ?2 AND mtime_ns = ?3 AND fp_version = ?4",
            ),
        ) else {
            return out;
        };
        for (slot, k) in out.iter_mut().zip(keys) {
            let r = st
                .query_row(params![k.key, k.size as i64, k.mtime_ns, FP_VERSION], |r| {
                    Ok((
                        r.get::<_, Option<String>>(0)?,
                        r.get::<_, Option<String>>(1)?,
                        r.get::<_, Option<Vec<u8>>>(2)?,
                        r.get::<_, Option<Vec<u8>>>(3)?,
                    ))
                })
                .optional();
            if let Some(Some((media, visual, quick, full))) = logged("load", r) {
                *slot = Some(Row {
                    media: media.and_then(|s| serde_json::from_str(&s).ok()),
                    visual: visual.and_then(|s| serde_json::from_str(&s).ok()),
                    quick: hash_of(quick),
                    full: hash_of(full),
                });
            }
        }
        out
    }

    /// Writes the rows in one transaction, with `last_seen` = now.
    pub(crate) fn store(&self, rows: &[(Key, Row)]) {
        if rows.is_empty() {
            return;
        }
        let mut conn = self.lock();
        let Some(tx) = logged("begin", conn.transaction()) else {
            return;
        };
        {
            let Some(mut st) = logged(
                "prepare store",
                tx.prepare_cached(
                    "INSERT OR REPLACE INTO files
                     (key, size, mtime_ns, fp_version, media, visual, quick, full, last_seen)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
                ),
            ) else {
                return;
            };
            let now = now_secs();
            for (k, r) in rows {
                let media = r.media.as_ref().and_then(|m| serde_json::to_string(m).ok());
                let visual = r
                    .visual
                    .as_ref()
                    .and_then(|v| serde_json::to_string(v).ok());
                logged(
                    "store",
                    st.execute(params![
                        k.key,
                        k.size as i64,
                        k.mtime_ns,
                        FP_VERSION,
                        media,
                        visual,
                        r.quick.map(|h| h.to_vec()),
                        r.full.map(|h| h.to_vec()),
                        now
                    ]),
                );
            }
        }
        logged("commit", tx.commit());
    }

    /// The current audio fingerprint of each key.
    pub(crate) fn load_audio(&self, keys: &[Key]) -> Vec<Option<AudioFp>> {
        let conn = self.lock();
        let mut out = vec![None; keys.len()];
        let Some(mut st) = logged(
            "prepare load audio",
            conn.prepare_cached(
                "SELECT items, item_secs, span_secs FROM audio
                 WHERE key = ?1 AND size = ?2 AND mtime_ns = ?3 AND fp_version = ?4",
            ),
        ) else {
            return out;
        };
        for (slot, k) in out.iter_mut().zip(keys) {
            let r = st
                .query_row(params![k.key, k.size as i64, k.mtime_ns, FP_VERSION], |r| {
                    Ok((
                        r.get::<_, Vec<u8>>(0)?,
                        r.get::<_, f64>(1)?,
                        r.get::<_, f64>(2)?,
                    ))
                })
                .optional();
            if let Some(Some((blob, item_secs, span_secs))) = logged("load audio", r)
                && blob.len() % 4 == 0
            {
                let items = blob
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .map(|c| u32::from_le_bytes(*c))
                    .collect();
                *slot = Some(AudioFp {
                    items,
                    item_secs,
                    span_secs,
                });
            }
        }
        out
    }

    pub(crate) fn store_audio(&self, rows: &[(Key, AudioFp)]) {
        if rows.is_empty() {
            return;
        }
        let mut conn = self.lock();
        let Some(tx) = logged("begin audio", conn.transaction()) else {
            return;
        };
        {
            let Some(mut st) = logged(
                "prepare store audio",
                tx.prepare_cached(
                    "INSERT OR REPLACE INTO audio
                     (key, size, mtime_ns, fp_version, items, item_secs, span_secs, last_seen)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                ),
            ) else {
                return;
            };
            let now = now_secs();
            for (k, a) in rows {
                let blob: Vec<u8> = a.items.iter().flat_map(|x| x.to_le_bytes()).collect();
                logged(
                    "store audio",
                    st.execute(params![
                        k.key,
                        k.size as i64,
                        k.mtime_ns,
                        FP_VERSION,
                        blob,
                        a.item_secs,
                        a.span_secs,
                        now
                    ]),
                );
            }
        }
        logged("commit audio", tx.commit());
    }

    /// Sets `last_seen` = now on the current audio row of each key, in one transaction. A key with
    /// no current row is left alone.
    pub(crate) fn touch_audio(&self, keys: &[Key]) {
        if keys.is_empty() {
            return;
        }
        let mut conn = self.lock();
        let Some(tx) = logged("begin touch audio", conn.transaction()) else {
            return;
        };
        {
            let Some(mut st) = logged(
                "prepare touch audio",
                tx.prepare_cached(
                    "UPDATE audio SET last_seen = ?5
                     WHERE key = ?1 AND size = ?2 AND mtime_ns = ?3 AND fp_version = ?4",
                ),
            ) else {
                return;
            };
            let now = now_secs();
            for k in keys {
                logged(
                    "touch audio",
                    st.execute(params![k.key, k.size as i64, k.mtime_ns, FP_VERSION, now]),
                );
            }
        }
        logged("commit touch audio", tx.commit());
    }

    /// Keeps the `limit` most recently seen rows of each table.
    pub(crate) fn prune_to(&self, limit: u64) {
        let conn = self.lock();
        for table in ["files", "audio"] {
            let sql = format!(
                "DELETE FROM {table} WHERE key IN
                 (SELECT key FROM {table} ORDER BY last_seen DESC, key LIMIT -1 OFFSET ?1)"
            );
            logged("prune", conn.execute(&sql, params![limit as i64]));
        }
    }

    pub(crate) fn prune(&self) {
        self.prune_to(MAX_ROWS);
    }

    #[cfg(test)]
    pub(crate) fn set_last_seen(&self, key: &str, t: i64) {
        let conn = self.lock();
        conn.execute(
            "UPDATE files SET last_seen = ?2 WHERE key = ?1",
            params![key, t],
        )
        .unwrap();
    }

    #[cfg(test)]
    pub(crate) fn audio_row(&self, key: &str) -> Option<(Vec<u8>, i64)> {
        let conn = self.lock();
        conn.query_row(
            "SELECT items, last_seen FROM audio WHERE key = ?1",
            params![key],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()
        .unwrap()
    }

    #[cfg(test)]
    pub(crate) fn set_audio_last_seen(&self, key: &str, t: i64) {
        let conn = self.lock();
        conn.execute(
            "UPDATE audio SET last_seen = ?2 WHERE key = ?1",
            params![key, t],
        )
        .unwrap();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::TempDir;
    use dvf_model::{CropBox, SAMPLE_COUNT, Sample};

    fn media() -> MediaInfo {
        MediaInfo {
            duration: 60.0,
            width: 1280,
            height: 720,
            rotation: 0,
            video_codec: "h264".into(),
            fps: 30.0,
            bit_rate: 1_000_000,
            has_audio: true,
            audio_codec: Some("aac".into()),
            container: "mp4".into(),
        }
    }

    fn visual() -> VisualFp {
        let mut samples = vec![None; SAMPLE_COUNT];
        samples[1] = Some(Sample {
            t_ms: 5,
            dhash: 1,
            phash: u64::MAX,
            flat: false,
        });
        VisualFp {
            samples,
            crop: CropBox::FULL,
        }
    }

    fn key(k: &str, size: u64, mtime_ns: i64) -> Key {
        Key {
            key: k.into(),
            size,
            mtime_ns,
        }
    }

    #[test]
    fn roundtrip_and_validity() {
        let tmp = TempDir::new("cache");
        let c = Cache::open(&tmp.path().join("sub").join("c.sqlite")).unwrap();
        let row = Row {
            media: Some(media()),
            visual: Some(visual()),
            quick: Some([7; 32]),
            full: None,
        };
        c.store(&[(key("a", 10, 5), row.clone())]);
        assert_eq!(c.load(&[key("a", 10, 5)]), vec![Some(row)]);
        // A changed size or mtime makes the row stale.
        assert_eq!(
            c.load(&[key("a", 11, 5), key("a", 10, 6), key("b", 10, 5)]),
            vec![None, None, None]
        );

        let a = AudioFp {
            items: vec![1, u32::MAX, 3],
            item_secs: 0.124,
            span_secs: 30.0,
        };
        c.store_audio(&[(key("a", 10, 5), a.clone())]);
        assert_eq!(
            c.load_audio(&[key("a", 10, 5), key("a", 10, 4)]),
            vec![Some(a), None]
        );

        assert_eq!(c.stats().rows, 1);
        assert!(c.stats().bytes > 0);
        assert_eq!(c.clear().rows, 0);
        assert_eq!(c.load(&[key("a", 10, 5)]), vec![None]);
    }

    #[test]
    fn other_fp_version_is_stale() {
        let tmp = TempDir::new("cachever");
        let c = Cache::open(&tmp.path().join("c.sqlite")).unwrap();
        c.store(&[(key("a", 1, 1), Row::default())]);
        c.lock()
            .execute("UPDATE files SET fp_version = fp_version + 1", [])
            .unwrap();
        assert_eq!(c.load(&[key("a", 1, 1)]), vec![None]);
    }

    #[test]
    fn prune_keeps_the_most_recent() {
        let tmp = TempDir::new("prune");
        let c = Cache::open(&tmp.path().join("c.sqlite")).unwrap();
        let rows: Vec<_> = (0..10)
            .map(|i| (key(&format!("k{i}"), 1, 1), Row::default()))
            .collect();
        c.store(&rows);
        for i in 0..10 {
            c.set_last_seen(&format!("k{i}"), i);
        }
        c.prune_to(3);
        assert_eq!(c.stats().rows, 3);
        let got = c.load(&[key("k9", 1, 1), key("k7", 1, 1), key("k6", 1, 1)]);
        assert_eq!(got.iter().filter(|r| r.is_some()).count(), 2);
    }

    #[test]
    fn touch_audio_moves_last_seen_only() {
        let tmp = TempDir::new("touchaudio");
        let c = Cache::open(&tmp.path().join("c.sqlite")).unwrap();
        let a = AudioFp {
            items: vec![9, 8, 7],
            item_secs: 0.124,
            span_secs: 30.0,
        };
        c.store_audio(&[(key("a", 10, 5), a.clone()), (key("b", 10, 5), a.clone())]);
        c.set_audio_last_seen("a", 1);
        c.set_audio_last_seen("b", 1);
        let (blob, _) = c.audio_row("a").unwrap();

        // "b" is touched with a stale key, so only "a" moves; no row is added for "z".
        c.touch_audio(&[key("a", 10, 5), key("b", 10, 6), key("z", 1, 1)]);
        let (blob_after, seen) = c.audio_row("a").unwrap();
        assert!(seen > 1, "{seen}");
        assert_eq!(blob_after, blob);
        assert_eq!(c.audio_row("b").unwrap().1, 1);
        assert!(c.audio_row("z").is_none());
        assert_eq!(c.load_audio(&[key("a", 10, 5)]), vec![Some(a)]);
    }

    #[test]
    fn not_a_database_is_renamed_and_rebuilt() {
        let tmp = TempDir::new("junkdb");
        let p = tmp.path().join("cache.sqlite");
        let junk: Vec<u8> = (0..20_000u32)
            .map(|i| (i.wrapping_mul(2_654_435_761) >> 13) as u8)
            .collect();
        std::fs::write(&p, &junk).unwrap();
        std::fs::write(tmp.path().join("cache.sqlite-wal"), b"junk wal").unwrap();
        std::fs::write(tmp.path().join("cache.sqlite-shm"), b"junk shm").unwrap();
        // An older set aside copy is replaced.
        std::fs::write(tmp.path().join("cache.sqlite.corrupt"), b"older").unwrap();

        let c = Cache::open(&p).expect("a new cache after the rename");
        c.store(&[(key("a", 1, 1), Row::default())]);
        assert_eq!(c.stats().rows, 1);
        drop(c);

        assert_eq!(
            std::fs::read(tmp.path().join("cache.sqlite.corrupt")).unwrap(),
            junk
        );
        assert_eq!(
            std::fs::read(tmp.path().join("cache.sqlite-wal.corrupt")).unwrap(),
            b"junk wal"
        );
        assert_eq!(
            std::fs::read(tmp.path().join("cache.sqlite-shm.corrupt")).unwrap(),
            b"junk shm"
        );
        // The new file is a database.
        assert_eq!(&std::fs::read(&p).unwrap()[..16], b"SQLite format 3\0");
        // A second open uses the new cache and sets nothing aside.
        let c = Cache::open(&p).unwrap();
        assert_eq!(c.stats().rows, 1);
    }

    #[test]
    fn other_open_failure_stays_none_and_untouched() {
        let tmp = TempDir::new("dirdb");
        // The path is a folder: SQLite cannot open it, and that is not corruption.
        let p = tmp.path().join("cache.sqlite");
        std::fs::create_dir_all(&p).unwrap();
        std::fs::write(p.join("keep.txt"), b"x").unwrap();
        assert!(Cache::open(&p).is_none());
        assert!(p.is_dir());
        assert_eq!(std::fs::read(p.join("keep.txt")).unwrap(), b"x");
        assert!(!tmp.path().join("cache.sqlite.corrupt").exists());
    }

    #[test]
    fn normalize_strips_prefix_and_lowers() {
        let tmp = TempDir::new("norm");
        let f = tmp.path().join("MiXeD.MP4");
        std::fs::write(&f, b"x").unwrap();
        let k = normalize(&f);
        assert!(!k.starts_with(r"\\?\"), "{k}");
        assert!(k.ends_with("mixed.mp4"), "{k}");
        assert_eq!(k, k.to_lowercase());
    }
}
