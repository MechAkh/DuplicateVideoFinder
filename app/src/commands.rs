//! The commands of `docs\api.md`. None blocks the UI thread: the work that touches files,
//! COM, dialogs or ffmpeg runs in `spawn_blocking` or on the scan thread.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use dvf_core::cache::Cache;
use dvf_core::{ScanAbort, ScanEnv, ScanOptions, Session};
use dvf_cut::AudioCutFinder;
use dvf_logic::KeepRule;
use dvf_logic::settings::{self, THRESHOLD_MAX, THRESHOLD_MIN, Theme};
use dvf_model::{CancelToken, CutFinder, Phase, Progress};
use dvf_shell::{RecycleReport, RecycledItem, RestoreReport};
use tauri::{AppHandle, Emitter, Manager, State, WebviewWindow};
use tauri_plugin_clipboard_manager::ClipboardExt;
use tauri_plugin_dialog::DialogExt;

use crate::api::{
    self, AppStateDto, CacheStatsDto, DeleteResult, FfmpegStatus, ProgressDto, RecycleResult,
    Refusal, Results, ScanErrorDto, ScanFinished, UndoResult, View,
};
use crate::protocols::file_stamp;
use crate::state::{AppState, ScanHandle, Shared, UndoRecord, locate_for};
use crate::thumbs::SpriteSpec;

pub const REASON_CHANGED: &str = "changed since the scan \u{2014} rescan first";
pub const REASON_MISSING: &str = "file not found";
pub const REASON_UNKNOWN: &str = "not in the current results";

/// The most progress events per second.
const PROGRESS_EVERY: Duration = Duration::from_millis(100);

async fn blocking<T, F>(f: F) -> Result<T, String>
where
    F: FnOnce() -> Result<T, String> + Send + 'static,
    T: Send + 'static,
{
    tauri::async_runtime::spawn_blocking(f)
        .await
        .map_err(|e| format!("internal error: {e}"))?
}

pub fn tauri_theme(t: Theme) -> Option<tauri::Theme> {
    match t {
        Theme::Dark => Some(tauri::Theme::Dark),
        Theme::Light => Some(tauri::Theme::Light),
        Theme::System => None,
    }
}

fn clamp_threshold(t: f64) -> f32 {
    let t = if t.is_finite() {
        t.round()
    } else {
        f64::from(settings::THRESHOLD_DEFAULT)
    };
    t.clamp(f64::from(THRESHOLD_MIN), f64::from(THRESHOLD_MAX)) as f32
}

fn cache_stats(st: &AppState) -> CacheStatsDto {
    Cache::open(&st.paths.cache)
        .map(|c| c.stats().into())
        .unwrap_or_default()
}

fn results_now(st: &AppState) -> Results {
    let view = st.view();
    let (depth, count) = st.undo_info();
    let s = st.session();
    api::build_results(s.as_ref(), &view, depth, count)
}

// ---------------------------------------------------------------------------------------------
// Pure helpers (unit tested)

/// The result of the recycle check: the ids and paths that may go to the Recycle Bin, and the
/// refused ones with their reasons.
#[derive(Debug, Default, PartialEq)]
pub struct GuardOutcome {
    pub allowed: Vec<(u32, PathBuf)>,
    pub refused: Vec<Refusal>,
}

/// The check before a recycle: every id must be in the session and active, and its file's
/// current size and mtime (from `stamp`) must equal the scan's. A changed file is refused with
/// [`REASON_CHANGED`], a missing one with [`REASON_MISSING`]. Repeated ids count once.
pub fn recycle_guard(
    session: Option<&Session>,
    ids: &[u32],
    stamp: impl Fn(&Path) -> std::io::Result<(u64, i64)>,
) -> GuardOutcome {
    let mut out = GuardOutcome::default();
    let mut seen = HashSet::new();
    for &id in ids {
        if !seen.insert(id) {
            continue;
        }
        let rec = session
            .filter(|s| s.is_video_active(id))
            .and_then(|s| s.videos.get(id as usize));
        let Some(v) = rec else {
            out.refused.push(Refusal {
                path: format!("video {id}"),
                reason: REASON_UNKNOWN.into(),
            });
            continue;
        };
        let path = v.file.path.clone();
        let refuse = |reason: &str| Refusal {
            path: path.to_string_lossy().into_owned(),
            reason: reason.into(),
        };
        match stamp(&path) {
            Ok((size, mtime)) if size == v.file.size && mtime == v.file.mtime_ns => {
                out.allowed.push((id, path));
            }
            Ok(_) => out.refused.push(refuse(REASON_CHANGED)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                out.refused.push(refuse(REASON_MISSING))
            }
            Err(e) => out
                .refused
                .push(refuse(&format!("cannot read the file: {e}"))),
        }
    }
    out
}

