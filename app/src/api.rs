//! The JSON types of `docs\api.md`, and the conversion from the engine types.

use std::path::{Path, PathBuf};

use dvf_core::Session;
use dvf_core::cache::CacheStats;
use dvf_logic::KeepRule;
use dvf_logic::settings::{Settings, SortKey};
use dvf_media::FfmpegTools;
use dvf_model::{ErrorKind, MemberRelation, Phase, Progress, SAMPLE_COUNT, ScanError, VideoRecord};
use serde::Serialize;

/// The base URLs of the two URI-scheme protocols (Windows form).
pub const THUMB_BASE: &str = "http://thumb.localhost/";
pub const MEDIA_BASE: &str = "http://media.localhost/";

#[derive(Clone, Debug, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct FfmpegStatus {
    pub found: bool,
    pub ffmpeg_path: Option<String>,
    pub ffprobe_path: Option<String>,
    pub version: Option<String>,
    pub error: Option<String>,
}

impl FfmpegStatus {
    pub fn from_locate(r: &Result<FfmpegTools, String>) -> FfmpegStatus {
        match r {
            Ok(t) => FfmpegStatus {
                found: true,
                ffmpeg_path: Some(t.ffmpeg.to_string_lossy().into_owned()),
                ffprobe_path: Some(t.ffprobe.to_string_lossy().into_owned()),
                version: Some(version_text(&t.version)),
                error: None,
            },
            Err(e) => FfmpegStatus {
                found: false,
                ffmpeg_path: None,
                ffprobe_path: None,
                version: None,
                error: Some(e.clone()),
            },
        }
    }
}

/// "ffmpeg version 8.0.1-essentials_build-www.gyan.dev Copyright ..." → "8.0.1-essentials_build-www.gyan.dev".
pub fn version_text(first_line: &str) -> String {
    let rest = first_line
        .strip_prefix("ffmpeg version ")
        .unwrap_or(first_line);
    rest.split_whitespace().next().unwrap_or("").to_string()
}

#[derive(Clone, Copy, Debug, Default, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct CacheStatsDto {
    pub rows: u64,
    pub bytes: u64,
}

impl From<CacheStats> for CacheStatsDto {
    fn from(c: CacheStats) -> Self {
        CacheStatsDto {
            rows: c.rows,
            bytes: c.bytes,
        }
    }
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AppStateDto {
    pub app_version: String,
    pub ffmpeg: FfmpegStatus,
    pub settings: Settings,
    pub cache: CacheStatsDto,
    pub scanning: bool,
    pub has_results: bool,
}

pub fn phase_name(p: Phase) -> &'static str {
    match p {
        Phase::Discovering => "discovering",
        Phase::Hashing => "hashing",
        Phase::Fingerprinting => "fingerprinting",
        Phase::Audio => "audio",
        Phase::Comparing => "comparing",
    }
}

#[derive(Clone, Debug, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ProgressDto {
    pub phase: &'static str,
    pub done: u64,
    pub total: u64,
    pub bytes_done: u64,
    pub current: Option<String>,
    pub files_per_sec: f64,
    pub mb_per_sec: f64,
    pub eta_secs: Option<f64>,
    pub errors: u32,
    pub skipped: u32,
}

impl From<&Progress> for ProgressDto {
    fn from(p: &Progress) -> Self {
        ProgressDto {
            phase: phase_name(p.phase),
            done: p.done,
            total: p.total,
            bytes_done: p.bytes_done,
            current: p.current.as_ref().map(|c| c.to_string_lossy().into_owned()),
            files_per_sec: finite(p.files_per_sec),
            mb_per_sec: finite(p.mb_per_sec),
            eta_secs: p.eta_secs.filter(|e| e.is_finite()),
            errors: p.errors,
            skipped: p.skipped,
        }
    }
}

fn finite(x: f64) -> f64 {
    if x.is_finite() { x } else { 0.0 }
}

