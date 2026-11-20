//! Show a file selected in Explorer.

use std::ffi::OsString;
use std::io;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::shell_path;

/// The argument for `explorer.exe`: exactly `/select,"<path>"`.
///
/// The quotes go around the path only. Explorer's command line parser is not
/// the C runtime's: a whole-argument quote (`"/select,C:\a b\c.mp4"`, which a
/// list-to-command-line join produces for any path with a space) makes it
/// open the Documents folder instead. A `\\?\` prefix is removed, because
/// Explorer does not take it.
pub fn reveal_args(path: &Path) -> OsString {
    let mut arg = OsString::from("/select,\"");
    arg.push(shell_path(path));
    arg.push("\"");
    arg
}

/// Opens an Explorer window with `path` selected.
///
/// Explorer is started as an ordinary child (no Job Object of this app), so
/// it stays open when the app closes. A missing file gives
/// `ErrorKind::NotFound` and starts nothing.
pub fn reveal(path: &Path) -> io::Result<()> {
    if std::fs::symlink_metadata(path).is_err() {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!("file not found: {}", path.display()),
        ));
    }
    // The full path, so that no explorer.exe in the current folder is found first.
    let explorer = std::env::var_os("WINDIR")
        .map(|w| PathBuf::from(w).join("explorer.exe"))
        .filter(|p| p.is_file())
        .unwrap_or_else(|| PathBuf::from("explorer.exe"));
    // `raw_arg` hands the string to CreateProcess verbatim; `arg` would quote it whole.
    Command::new(explorer)
        .raw_arg(reveal_args(path))
        .spawn()
        .map(drop)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reveal_args_quotes_path_only() {
        assert_eq!(
            reveal_args(Path::new(r"C:\a b\c,d.mp4")),
            OsString::from(r#"/select,"C:\a b\c,d.mp4""#)
        );
        assert_eq!(
            reveal_args(Path::new(r"D:\Vidéos\日本語 ünï\клип.mkv")),
            OsString::from(r#"/select,"D:\Vidéos\日本語 ünï\клип.mkv""#)
        );
        assert_eq!(
            reveal_args(Path::new(r"C:\x\it's 100% #1 [cut] & more.mp4")),
            OsString::from(r#"/select,"C:\x\it's 100% #1 [cut] & more.mp4""#)
        );
        // The verbatim prefix is removed; Explorer does not take it.
        assert_eq!(
            reveal_args(Path::new(r"\\?\C:\a b\c.mp4")),
            OsString::from(r#"/select,"C:\a b\c.mp4""#)
        );
    }

    #[test]
    fn reveal_missing_file_is_not_found() {
        let err = reveal(Path::new(r"C:\definitely\not\here\dvf-shell-missing.mp4")).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::NotFound);
    }
}
