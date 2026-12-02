//! The app state: settings, ffmpeg, the session, the scan handle, Undo and the thumbs.
//!
//! Every lock is short: no lock is held across a decode, a recycle or a dialog.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, RwLock, RwLockReadGuard, RwLockWriteGuard};

use dvf_core::Session;
use dvf_logic::settings::{self, Settings};
use dvf_media::FfmpegTools;
use dvf_model::{CancelToken, VideoRecord};
use dvf_shell::RecycleReport;

use crate::api::View;
use crate::thumbs::ThumbService;

/// The files of the data folder. Every path is injected, so tests pass temp folders.
#[derive(Clone, Debug)]
pub struct Paths {
    pub data_dir: PathBuf,
    pub settings: PathBuf,
    pub cache: PathBuf,
    pub thumbs: PathBuf,
    pub window_state: PathBuf,
}

impl Paths {
    pub fn in_dir(data_dir: &Path) -> Paths {
        Paths {
            data_dir: data_dir.to_path_buf(),
            settings: data_dir.join("settings.json"),
            cache: data_dir.join("cache.sqlite"),
            thumbs: data_dir.join("thumbs"),
            window_state: data_dir.join("window-state.json"),
        }
    }
}

/// The data folder: `DVF_DATA_DIR` when it is set (tests and test runs), else
/// `%LOCALAPPDATA%\DuplicateVideoFinder`, after the start-up migration of
/// [`crate::migrate`]. Call it once, before anything opens a file in the folder and before
/// the WebView starts.
pub fn prepare_data_dir() -> PathBuf {
    if let Some(d) = std::env::var_os("DVF_DATA_DIR").filter(|d| !d.is_empty()) {
        return PathBuf::from(d);
    }
    let local = std::env::var_os("LOCALAPPDATA")
        .filter(|d| !d.is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            std::env::current_exe()
                .ok()
                .and_then(|p| p.parent().map(Path::to_path_buf))
        })
        .unwrap_or_else(std::env::temp_dir);
    let roaming = std::env::var_os("APPDATA")
        .filter(|d| !d.is_empty())
        .map(PathBuf::from);
    crate::migrate::run(&local, roaming.as_deref())
}

/// The running scan.
pub struct ScanHandle {
    pub cancel: CancelToken,
    pub thread: Option<std::thread::JoinHandle<()>>,
}

/// One recycled batch: what one Undo restores.
pub struct UndoRecord {
    pub report: RecycleReport,
    pub records: Vec<VideoRecord>,
}

/// The recycled batches of this scan, most recent last. Undo pops the top one; a new scan
/// clears the stack.
#[derive(Default)]
pub struct UndoStack(Vec<UndoRecord>);

impl UndoStack {
    /// Pushes a batch. A batch that moved no file is not pushed.
    pub fn push(&mut self, rec: UndoRecord) {
        if !rec.report.recycled.is_empty() {
            self.0.push(rec);
        }
    }

    /// Takes the most recent batch.
    pub fn pop(&mut self) -> Option<UndoRecord> {
        self.0.pop()
    }

    /// The number of batches that Undo can restore.
    pub fn depth(&self) -> usize {
        self.0.len()
    }

    /// The files of the batch that the next Undo restores (0 when none).
    pub fn top_count(&self) -> usize {
        self.0.last().map_or(0, |u| u.report.recycled.len())
    }

    pub fn clear(&mut self) {
        self.0.clear();
    }
}

pub struct AppState {
    pub paths: Paths,
    pub settings: Mutex<Settings>,
    pub ffmpeg: Mutex<Result<FfmpegTools, String>>,
    pub session: RwLock<Option<Session>>,
    pub scan: Mutex<Option<ScanHandle>>,
    pub undo: Mutex<UndoStack>,
    /// The threshold, the sort, the Keep rule and its folder of the last `get_results`
    /// (used by recycle, undo and the permanent delete).
    pub view: Mutex<View>,
    pub thumbs: ThumbService,
}

pub type Shared = Arc<AppState>;

fn ffmpeg_dir(s: &Settings) -> Option<PathBuf> {
    let d = s.ffmpeg_dir.trim();
    (!d.is_empty()).then(|| PathBuf::from(d))
}

/// Finds ffmpeg for the settings (the custom folder, the exe folder, then PATH).
pub fn locate_for(s: &Settings) -> Result<FfmpegTools, String> {
    dvf_media::locate(ffmpeg_dir(s).as_deref())
}

impl AppState {
    /// The state with the given settings and ffmpeg result.
    pub fn new(paths: Paths, settings: Settings, ffmpeg: Result<FfmpegTools, String>) -> AppState {
        let thumbs = ThumbService::new(paths.thumbs.clone(), ffmpeg.as_ref().ok().cloned());
        let view = View {
            rule: settings.keep_rule,
            ..View::new(f32::from(settings.threshold), settings.sort)
        };
        AppState {
            paths,
            view: Mutex::new(view),
            settings: Mutex::new(settings),
            ffmpeg: Mutex::new(ffmpeg),
            session: RwLock::new(None),
            scan: Mutex::new(None),
            undo: Mutex::new(UndoStack::default()),
            thumbs,
        }
    }

    /// Loads the settings from the data folder and finds ffmpeg.
    pub fn load(paths: Paths) -> AppState {
        let s = settings::load(&paths.settings);
        let ff = locate_for(&s);
        AppState::new(paths, s, ff)
    }

    pub fn settings(&self) -> MutexGuard<'_, Settings> {
        self.settings.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn ffmpeg(&self) -> MutexGuard<'_, Result<FfmpegTools, String>> {
        self.ffmpeg.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn session(&self) -> RwLockReadGuard<'_, Option<Session>> {
        self.session.read().unwrap_or_else(|e| e.into_inner())
    }

    pub fn session_mut(&self) -> RwLockWriteGuard<'_, Option<Session>> {
        self.session.write().unwrap_or_else(|e| e.into_inner())
    }

    pub fn scan(&self) -> MutexGuard<'_, Option<ScanHandle>> {
        self.scan.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn undo(&self) -> MutexGuard<'_, UndoStack> {
        self.undo.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn view(&self) -> View {
        self.view.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    pub fn set_view(&self, view: View) {
        *self.view.lock().unwrap_or_else(|e| e.into_inner()) = view;
    }

    /// The Undo depth and the files of the top batch.
    pub fn undo_info(&self) -> (usize, usize) {
        let u = self.undo();
        (u.depth(), u.top_count())
    }

    /// A new scan starts from nothing: no session, no Undo batches, no queued thumbs.
    pub fn reset_for_scan(&self) {
        *self.session_mut() = None;
        self.undo().clear();
        self.thumbs.cancel_all();
    }

    pub fn is_scanning(&self) -> bool {
        self.scan().is_some()
    }

    /// Cancels a running scan and the thumb queue (the app is closing).
    pub fn shutdown(&self) {
        if let Some(h) = self.scan().as_ref() {
            h.cancel.cancel();
        }
        self.thumbs.cancel_all();
    }
}