#[derive(Clone, Debug, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Summary {
    pub videos: u64,
    pub groups: u64,
    pub duplicates: u64,
    pub reclaimable_bytes: u64,
    pub errors: u64,
    pub skipped_same_file: u64,
    pub skipped_online: u64,
    pub cache_hits: u64,
    pub elapsed_secs: f64,
}

#[derive(Clone, Debug, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ScanFinished {
    pub status: &'static str,
    pub message: Option<String>,
    pub summary: Option<Summary>,
}

#[derive(Clone, Debug, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct CutInfoDto {
    pub offset_secs: f64,
    pub overlap_secs: f64,
    pub coverage: f64,
}

#[derive(Clone, Debug, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct MemberDto {
    pub id: u32,
    pub path: String,
    pub name: String,
    pub folder: String,
    pub size: u64,
    pub mtime: f64,
    pub width: u32,
    pub height: u32,
    pub duration: f64,
    pub video_codec: String,
    pub audio_codec: Option<String>,
    pub fps: f64,
    pub bit_rate: u64,
    pub container: String,
    pub relation: &'static str,
    pub similarity: f64,
    pub cut: Option<CutInfoDto>,
    pub best_resolution: bool,
    pub best_bit_rate: bool,
    pub thumb_url: String,
    pub thumb_frames: u32,
    pub media_url: String,
    pub playable: bool,
    /// False for a file that ffprobe cannot read (a byte-identical copy only).
    pub readable: bool,
}

#[derive(Clone, Debug, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct GroupDto {
    pub id: u32,
    pub reference_id: u32,
    pub reclaimable_bytes: u64,
    pub members: Vec<MemberDto>,
}

#[derive(Clone, Debug, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Results {
    pub threshold: f64,
    pub groups: Vec<GroupDto>,
    pub total_reclaimable_bytes: u64,
    pub undo_available: bool,
    pub undo_depth: u32,
    pub undo_count: u32,
    pub error_count: u32,
}

#[derive(Clone, Debug, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Refusal {
    pub path: String,
    pub reason: String,
}

#[derive(Clone, Debug, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct RecycleResult {
    pub recycled: u32,
    pub freed_bytes: u64,
    pub refused: Vec<Refusal>,
    pub results: Results,
}

#[derive(Clone, Debug, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct DeleteResult {
    pub deleted: u32,
    pub freed_bytes: u64,
    pub refused: Vec<Refusal>,
    pub failed: Vec<Refusal>,
    pub results: Results,
}

#[derive(Clone, Debug, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct UndoResult {
    pub restored: u32,
    pub failed: Vec<Refusal>,
    pub results: Results,
}

#[derive(Clone, Debug, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ScanErrorDto {
    pub path: String,
    pub kind: &'static str,
    pub message: String,
}

impl From<&ScanError> for ScanErrorDto {
    fn from(e: &ScanError) -> Self {
        ScanErrorDto {
            path: e.path.to_string_lossy().into_owned(),
            kind: error_kind(e.kind),
            message: e.message.clone(),
        }
    }
}

/// api.md has no "cancelled" kind; a cancelled file is "other".
pub fn error_kind(k: ErrorKind) -> &'static str {
    match k {
        ErrorKind::Unreadable => "unreadable",
        ErrorKind::NoVideo => "no_video",
        ErrorKind::NoDuration => "no_duration",
        ErrorKind::TooFewFrames => "too_few_frames",
        ErrorKind::Timeout => "timeout",
        ErrorKind::Io => "io",
        ErrorKind::Cancelled | ErrorKind::Other => "other",
    }
}

pub fn relation_name(r: MemberRelation) -> &'static str {
    match r {
        MemberRelation::Reference => "reference",
        MemberRelation::Exact => "exact",
        MemberRelation::Similar => "similar",
        MemberRelation::Cut => "cut",
    }
}

