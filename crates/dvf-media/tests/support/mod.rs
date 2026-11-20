//! Shared setup for the integration tests: the tools and the standard clip set, made once.

#![allow(dead_code)]

use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Mutex, MutexGuard, OnceLock};

use dvf_media::testclips::{self, StandardSet};
use dvf_media::{FfmpegTools, locate};
use dvf_model::{Sample, VisualFp};

pub struct Clips {
    pub tools: FfmpegTools,
    pub set: StandardSet,
}

/// The tools and the clips, or None (with a printed SKIP) when ffmpeg is not found.
pub fn clips() -> Option<&'static Clips> {
    static CLIPS: OnceLock<Option<Clips>> = OnceLock::new();
    CLIPS
        .get_or_init(|| {
            let tools = match locate(None) {
                Ok(t) => t,
                Err(e) => {
                    eprintln!("SKIP: ffmpeg not found ({e})");
                    return None;
                }
            };
            let set = testclips::standard_set(&tools, &testclips::default_dir())
                .expect("the standard clip set");
            Some(Clips { tools, set })
        })
        .as_ref()
}

/// The mean dHash and pHash distances over the positions present and non-flat in both, and
/// the number of such positions.
pub fn distances(a: &VisualFp, b: &VisualFp) -> (f64, f64, usize) {
    let pairs: Vec<(&Sample, &Sample)> = a
        .samples
        .iter()
        .zip(&b.samples)
        .filter_map(|(x, y)| match (x, y) {
            (Some(x), Some(y)) if !x.flat && !y.flat => Some((x, y)),
            _ => None,
        })
        .collect();
    let n = pairs.len().max(1) as f64;
    let d = pairs
        .iter()
        .map(|(x, y)| (x.dhash ^ y.dhash).count_ones() as f64)
        .sum::<f64>();
    let p = pairs
        .iter()
        .map(|(x, y)| (x.phash ^ y.phash).count_ones() as f64)
        .sum::<f64>();
    (d / n, p / n, pairs.len())
}

/// Serialises the tests that count running processes by image name.
pub fn process_lock() -> MutexGuard<'static, ()> {
    static LOCK: Mutex<()> = Mutex::new(());
    LOCK.lock().unwrap_or_else(|e| e.into_inner())
}

/// A copy of ffmpeg.exe under a name that only these tests use, so that its processes can be
/// counted by image name.
pub fn marked_ffmpeg(tools: &FfmpegTools) -> PathBuf {
    let dir = testclips::default_dir().join("bin");
    std::fs::create_dir_all(&dir).unwrap();
    let marked = dir.join("dvf_it_ffmpeg.exe");
    let src_len = std::fs::metadata(&tools.ffmpeg).unwrap().len();
    if std::fs::metadata(&marked).map(|m| m.len()).ok() != Some(src_len) {
        let tmp = dir.join(format!("dvf_it_ffmpeg.{}.tmp", std::process::id()));
        std::fs::copy(&tools.ffmpeg, &tmp).unwrap();
        let _ = std::fs::rename(&tmp, &marked);
        let _ = std::fs::remove_file(&tmp);
    }
    marked
}

/// The number of running processes with this image name (tasklist, no window).
pub fn count_processes(exe: &Path) -> usize {
    let name = exe.file_name().unwrap().to_string_lossy().into_owned();
    let out = Command::new("tasklist")
        .args(["/FO", "CSV", "/NH", "/FI"])
        .arg(format!("IMAGENAME eq {name}"))
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .creation_flags(0x0800_0000)
        .output()
        .expect("tasklist");
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter(|l| l.to_ascii_lowercase().contains(&name.to_ascii_lowercase()))
        .count()
}