/// A dropped file maps to its folder; only folders that exist are kept, without duplicates
/// (compared without case).
pub fn normalize_dropped_paths(paths: &[String]) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for p in paths {
        let p = Path::new(p);
        let dir = match std::fs::metadata(p) {
            Ok(m) if m.is_dir() => p.to_path_buf(),
            Ok(m) if m.is_file() => match p.parent() {
                Some(d) if !d.as_os_str().is_empty() => d.to_path_buf(),
                _ => continue,
            },
            _ => continue,
        };
        let s = dir.to_string_lossy().into_owned();
        if seen.insert(s.to_lowercase()) {
            out.push(s);
        }
    }
    out
}

/// The sprite jobs of the background fill: the group members in the order of the sort.
pub fn fill_specs(s: &Session, view: &View) -> Vec<SpriteSpec> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for g in s.groups(view.threshold, view.sort, view.rule, view.folder.as_deref()) {
        for m in &g.members {
            // An unreadable file has no sprite to make.
            if !seen.insert(m.video) || !s.is_readable(m.video) {
                continue;
            }
            if let Some(v) = s.videos.get(m.video as usize) {
                out.push(SpriteSpec {
                    src: v.file.path.clone(),
                    size: v.file.size,
                    mtime_ns: v.file.mtime_ns,
                    media: v.media.clone(),
                });
            }
        }
    }
    out
}

/// Lets a progress event through when the phase changed or 100 ms passed.
#[derive(Default)]
pub struct ProgressGate(Mutex<Option<(Instant, Phase)>>);

impl ProgressGate {
    pub fn pass(&self, phase: Phase, now: Instant) -> bool {
        let mut g = self.0.lock().unwrap_or_else(|e| e.into_inner());
        let ok = match *g {
            None => true,
            Some((t, p)) => p != phase || now.duration_since(t) >= PROGRESS_EVERY,
        };
        if ok {
            *g = Some((now, phase));
        }
        ok
    }
}

// ---------------------------------------------------------------------------------------------
// Commands

#[tauri::command]
pub async fn get_app_state(state: State<'_, Shared>) -> Result<AppStateDto, String> {
    let st = state.inner().clone();
    blocking(move || {
        let ffmpeg = FfmpegStatus::from_locate(&st.ffmpeg());
        let settings = st.settings().clone();
        Ok(AppStateDto {
            app_version: env!("CARGO_PKG_VERSION").to_string(),
            ffmpeg,
            settings,
            cache: cache_stats(&st),
            scanning: st.is_scanning(),
            has_results: st.session().is_some(),
        })
    })
    .await
}

#[tauri::command]
pub async fn save_settings(
    app: AppHandle,
    state: State<'_, Shared>,
    settings: serde_json::Value,
) -> Result<settings::Settings, String> {
    let st = state.inner().clone();
    // "prefer_folder" is never stored: it keeps the rule saved before.
    let s = settings::parse_update(&settings.to_string(), &st.settings());
    let theme = s.theme;
    let saved = blocking(move || {
        let old_dir = st.settings().ffmpeg_dir.clone();
        settings::save(&st.paths.settings, &s)
            .map_err(|e| format!("Could not save the settings: {e}"))?;
        *st.settings() = s.clone();
        if old_dir.trim() != s.ffmpeg_dir.trim() {
            let ff = locate_for(&s);
            st.thumbs.set_tools(ff.as_ref().ok().cloned());
            *st.ffmpeg() = ff;
        }
        Ok(s)
    })
    .await?;
    if let Some(w) = app.get_webview_window("main") {
        let _ = w.set_theme(tauri_theme(theme));
    }
    Ok(saved)
}

#[tauri::command]
pub async fn pick_folders(app: AppHandle, window: WebviewWindow) -> Result<Vec<String>, String> {
    blocking(move || {
        let picked = app
            .dialog()
            .file()
            .set_parent(&window)
            .set_title("Add folders")
            .blocking_pick_folders();
        Ok(picked
            .unwrap_or_default()
            .into_iter()
            .filter_map(|p| p.into_path().ok())
            .map(|p| p.to_string_lossy().into_owned())
            .collect())
    })
    .await
}

/// One folder, for "Prefer a folder…". Cancel gives None.
#[tauri::command]
pub async fn pick_folder(app: AppHandle, window: WebviewWindow) -> Result<Option<String>, String> {
    blocking(move || {
        let picked = app
            .dialog()
            .file()
            .set_parent(&window)
            .set_title("Prefer a folder")
            .blocking_pick_folder();
        Ok(picked
            .and_then(|p| p.into_path().ok())
            .map(|p| p.to_string_lossy().into_owned()))
    })
    .await
}

#[tauri::command]
pub async fn normalize_dropped(paths: Vec<String>) -> Result<Vec<String>, String> {
    blocking(move || Ok(normalize_dropped_paths(&paths))).await
}

