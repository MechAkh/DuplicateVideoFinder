//! Test helpers: temp folders under %TEMP% and small sessions. No window, no ffmpeg.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};

use dvf_core::Session;
use dvf_model::{
    CropBox, CutInfo, Edge, FileEntry, MediaInfo, Relation, SAMPLE_COUNT, VideoRecord, VisualFp,
};

/// A temp folder under %TEMP%, removed on drop.
pub struct TempDir(PathBuf);

impl TempDir {
    pub fn new(tag: &str) -> TempDir {
        static N: AtomicU32 = AtomicU32::new(0);
        let p = std::env::temp_dir().join(format!(
            "dvf-app-unit-{tag}-{}-{}",
            std::process::id(),
            N.fetch_add(1, Ordering::SeqCst)
        ));
        let _ = std::fs::remove_dir_all(&p);
        std::fs::create_dir_all(&p).unwrap();
        TempDir(p)
    }

    pub fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

pub fn media() -> MediaInfo {
    MediaInfo {
        duration: 60.0,
        width: 1280,
        height: 720,
        rotation: 0,
        video_codec: "h264".into(),
        fps: 30.0,
        bit_rate: 2_000_000,
        has_audio: true,
        audio_codec: Some("aac".into()),
        container: "mp4".into(),
    }
}

pub fn record(id: u32, path: &Path, size: u64, mtime_ns: i64) -> VideoRecord {
    VideoRecord {
        id,
        file: FileEntry {
            path: path.to_path_buf(),
            size,
            mtime_ns,
        },
        media: media(),
        visual: VisualFp {
            samples: vec![None; SAMPLE_COUNT],
            crop: CropBox::FULL,
        },
        content_hash: None,
        audio: None,
    }
}

/// A session of the given files (their current size and mtime), with an exact edge 0–i for
/// each other file. Returns the session and the records.
pub fn session_with(paths: &[&Path]) -> (Session, Vec<VideoRecord>) {
    let records: Vec<VideoRecord> = paths
        .iter()
        .enumerate()
        .map(|(i, p)| {
            let (size, mtime) = crate::protocols::file_stamp(p).unwrap_or((1, 0));
            record(i as u32, p, size, mtime)
        })
        .collect();
    let edges = (1..records.len() as u32)
        .map(|b| Edge {
            a: 0,
            b,
            relation: Relation::Exact,
            similarity: 100.0,
            cut: None,
        })
        .collect();
    (Session::from_parts(records.clone(), edges), records)
}

/// A session with one group: a reference and a cut copy (no files on disk).
pub fn cut_session() -> Session {
    let mut a = record(
        0,
        Path::new(r"C:\v\long.mp4"),
        2_000,
        1_700_000_000_000_000_000,
    );
    a.media.duration = 120.0;
    a.media.bit_rate = 3_000_000;
    let mut b = record(
        1,
        Path::new(r"C:\v\short.mkv"),
        1_000,
        1_700_000_001_000_000_000,
    );
    b.media.duration = 60.0;
    b.media.width = 640;
    b.media.height = 360;
    b.media.has_audio = false;
    b.media.audio_codec = None;
    let edges = vec![Edge {
        a: 0,
        b: 1,
        relation: Relation::Cut,
        similarity: 95.04,
        cut: Some(CutInfo {
            shorter: 1,
            offset_secs: 18.0,
            overlap_secs: 60.0,
            coverage: 0.97,
        }),
    }];
    Session::from_parts(vec![a, b], edges)
}