pub fn parse_sort(s: &str) -> SortKey {
    match s {
        "files" => SortKey::Files,
        "match" => SortKey::Match,
        "path" => SortKey::Path,
        _ => SortKey::Space,
    }
}

/// A hint for `<video>`: the container and the codecs are ones WebView2 plays.
/// HEVC is left out: WebView2 plays it only with the Store extension (see the T8 report).
pub fn playable(container: &str, video_codec: &str, audio_codec: Option<&str>) -> bool {
    let container_ok = matches!(container, "mp4" | "m4v" | "mov" | "webm");
    let video_ok = matches!(video_codec, "h264" | "vp8" | "vp9" | "av1");
    let audio_ok = match audio_codec {
        None => true,
        Some(a) => matches!(a, "aac" | "mp3" | "opus" | "vorbis"),
    };
    container_ok && video_ok && audio_ok
}

fn round1(x: f32) -> f64 {
    (f64::from(x) * 10.0).round() / 10.0
}

fn member_dto(v: &VideoRecord, m: &dvf_model::Member, readable: bool) -> MemberDto {
    let path = &v.file.path;
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let folder = path
        .parent()
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_default();
    let container = container_of(path, &v.media.container);
    let audio_codec = if v.media.has_audio {
        v.media.audio_codec.clone()
    } else {
        None
    };
    let similarity = match m.relation {
        MemberRelation::Reference | MemberRelation::Exact => 100.0,
        _ => round1(m.similarity),
    };
    let cut = match m.relation {
        MemberRelation::Cut => m.cut.as_ref().map(|c| CutInfoDto {
            offset_secs: c.offset_secs,
            overlap_secs: c.overlap_secs,
            coverage: c.coverage,
        }),
        _ => None,
    };
    MemberDto {
        id: v.id,
        path: path.to_string_lossy().into_owned(),
        name,
        folder,
        size: v.file.size,
        mtime: v.file.mtime_ns as f64 / 1e9,
        width: v.media.width,
        height: v.media.height,
        duration: v.media.duration,
        playable: readable && playable(&container, &v.media.video_codec, audio_codec.as_deref()),
        video_codec: v.media.video_codec.clone(),
        audio_codec,
        fps: finite(v.media.fps),
        bit_rate: v.media.bit_rate,
        container,
        relation: relation_name(m.relation),
        similarity,
        cut,
        best_resolution: false,
        best_bit_rate: false,
        thumb_url: format!("{THUMB_BASE}{}", v.id),
        thumb_frames: SAMPLE_COUNT as u32,
        media_url: format!("{MEDIA_BASE}{}", v.id),
        readable,
    }
}

/// The extension in lower case (api.md), or the probed container when there is none.
fn container_of(path: &Path, probed: &str) -> String {
    match path.extension() {
        Some(e) => e.to_string_lossy().to_lowercase(),
        None => probed.to_lowercase(),
    }
}

/// Marks the members with the most pixels and the highest known bit rate (ties: all).
fn mark_best(members: &mut [MemberDto]) {
    let px = members
        .iter()
        .map(|m| u64::from(m.width) * u64::from(m.height))
        .max()
        .unwrap_or(0);
    let br = members.iter().map(|m| m.bit_rate).max().unwrap_or(0);
    for m in members {
        m.best_resolution = px > 0 && u64::from(m.width) * u64::from(m.height) == px;
        m.best_bit_rate = br > 0 && m.bit_rate == br;
    }
}

/// What a `Results` value shows: the Min match, the sort, and the Keep rule that picks Best.
/// The shell keeps the last one that `get_results` gave (see api.md "Keep rule and Best").
#[derive(Clone, Debug, PartialEq)]
pub struct View {
    pub threshold: f32,
    pub sort: SortKey,
    pub rule: KeepRule,
    /// Used by [`KeepRule::PreferFolder`] only.
    pub folder: Option<PathBuf>,
}