#[tauri::command]
#[allow(clippy::too_many_arguments)]
pub async fn start_scan(
    app: AppHandle,
    state: State<'_, Shared>,
    folders: Vec<String>,
    recursive: bool,
    use_cache: bool,
    find_cut_copies: bool,
    threshold: f64,
) -> Result<(), String> {
    let st = state.inner().clone();
    let tools = st
        .ffmpeg()
        .clone()
        .map_err(|e| format!("FFmpeg is missing: {e}"))?;
    if folders.is_empty() {
        return Err("Add at least one folder.".into());
    }
    let mut scan = st.scan();
    if scan.is_some() {
        return Err("A scan is already running.".into());
    }
    // A new scan clears the session, the Undo stack and the thumb queue.
    st.reset_for_scan();

    let cancel = CancelToken::new();
    let opts = ScanOptions {
        folders: folders.iter().map(PathBuf::from).collect(),
        recursive,
        use_cache,
        find_cut_copies,
    };
    let threshold = clamp_threshold(threshold);
    let token = cancel.clone();
    let st2 = Arc::clone(&st);
    let thread = std::thread::Builder::new()
        .name("dvf-scan".into())
        .spawn(move || run_scan(app, st2, opts, tools, threshold, token))
        .map_err(|e| format!("Could not start the scan: {e}"))?;
    *scan = Some(ScanHandle {
        cancel,
        thread: Some(thread),
    });
    Ok(())
}

fn run_scan(
    app: AppHandle,
    st: Shared,
    opts: ScanOptions,
    tools: dvf_media::FfmpegTools,
    threshold: f32,
    cancel: CancelToken,
) {
    let cache = if opts.use_cache {
        Cache::open(&st.paths.cache)
    } else {
        None
    };
    let cut: Option<Arc<dyn CutFinder>> = if opts.find_cut_copies {
        Some(Arc::new(AudioCutFinder {
            tools: tools.clone(),
        }))
    } else {
        None
    };
    let env = ScanEnv { tools, cache, cut };
    let gate = ProgressGate::default();
    let progress = |p: &Progress| {
        if gate.pass(p.phase, Instant::now()) {
            let _ = app.emit("scan://progress", ProgressDto::from(p));
        }
    };
    let result = dvf_core::scan(&opts, &env, &progress, &cancel);
    drop(env);
    let view = View {
        threshold,
        ..st.view()
    };
    let (finished, fill) = match result {
        Ok(session) => {
            let summary = api::summary(&session, &view);
            let fill = fill_specs(&session, &view);
            *st.session_mut() = Some(session);
            st.set_view(view);
            (
                ScanFinished {
                    status: "done",
                    message: None,
                    summary: Some(summary),
                },
                fill,
            )
        }
        Err(ScanAbort::Cancelled) => (
            ScanFinished {
                status: "cancelled",
                message: None,
                summary: None,
            },
            Vec::new(),
        ),
        Err(ScanAbort::Failed(m)) => (
            ScanFinished {
                status: "failed",
                message: Some(m),
                summary: None,
            },
            Vec::new(),
        ),
    };
    // The scan is over before the UI hears of it.
    *st.scan() = None;
    let _ = app.emit("scan://finished", finished);
    st.thumbs.fill(fill);
}

#[tauri::command]
pub async fn cancel_scan(state: State<'_, Shared>) -> Result<(), String> {
    if let Some(h) = state.scan().as_ref() {
        h.cancel.cancel();
    }
    Ok(())
}

#[tauri::command]
pub async fn get_results(
    state: State<'_, Shared>,
    threshold: f64,
    sort: String,
    rule: KeepRule,
    folder: Option<String>,
) -> Result<Results, String> {
    let st = state.inner().clone();
    // Remembered for the Results of recycle, undo_recycle and delete_permanently.
    st.set_view(View {
        threshold: clamp_threshold(threshold),
        sort: api::parse_sort(&sort),
        rule,
        folder: folder.map(PathBuf::from),
    });
    blocking(move || Ok(results_now(&st))).await
}

#[tauri::command]
pub async fn select_exact(
    state: State<'_, Shared>,
    rule: KeepRule,
    folder: Option<String>,
    threshold: f64,
) -> Result<Vec<u32>, String> {
    let st = state.inner().clone();
    let t = clamp_threshold(threshold);
    blocking(move || {
        let folder = folder.map(PathBuf::from);
        Ok(st
            .session()
            .as_ref()
            .map_or_else(Vec::new, |s| s.select_exact(t, rule, folder.as_deref())))
    })
    .await
}

