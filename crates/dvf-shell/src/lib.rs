//! Open, reveal, Recycle Bin delete and restore.
//!
//! This crate holds the one place in the app that removes a user's file, and
//! the rule is absolute: a file goes to the Recycle Bin or it is refused. It
//! is never deleted permanently. See `recycle.rs` and `docs/probes-shell.md`.
//!
//! All COM work runs on a thread this crate owns ([`on_sta`]), because the
//! caller may be a worker thread with an unknown COM state.

mod binlimit;
mod open;
mod recycle;
mod reveal;

pub use open::open;
pub use recycle::{RecycleReport, RecycledItem, RestoreReport, recycle, recycle_allowed, restore};
pub use reveal::{reveal, reveal_args};

use std::ffi::{OsStr, OsString};
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::path::Path;

use windows::Win32::System::Com::{
    COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoInitializeEx, CoUninitialize,
};

/// Runs `f` on a new thread with a single-threaded COM apartment, and joins it
/// before returning. Every COM object must be created and dropped inside `f`.
pub(crate) fn on_sta<T, F>(f: F) -> Result<T, String>
where
    F: FnOnce() -> T + Send + 'static,
    T: Send + 'static,
{
    let handle = std::thread::Builder::new()
        .name("dvf-shell-com".into())
        .spawn(move || {
            // SAFETY: a fresh thread; balanced by CoUninitialize below.
            let hr =
                unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) };
            if hr.is_err() {
                return Err(format!(
                    "cannot start COM: {}",
                    windows::core::Error::from(hr).message()
                ));
            }
            let out = f();
            // SAFETY: matches the successful CoInitializeEx on this thread.
            unsafe { CoUninitialize() };
            Ok(out)
        })
        .map_err(|e| format!("cannot start the shell thread: {e}"))?;
    handle
        .join()
        .map_err(|_| "the shell thread panicked".to_string())?
}

/// The path as the shell wants it: a `\\?\C:\…` path becomes `C:\…` and a
/// `\\?\UNC\server\share…` path becomes `\\server\share…`. Other paths are
/// returned unchanged.
pub(crate) fn shell_path(path: &Path) -> OsString {
    let w: Vec<u16> = path.as_os_str().encode_wide().collect();
    let unc: Vec<u16> = r"\\?\UNC\".encode_utf16().collect();
    let verbatim: Vec<u16> = r"\\?\".encode_utf16().collect();
    if w.len() > unc.len() && w[..unc.len()].eq_ignore_ascii_case_u16(&unc) {
        let mut out: Vec<u16> = r"\\".encode_utf16().collect();
        out.extend_from_slice(&w[unc.len()..]);
        return OsString::from_wide(&out);
    }
    if w.len() >= verbatim.len() + 2
        && w[..verbatim.len()] == verbatim[..]
        && w[verbatim.len() + 1] == u16::from(b':')
    {
        return OsString::from_wide(&w[verbatim.len()..]);
    }
    path.as_os_str().to_owned()
}

/// A NUL-terminated UTF-16 copy of `s`, for a `PCWSTR`.
pub(crate) fn to_wide(s: &OsStr) -> Vec<u16> {
    s.encode_wide().chain(std::iter::once(0)).collect()
}

trait EqIgnoreAsciiCaseU16 {
    fn eq_ignore_ascii_case_u16(&self, other: &[u16]) -> bool;
}

impl EqIgnoreAsciiCaseU16 for [u16] {
    fn eq_ignore_ascii_case_u16(&self, other: &[u16]) -> bool {
        let low = |c: u16| {
            if (u16::from(b'A')..=u16::from(b'Z')).contains(&c) {
                c + 32
            } else {
                c
            }
        };
        self.len() == other.len() && self.iter().zip(other).all(|(a, b)| low(*a) == low(*b))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn shell_path_strips_verbatim_prefixes() {
        assert_eq!(
            shell_path(Path::new(r"\\?\C:\a b\c.mp4")),
            OsString::from(r"C:\a b\c.mp4")
        );
        assert_eq!(
            shell_path(Path::new(r"\\?\UNC\srv\share\x.mp4")),
            OsString::from(r"\\srv\share\x.mp4")
        );
        assert_eq!(
            shell_path(Path::new(r"\\?\unc\srv\share\x.mp4")),
            OsString::from(r"\\srv\share\x.mp4")
        );
        assert_eq!(
            shell_path(Path::new(r"C:\x.mp4")),
            OsString::from(r"C:\x.mp4")
        );
        assert_eq!(
            shell_path(&PathBuf::from(r"\\srv\share\x.mp4")),
            OsString::from(r"\\srv\share\x.mp4")
        );
    }

    #[test]
    fn on_sta_returns_the_value() {
        assert_eq!(on_sta(|| 41 + 1), Ok(42));
    }
}
