//! Open a file in its default program.

use std::io;
use std::path::Path;

use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
use windows::core::{PCWSTR, w};

use crate::{on_sta, shell_path, to_wide};

/// Opens `path` with its default program (`ShellExecuteW`, verb "open").
///
/// A missing file gives `ErrorKind::NotFound` and no shell dialog. The program
/// that starts does not join any Job Object of this app.
pub fn open(path: &Path) -> io::Result<()> {
    if std::fs::symlink_metadata(path).is_err() {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!("file not found: {}", path.display()),
        ));
    }
    let file = to_wide(&shell_path(path));
    let code = on_sta(move || {
        // SAFETY: `file` is NUL-terminated and outlives the call.
        let h = unsafe {
            ShellExecuteW(
                None,
                w!("open"),
                PCWSTR(file.as_ptr()),
                PCWSTR::null(),
                PCWSTR::null(),
                SW_SHOWNORMAL,
            )
        };
        h.0 as isize
    })
    .map_err(io::Error::other)?;
    // ShellExecuteW returns a value greater than 32 on success, else an error code.
    if code > 32 {
        Ok(())
    } else {
        Err(io::Error::other(format!(
            "cannot open {}: ShellExecute error {code}",
            path.display()
        )))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn open_missing_file_is_not_found() {
        let err = open(Path::new(r"C:\definitely\not\here\dvf-shell-missing.mp4")).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::NotFound);
    }
}