#[tauri::command]
pub async fn autoselect(
    state: State<'_, Shared>,
    rule: KeepRule,
    folder: Option<String>,
    threshold: f64,
) -> Result<Vec<u32>, String> {
    let st = state.inner().clone();
    let t = clamp_threshold(threshold);
    blocking(move || {
        let folder = folder.map(PathBuf::from);
        Ok(st
            .session()
            .as_ref()
            .map_or_else(Vec::new, |s| s.autoselect(t, rule, folder.as_deref())))
    })
    .await
}

#[tauri::command]
pub async fn recycle(state: State<'_, Shared>, ids: Vec<u32>) -> Result<RecycleResult, String> {
    let st = state.inner().clone();
    blocking(move || recycle_blocking(&st, &ids, dvf_shell::recycle)).await
}

/// The recycle: the guard, then `recycler` (dvf_shell::recycle) on the allowed files, then the
/// bookkeeping. The recycler is injected for the tests.
pub fn recycle_blocking(
    st: &AppState,
    ids: &[u32],
    recycler: impl Fn(&[PathBuf]) -> RecycleReport,
) -> Result<RecycleResult, String> {
    if st.is_scanning() {
        return Err("A scan is running.".into());
    }
    let outcome = {
        let s = st.session();
        recycle_guard(s.as_ref(), ids, file_stamp)
    };
    let paths: Vec<PathBuf> = outcome.allowed.iter().map(|(_, p)| p.clone()).collect();
    let report = if paths.is_empty() {
        RecycleReport::default()
    } else {
        recycler(&paths)
    };
    let gone: HashSet<&Path> = report
        .recycled
        .iter()
        .map(|i| i.original.as_path())
        .collect();
    let gone_ids: Vec<u32> = outcome
        .allowed
        .iter()
        .filter(|(_, p)| gone.contains(p.as_path()))
        .map(|(id, _)| *id)
        .collect();
    let records = st
        .session_mut()
        .as_mut()
        .map_or_else(Vec::new, |s| s.take_videos(&gone_ids));
    let freed: u64 = report.recycled.iter().map(|i| i.size).sum();
    let mut refused = outcome.refused;
    refused.extend(report.refused.iter().map(|(p, r)| Refusal {
        path: p.to_string_lossy().into_owned(),
        reason: r.clone(),
    }));
    let recycled = report.recycled.len() as u32;
    // One batch per recycle that moved a file (an empty one is not pushed).
    st.undo().push(UndoRecord {
        report: RecycleReport {
            recycled: report.recycled,
            refused: Vec::new(),
        },
        records,
    });
    Ok(RecycleResult {
        recycled,
        freed_bytes: freed,
        refused,
        results: results_now(st),
    })
}

#[tauri::command]
pub async fn delete_permanently(
    state: State<'_, Shared>,
    ids: Vec<u32>,
) -> Result<DeleteResult, String> {
    let st = state.inner().clone();
    blocking(move || delete_permanently_blocking(&st, &ids, remove_permanently)).await
}

/// Deletes one file from the disk, without the Recycle Bin. A read-only file is not
/// deleted ("Access is denied", os error 5): `std::fs::remove_file` on Windows would remove
/// it, and no attribute is ever cleared. std adds the `\\?\` prefix for a long path itself.
pub fn remove_permanently(path: &Path) -> std::io::Result<()> {
    if std::fs::symlink_metadata(path)?.permissions().readonly() {
        return Err(std::io::Error::from_raw_os_error(5)); // ERROR_ACCESS_DENIED
    }
    std::fs::remove_file(path)
}

/// The permanent delete: the same guard as the recycle, then `remover`
/// ([`remove_permanently`]) on each allowed file, then the bookkeeping. No undo batch: the
/// undo stack does not change. The deleted ids leave the active set, so the protocols no
/// longer serve them. The remover is injected for the tests.
pub fn delete_permanently_blocking(
    st: &AppState,
    ids: &[u32],
    remover: impl Fn(&Path) -> std::io::Result<()>,
) -> Result<DeleteResult, String> {
    if st.is_scanning() {
        return Err("A scan is running.".into());
    }
    let outcome = {
        let s = st.session();
        recycle_guard(s.as_ref(), ids, file_stamp)
    };
    let mut gone_ids = Vec::new();
    let mut freed = 0u64;
    let mut failed = Vec::new();
    for (id, path) in &outcome.allowed {
        match remover(path) {
            Ok(()) => {
                gone_ids.push(*id);
                freed += st
                    .session()
                    .as_ref()
                    .and_then(|s| s.videos.get(*id as usize))
                    .map_or(0, |v| v.file.size);
            }
            Err(e) => failed.push(Refusal {
                path: path.to_string_lossy().into_owned(),
                reason: e.to_string(),
            }),
        }
    }
    if let Some(s) = st.session_mut().as_mut() {
        s.take_videos(&gone_ids);
    }
    Ok(DeleteResult {
        deleted: gone_ids.len() as u32,
        freed_bytes: freed,
        refused: outcome.refused,
        failed,
        results: results_now(st),
    })
}

