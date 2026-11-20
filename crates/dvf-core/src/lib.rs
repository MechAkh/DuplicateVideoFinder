//! Discovery, exact hashes, cache, scan, session.
//!
//! No code in this crate deletes, moves or writes a user file. `Session::take_videos` and
//! `Session::put_back` are bookkeeping only; the app recycles through dvf-shell.

pub mod cache;
pub mod discover;
mod exact;
mod scan;
mod session;
pub mod volume;

pub use scan::{EDGE_MIN, ScanAbort, ScanEnv, ScanOptions, scan};
pub use session::Session;

#[cfg(test)]
pub(crate) mod testutil {
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::time::Duration;

    /// A temp folder under %TEMP%, removed on drop.
    pub struct TempDir(PathBuf);

    impl TempDir {
        pub fn new(tag: &str) -> TempDir {
            static N: AtomicU32 = AtomicU32::new(0);
            let p = std::env::temp_dir().join(format!(
                "dvf-core-unit-{tag}-{}-{}",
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

    /// `mklink /J link target` through cmd, with no window (dvf-media's runner).
    pub fn make_junction(link: &Path, target: &Path) -> bool {
        let cmd = std::env::var_os("ComSpec")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(r"C:\Windows\System32\cmd.exe"));
        let args = vec![
            "/c".into(),
            "mklink".into(),
            "/J".into(),
            link.as_os_str().to_owned(),
            target.as_os_str().to_owned(),
        ];
        dvf_media::runner::run_capture(
            &cmd,
            &args,
            Duration::from_secs(20),
            &dvf_model::CancelToken::new(),
        )
        .is_ok()
    }
}