impl View {
    /// The view under the default rule (largest file), with no folder.
    pub fn new(threshold: f32, sort: SortKey) -> View {
        View {
            threshold,
            sort,
            rule: KeepRule::default(),
            folder: None,
        }
    }

    fn groups(&self, s: &Session) -> Vec<dvf_model::Group> {
        s.groups(self.threshold, self.sort, self.rule, self.folder.as_deref())
    }
}

/// The groups of the session under the view, sorted server side.
pub fn groups_dto(s: &Session, view: &View) -> Vec<GroupDto> {
    view.groups(s)
        .iter()
        .enumerate()
        .map(|(i, g)| {
            let mut members: Vec<MemberDto> = g
                .members
                .iter()
                .filter_map(|m| {
                    s.videos
                        .get(m.video as usize)
                        .map(|v| member_dto(v, m, s.is_readable(m.video)))
                })
                .collect();
            mark_best(&mut members);
            GroupDto {
                id: i as u32 + 1,
                reference_id: g.reference,
                reclaimable_bytes: s.reclaimable_bytes(g),
                members,
            }
        })
        .collect()
}

/// The `Results` value. With no session it has no groups. `undo_depth` is the number of
/// recycle batches on the Undo stack, `undo_count` the files of the top one.
pub fn build_results(
    session: Option<&Session>,
    view: &View,
    undo_depth: usize,
    undo_count: usize,
) -> Results {
    let groups = session.map_or_else(Vec::new, |s| groups_dto(s, view));
    Results {
        threshold: f64::from(view.threshold),
        total_reclaimable_bytes: groups.iter().map(|g| g.reclaimable_bytes).sum(),
        groups,
        undo_available: undo_depth > 0,
        undo_depth: undo_depth as u32,
        undo_count: undo_count as u32,
        error_count: session.map_or(0, |s| s.errors.len() as u32),
    }
}