pub const NOTHING_TO_UNDO: &str = "Nothing to undo.";

/// The undo: pops the most recent batch and gives it to `restorer` (dvf_shell::restore).
/// The restorer is injected for the tests.
pub fn undo_blocking(
    st: &AppState,
    restorer: impl FnOnce(&[RecycledItem]) -> RestoreReport,
) -> Result<UndoResult, String> {
    let Some(undo) = st.undo().pop() else {
        return Err(NOTHING_TO_UNDO.into());
    };
    let rr = restorer(&undo.report.recycled);
    let back: HashSet<&Path> = rr.restored.iter().map(PathBuf::as_path).collect();
    let records: Vec<_> = undo
        .records
        .into_iter()
        .filter(|r| back.contains(r.file.path.as_path()))
        .collect();
    if let Some(s) = st.session_mut().as_mut() {
        s.put_back(records);
    }
    Ok(UndoResult {
        restored: rr.restored.len() as u32,
        failed: rr
            .failed
            .iter()
            .map(|(p, r)| Refusal {
                path: p.to_string_lossy().into_owned(),
                reason: r.clone(),
            })
            .collect(),
        results: results_now(st),
    })
}

#[tauri::command]
pub async fn undo_recycle(state: State<'_, Shared>) -> Result<UndoResult, String> {
    let st = state.inner().clone();
    blocking(move || undo_blocking(&st, dvf_shell::restore)).await
}

/// The path of an active video, or a clear error.
fn video_path(st: &AppState, id: u32) -> Result<PathBuf, String> {
    let s = st.session();
    let path = s
        .as_ref()
        .filter(|s| s.is_video_active(id))
        .and_then(|s| s.videos.get(id as usize))
        .map(|v| v.file.path.clone())
        .ok_or_else(|| format!("Unknown video id {id}."))?;
    drop(s);
    if !path.is_file() {
        return Err(format!("File not found: {}", path.display()));
    }
    Ok(path)
}

#[tauri::command]
pub async fn open_file(state: State<'_, Shared>, id: u32) -> Result<(), String> {
    let st = state.inner().clone();
    blocking(move || {
        let p = video_path(&st, id)?;
        dvf_shell::open(&p).map_err(|e| e.to_string())
    })
    .await
}

#[tauri::command]
pub async fn reveal_file(state: State<'_, Shared>, id: u32) -> Result<(), String> {
    let st = state.inner().clone();
    blocking(move || {
        let p = video_path(&st, id)?;
        dvf_shell::reveal(&p).map_err(|e| e.to_string())
    })
    .await
}

#[tauri::command]
pub async fn copy_text(app: AppHandle, text: String) -> Result<(), String> {
    blocking(move || {
        app.clipboard()
            .write_text(text)
            .map_err(|e| format!("Could not copy: {e}"))
    })
    .await
}

#[tauri::command]
pub async fn clear_cache(state: State<'_, Shared>) -> Result<CacheStatsDto, String> {
    let st = state.inner().clone();
    blocking(move || {
        Ok(Cache::open(&st.paths.cache)
            .map(|c| c.clear().into())
            .unwrap_or_default())
    })
    .await
}

