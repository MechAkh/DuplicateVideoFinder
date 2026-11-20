//! Finds ffmpeg.exe and ffprobe.exe.

use std::path::{Path, PathBuf};
use std::time::Duration;

use dvf_model::CancelToken;

use crate::runner;

/// The two FFmpeg programs, and the first line of `ffmpeg -version`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FfmpegTools {
    pub ffmpeg: PathBuf,
    pub ffprobe: PathBuf,
    pub version: String,
}

const VERSION_TIMEOUT: Duration = Duration::from_secs(10);

/// The folders searched, in order: the custom folder, the folder of the current exe, then PATH.
fn candidate_dirs(custom_dir: Option<&Path>) -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Some(d) = custom_dir {
        dirs.push(d.to_path_buf());
    }
    if let Some(d) = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(Path::to_path_buf))
    {
        dirs.push(d);
    }
    if let Some(path) = std::env::var_os("PATH") {
        dirs.extend(std::env::split_paths(&path).filter(|p| !p.as_os_str().is_empty()));
    }
    dirs
}

/// Finds a folder that holds both ffmpeg.exe and ffprobe.exe, and runs `ffmpeg -version`.
pub fn locate(custom_dir: Option<&Path>) -> Result<FfmpegTools, String> {
    let mut last_error = None;
    for dir in candidate_dirs(custom_dir) {
        let ffmpeg = dir.join("ffmpeg.exe");
        let ffprobe = dir.join("ffprobe.exe");
        if !ffmpeg.is_file() || !ffprobe.is_file() {
            continue;
        }
        let out = runner::run_capture(
            &ffmpeg,
            &runner::os_args(["-hide_banner", "-version"]),
            VERSION_TIMEOUT,
            &CancelToken::new(),
        );
        match out {
            Ok(bytes) => {
                let text = String::from_utf8_lossy(&bytes);
                let version = text.lines().next().unwrap_or("").trim().to_string();
                return Ok(FfmpegTools {
                    ffmpeg,
                    ffprobe,
                    version,
                });
            }
            Err(e) => last_error = Some(format!("{}: {}", ffmpeg.display(), e.message)),
        }
    }
    Err(last_error.unwrap_or_else(|| {
        "ffmpeg.exe and ffprobe.exe were not found (custom folder, the app folder, PATH)".into()
    }))
}