/// The summary of a finished scan at the scan's threshold.
pub fn summary(s: &Session, view: &View) -> Summary {
    let groups = view.groups(s);
    Summary {
        videos: s.videos.len() as u64,
        groups: groups.len() as u64,
        duplicates: groups.iter().map(|g| g.members.len() as u64 - 1).sum(),
        reclaimable_bytes: groups.iter().map(|g| s.reclaimable_bytes(g)).sum(),
        errors: s.errors.len() as u64,
        skipped_same_file: u64::from(s.skipped_same_file),
        skipped_online: u64::from(s.skipped_online),
        cache_hits: u64::from(s.cache_hits),
        elapsed_secs: s.elapsed_secs,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn playable_hint() {
        assert!(playable("mp4", "h264", Some("aac")));
        assert!(playable("webm", "vp9", Some("opus")));
        assert!(playable("mov", "h264", None));
        assert!(!playable("mkv", "h264", Some("aac")));
        assert!(!playable("mp4", "hevc", Some("aac")));
        assert!(!playable("mp4", "h264", Some("ac3")));
    }

    fn kind(v: &serde_json::Value) -> &'static str {
        use serde_json::Value::*;
        match v {
            Null => "null",
            Bool(_) => "bool",
            Number(_) => "number",
            String(_) => "string",
            Array(_) => "array",
            Object(_) => "object",
        }
    }

    /// The same keys at every level, and the same JSON type for every value.
    fn same_shape(want: &serde_json::Value, got: &serde_json::Value, at: &str) {
        assert_eq!(kind(want), kind(got), "type at {at}");
        match (want, got) {
            (serde_json::Value::Object(w), serde_json::Value::Object(g)) => {
                let mut ws: Vec<&String> = w.keys().collect();
                let mut gs: Vec<&String> = g.keys().collect();
                ws.sort();
                gs.sort();
                assert_eq!(ws, gs, "keys at {at}");
                for (k, v) in w {
                    same_shape(v, &g[k], &format!("{at}.{k}"));
                }
            }
            (serde_json::Value::Array(w), serde_json::Value::Array(g)) => {
                assert_eq!(w.len(), g.len(), "length at {at}");
                for (i, (a, b)) in w.iter().zip(g).enumerate() {
                    same_shape(a, b, &format!("{at}[{i}]"));
                }
            }
            _ => {}
        }
    }

    #[test]
    fn results_json_matches_api() {
        let fixture: serde_json::Value =
            serde_json::from_str(include_str!("../tests/api_fixture.json")).unwrap();
        let s = crate::testutil::cut_session();
        let r = build_results(Some(&s), &View::new(90.0, SortKey::Space), 0, 0);
        let got = serde_json::to_value(&r).unwrap();
        same_shape(&fixture, &got, "Results");
        // The values of this small case, too.
        let m = &got["groups"][0]["members"];
        assert_eq!(m[0]["relation"], "reference");
        assert_eq!(m[0]["similarity"], 100.0);
        assert_eq!(m[1]["relation"], "cut");
        assert_eq!(m[1]["similarity"], 95.0);
        assert_eq!(m[1]["cut"], fixture["groups"][0]["members"][1]["cut"]);
        assert_eq!(m[0]["bestResolution"], true);
        assert_eq!(m[1]["bestResolution"], false);
        assert_eq!(got["groups"][0]["reclaimableBytes"], 1000);
        assert_eq!(got["totalReclaimableBytes"], 1000);
        assert_eq!(m[1]["thumbUrl"], "http://thumb.localhost/1");
        assert_eq!(m[1]["mediaUrl"], "http://media.localhost/1");
        assert_eq!(m[0]["mtime"], 1_700_000_000.0);
        assert_eq!(m[0]["readable"], true);

        // An empty session gives no groups and the same top-level keys.
        let empty =
            serde_json::to_value(build_results(None, &View::new(90.0, SortKey::Space), 3, 2))
                .unwrap();
        assert_eq!(empty["groups"].as_array().unwrap().len(), 0);
        assert_eq!(empty["undoAvailable"], true);
        assert_eq!(empty["undoDepth"], 3);
        assert_eq!(empty["undoCount"], 2);
        let none =
            serde_json::to_value(build_results(None, &View::new(90.0, SortKey::Space), 0, 0))
                .unwrap();
        assert_eq!(none["undoAvailable"], false);
    }

    #[test]
    fn unreadable_member_is_marked_and_not_playable() {
        let mut s = crate::testutil::cut_session();
        s.set_unreadable(&[1]);
        let r = serde_json::to_value(build_results(
            Some(&s),
            &View::new(90.0, SortKey::Space),
            0,
            0,
        ))
        .unwrap();
        let m = &r["groups"][0]["members"];
        assert_eq!(m[0]["readable"], true);
        assert_eq!(m[1]["readable"], false);
        assert_eq!(m[1]["playable"], false);
    }

    #[test]
    fn progress_and_summary_carry_the_skipped_online_count() {
        let p = Progress {
            phase: Phase::Discovering,
            done: 0,
            total: 0,
            bytes_done: 0,
            current: None,
            files_per_sec: 0.0,
            mb_per_sec: 0.0,
            eta_secs: None,
            errors: 0,
            skipped: 4,
        };
        let j = serde_json::to_value(ProgressDto::from(&p)).unwrap();
        assert_eq!(j["skipped"], 4);
        let mut s = crate::testutil::cut_session();
        s.skipped_online = 7;
        let j = serde_json::to_value(summary(&s, &View::new(90.0, SortKey::Space))).unwrap();
        assert_eq!(j["skippedOnline"], 7);
        assert_eq!(j["skippedSameFile"], 0);
    }

    #[test]
    fn version_text_takes_the_version_word() {
        assert_eq!(
            version_text(
                "ffmpeg version 8.0.1-essentials_build-www.gyan.dev Copyright (c) 2000-2025"
            ),
            "8.0.1-essentials_build-www.gyan.dev"
        );
    }
}