#[tauri::command]
pub async fn get_errors(state: State<'_, Shared>) -> Result<Vec<ScanErrorDto>, String> {
    let st = state.inner().clone();
    blocking(move || {
        Ok(st.session().as_ref().map_or_else(Vec::new, |s| {
            s.errors.iter().map(ScanErrorDto::from).collect()
        }))
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::Paths;
    use crate::testutil::{TempDir, session_with};
    use std::cell::RefCell;

    fn state_with(dir: &Path, session: Session) -> AppState {
        let st = AppState::new(
            Paths::in_dir(dir),
            settings::Settings::default(),
            Err("no ffmpeg in the tests".into()),
        );
        *st.session_mut() = Some(session);
        st
    }

    #[test]
    fn recycle_refuses_changed_file() {
        let d = TempDir::new("guard");
        let same = d.path().join("same.mp4");
        let grown = d.path().join("grown.mp4");
        let touched = d.path().join("touched.mp4");
        let gone = d.path().join("gone.mp4");
        for p in [&same, &grown, &touched, &gone] {
            std::fs::write(p, b"0123456789").unwrap();
        }
        let (session, _) = session_with(&[&same, &grown, &touched, &gone]);
        std::fs::write(&grown, b"0123456789+").unwrap();
        let f = std::fs::File::options().write(true).open(&touched).unwrap();
        f.set_modified(std::time::SystemTime::now() - Duration::from_secs(3600))
            .unwrap();
        drop(f);
        std::fs::remove_file(&gone).unwrap();

        let out = recycle_guard(Some(&session), &[0, 1, 2, 3, 9, 0], file_stamp);
        assert_eq!(out.allowed, vec![(0, same.clone())]);
        let reasons: Vec<(&str, &str)> = out
            .refused
            .iter()
            .map(|r| (r.path.as_str(), r.reason.as_str()))
            .collect();
        let s = |p: &Path| p.to_string_lossy().into_owned();
        let (g, t, x) = (s(&grown), s(&touched), s(&gone));
        assert_eq!(
            reasons,
            vec![
                (g.as_str(), "changed since the scan \u{2014} rescan first"),
                (t.as_str(), REASON_CHANGED),
                (x.as_str(), "file not found"),
                ("video 9", REASON_UNKNOWN),
            ]
        );

        // The recycler sees only the unchanged file; the changed ones are reported as refused.
        let st = state_with(d.path(), session);
        let seen = RefCell::new(Vec::new());
        let r = recycle_blocking(&st, &[1, 2, 0], |paths| {
            seen.borrow_mut().extend_from_slice(paths);
            RecycleReport::default()
        })
        .unwrap();
        assert_eq!(*seen.borrow(), vec![same.clone()]);
        assert_eq!(r.recycled, 0);
        assert_eq!(r.refused.len(), 2);
        assert!(r.refused.iter().all(|x| x.reason == REASON_CHANGED));
        assert!(same.exists() && grown.exists() && touched.exists());

        // All changed: the recycler is never called.
        let r = recycle_blocking(&st, &[1, 2], |_| panic!("recycler called")).unwrap();
        assert_eq!(r.refused.len(), 2);
    }

    #[test]
    fn inactive_id_is_refused() {
        let d = TempDir::new("inactive");
        let a = d.path().join("a.mp4");
        let b = d.path().join("b.mp4");
        std::fs::write(&a, b"1").unwrap();
        std::fs::write(&b, b"2").unwrap();
        let (mut session, _) = session_with(&[&a, &b]);
        session.take_videos(&[1]);
        let out = recycle_guard(Some(&session), &[1], file_stamp);
        assert!(out.allowed.is_empty());
        assert_eq!(out.refused[0].reason, REASON_UNKNOWN);
        assert_eq!(recycle_guard(None, &[0], file_stamp).refused.len(), 1);
    }

    #[test]
    fn dropped_files_map_to_folders() {
        let d = TempDir::new("drop");
        let sub = d.path().join("Sub Folder");
        std::fs::create_dir_all(&sub).unwrap();
        let f = sub.join("clip.mp4");
        std::fs::write(&f, b"x").unwrap();
        let s = |p: &Path| p.to_string_lossy().into_owned();
        let upper = s(&sub).to_uppercase();
        let out = normalize_dropped_paths(&[
            s(&f),
            s(&sub),
            upper,
            s(&d.path().join("missing")),
            s(d.path()),
        ]);
        assert_eq!(out, vec![s(&sub), s(d.path())]);
    }

    #[test]
    fn progress_gate_limits_rate() {
        let g = ProgressGate::default();
        let t0 = Instant::now();
        assert!(g.pass(Phase::Hashing, t0));
        assert!(!g.pass(Phase::Hashing, t0 + Duration::from_millis(50)));
        assert!(g.pass(Phase::Fingerprinting, t0 + Duration::from_millis(60)));
        assert!(!g.pass(Phase::Fingerprinting, t0 + Duration::from_millis(100)));
        assert!(g.pass(Phase::Fingerprinting, t0 + Duration::from_millis(160)));
    }

    /// A fake recycler: every path "moves" to the bin (nothing is touched).
    fn fake_recycle(paths: &[PathBuf]) -> RecycleReport {
        RecycleReport {
            recycled: paths
                .iter()
                .map(|p| RecycledItem::for_tests(p.clone(), 10))
                .collect(),
            refused: Vec::new(),
        }
    }

    /// A fake restorer: every item comes back; the order is recorded.
    fn fake_restore(
        log: &RefCell<Vec<Vec<PathBuf>>>,
    ) -> impl FnOnce(&[RecycledItem]) -> RestoreReport {
        move |items| {
            let paths: Vec<PathBuf> = items.iter().map(|i| i.original.clone()).collect();
            log.borrow_mut().push(paths.clone());
            RestoreReport {
                restored: paths,
                failed: Vec::new(),
            }
        }
    }

    fn four_files(d: &TempDir) -> (AppState, Vec<PathBuf>) {
        let paths: Vec<PathBuf> = ["a.mp4", "b.mp4", "c.mp4", "d.mp4"]
            .iter()
            .map(|n| d.path().join(n))
            .collect();
        for p in &paths {
            std::fs::write(p, b"0123456789").unwrap();
        }
        let refs: Vec<&Path> = paths.iter().map(PathBuf::as_path).collect();
        let (session, _) = session_with(&refs);
        (state_with(d.path(), session), paths)
    }

    #[test]
    fn undo_stack_pops_most_recent_first() {
        let d = TempDir::new("undostack");
        let (st, paths) = four_files(&d);
        let r1 = recycle_blocking(&st, &[1], fake_recycle).unwrap();
        assert_eq!(r1.results.undo_depth, 1);
        assert_eq!(r1.results.undo_count, 1);
        let r2 = recycle_blocking(&st, &[2, 3], fake_recycle).unwrap();
        assert_eq!(r2.results.undo_depth, 2);
        assert_eq!(r2.results.undo_count, 2);
        assert!(r2.results.undo_available);
        assert!(!st.session().as_ref().unwrap().is_video_active(2));

        let log = RefCell::new(Vec::new());
        let u = undo_blocking(&st, fake_restore(&log)).unwrap();
        assert_eq!(u.restored, 2);
        assert_eq!(u.results.undo_depth, 1);
        assert_eq!(u.results.undo_count, 1);
        assert!(st.session().as_ref().unwrap().is_video_active(2));
        assert!(!st.session().as_ref().unwrap().is_video_active(1));
        let u = undo_blocking(&st, fake_restore(&log)).unwrap();
        assert_eq!(u.restored, 1);
        assert_eq!(u.results.undo_depth, 0);
        assert_eq!(u.results.undo_count, 0);
        assert!(!u.results.undo_available);
        assert_eq!(
            *log.borrow(),
            vec![
                vec![paths[2].clone(), paths[3].clone()],
                vec![paths[1].clone()]
            ]
        );
        assert!(st.session().as_ref().unwrap().is_video_active(1));
    }

    #[test]
    fn undo_stack_empty_recycle_pushes_nothing() {
        let d = TempDir::new("undoempty");
        let (st, _) = four_files(&d);
        recycle_blocking(&st, &[0], fake_recycle).unwrap();
        // A recycle that moves nothing (all refused by the shell) pushes no batch.
        let r = recycle_blocking(&st, &[1], |paths| RecycleReport {
            recycled: Vec::new(),
            refused: paths
                .iter()
                .map(|p| (p.clone(), "no".to_string()))
                .collect(),
        })
        .unwrap();
        assert_eq!(r.recycled, 0);
        assert_eq!(r.results.undo_depth, 1);
        assert_eq!(r.results.undo_count, 1);
        // A recycle of an unknown id never reaches the shell and pushes nothing.
        let r = recycle_blocking(&st, &[99], |_| panic!("recycler called")).unwrap();
        assert_eq!(r.results.undo_depth, 1);
    }

    #[test]
    fn undo_stack_cleared_by_new_scan() {
        let d = TempDir::new("undoscan");
        let (st, _) = four_files(&d);
        recycle_blocking(&st, &[0], fake_recycle).unwrap();
        recycle_blocking(&st, &[1], fake_recycle).unwrap();
        assert_eq!(st.undo_info(), (2, 1));
        st.reset_for_scan();
        assert_eq!(st.undo_info(), (0, 0));
        assert!(st.session().is_none());
        let r = results_now(&st);
        assert!(!r.undo_available);
        assert_eq!(r.undo_depth, 0);
    }

    #[test]
    fn undo_rejects_at_depth_0() {
        let d = TempDir::new("undozero");
        let (st, _) = four_files(&d);
        let r = undo_blocking(&st, |_| panic!("restorer called"));
        assert_eq!(r.err().as_deref(), Some(NOTHING_TO_UNDO));
        recycle_blocking(&st, &[0], fake_recycle).unwrap();
        let log = RefCell::new(Vec::new());
        undo_blocking(&st, fake_restore(&log)).unwrap();
        let r = undo_blocking(&st, |_| panic!("restorer called"));
        assert_eq!(r.err().as_deref(), Some(NOTHING_TO_UNDO));
    }

    #[test]
    fn delete_permanently_removes_files_without_undo() {
        let d = TempDir::new("permdel");
        let (st, paths) = four_files(&d);
        // One recycle batch first: the permanent delete must leave it alone.
        recycle_blocking(&st, &[3], fake_recycle).unwrap();
        assert_eq!(st.undo_info(), (1, 1));
        // The file of id 2 changes after the scan: refused, never touched.
        std::fs::write(&paths[2], b"0123456789+").unwrap();

        let r = delete_permanently_blocking(&st, &[0, 2, 3, 9], remove_permanently).unwrap();
        assert_eq!(r.deleted, 1);
        assert_eq!(r.freed_bytes, 10);
        assert!(!paths[0].exists(), "removed from the disk");
        assert!(paths[1].exists() && paths[2].exists());
        let reasons: Vec<&str> = r.refused.iter().map(|x| x.reason.as_str()).collect();
        assert_eq!(reasons, [REASON_CHANGED, REASON_UNKNOWN, REASON_UNKNOWN]);
        assert!(r.failed.is_empty());
        // No undo entry; the earlier batch is still on top.
        assert_eq!(st.undo_info(), (1, 1));
        assert_eq!(r.results.undo_depth, 1);
        // The id leaves the active set: the protocols no longer serve it.
        assert!(!st.session().as_ref().unwrap().is_video_active(0));
        // Undo restores the recycle batch only.
        let log = RefCell::new(Vec::new());
        undo_blocking(&st, fake_restore(&log)).unwrap();
        assert_eq!(*log.borrow(), vec![vec![paths[3].clone()]]);
        assert!(!st.session().as_ref().unwrap().is_video_active(0));
        assert!(st.session().as_ref().unwrap().is_video_active(3));
    }

    #[test]
    fn delete_permanently_read_only_file_fails() {
        let d = TempDir::new("permro");
        let (st, paths) = four_files(&d);
        let mut perm = std::fs::metadata(&paths[1]).unwrap().permissions();
        perm.set_readonly(true);
        std::fs::set_permissions(&paths[1], perm).unwrap();

        let r = delete_permanently_blocking(&st, &[1], remove_permanently).unwrap();
        assert_eq!(r.deleted, 0);
        assert_eq!(r.failed.len(), 1);
        assert!(
            r.failed[0].reason.contains("os error 5"),
            "{}",
            r.failed[0].reason
        );
        assert!(paths[1].exists(), "a read-only file is not deleted");
        // The attribute is not cleared.
        assert!(
            std::fs::metadata(&paths[1])
                .unwrap()
                .permissions()
                .readonly()
        );
        assert!(st.session().as_ref().unwrap().is_video_active(1));

        // A remover error (a locked file) goes to failed with the OS message.
        let r =
            delete_permanently_blocking(&st, &[2], |_| Err(std::io::Error::from_raw_os_error(32)))
                .unwrap();
        assert_eq!(r.failed.len(), 1);
        assert!(r.failed[0].reason.contains("os error 32"));

        // Clean up so the temp folder can go.
        let mut perm = std::fs::metadata(&paths[1]).unwrap().permissions();
        #[allow(clippy::permissions_set_readonly_false)]
        perm.set_readonly(false);
        std::fs::set_permissions(&paths[1], perm).unwrap();
    }

    #[test]
    fn delete_permanently_rejects_while_scanning() {
        let d = TempDir::new("permscan");
        let (st, paths) = four_files(&d);
        *st.scan() = Some(ScanHandle {
            cancel: CancelToken::new(),
            thread: None,
        });
        let r = delete_permanently_blocking(&st, &[0], |_| panic!("remover called"));
        assert!(r.is_err());
        assert!(paths[0].exists());
        *st.scan() = None;
    }

    #[test]
    fn results_follow_the_remembered_rule() {
        let d = TempDir::new("viewrule");
        let paths: Vec<PathBuf> = ["a.mp4", "b.mp4", "c.mp4"]
            .iter()
            .map(|n| d.path().join(n))
            .collect();
        for (i, p) in paths.iter().enumerate() {
            std::fs::write(p, vec![b'x'; 10 * (3 - i)]).unwrap();
        }
        let refs: Vec<&Path> = paths.iter().map(PathBuf::as_path).collect();
        let (session, _) = session_with(&refs);
        let st = state_with(d.path(), session);
        // The settings' rule (largest file): Best is a, the star centre.
        let r = results_now(&st);
        assert_eq!(r.groups[0].reference_id, 0);
        assert_eq!(r.groups[0].reclaimable_bytes, 30);
        st.set_view(View {
            rule: KeepRule::SmallestFile,
            ..st.view()
        });
        let r = results_now(&st);
        assert_eq!(r.groups[0].reference_id, 2);
        assert_eq!(r.groups[0].reclaimable_bytes, 50);
        // recycle and the permanent delete return the Results under the remembered rule.
        let r = recycle_blocking(&st, &[1], fake_recycle).unwrap();
        assert_eq!(r.results.groups[0].reference_id, 2);
        let r = delete_permanently_blocking(&st, &[], |_| panic!("remover called")).unwrap();
        assert_eq!(r.results.groups[0].reference_id, 2);
        assert_eq!(r.deleted, 0);
    }

    #[test]
    fn threshold_is_clamped() {
        assert_eq!(clamp_threshold(10.0), 60.0);
        assert_eq!(clamp_threshold(87.6), 88.0);
        assert_eq!(clamp_threshold(500.0), 100.0);
        assert_eq!(clamp_threshold(f64::NAN), 90.0);
    }
}
