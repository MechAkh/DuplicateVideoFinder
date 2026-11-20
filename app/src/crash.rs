//! The panic hook: the release exe has no console, so every panic is
//! appended to `crash.log` in the data folder as well.
//!
//! Ported from DuplicateImageFinderV2 (`app\src\crash.rs`). A panic that a
//! worker catches also passes through the hook, so a line here is not always
//! a crash. The log stops growing at [`MAX_LOG_BYTES`].

use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

/// The log is not appended to beyond this size.
pub const MAX_LOG_BYTES: u64 = 1024 * 1024;

/// One log entry (pure, for the test).
pub fn entry(secs: u64, thread: &str, message: &str, location: &str) -> String {
    format!("[{secs}] panic in thread '{thread}' at {location}: {message}\r\n")
}

/// Appends `line` to `log` while the log is under [`MAX_LOG_BYTES`]. Any failure is
/// ignored: the hook must never panic itself.
pub fn append(log: &Path, line: &str) {
    let small = std::fs::metadata(log).map_or(true, |m| m.len() < MAX_LOG_BYTES);
    if !small {
        return;
    }
    if let Some(dir) = log.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(log)
    {
        let _ = f.write_all(line.as_bytes());
    }
}

/// Installs the hook. The default hook still runs after it (stderr in a
/// debug build).
pub fn install(log: PathBuf) {
    let default = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let message = if let Some(s) = info.payload().downcast_ref::<&str>() {
            (*s).to_string()
        } else if let Some(s) = info.payload().downcast_ref::<String>() {
            s.clone()
        } else {
            "(no message)".to_string()
        };
        let location = info
            .location()
            .map(|l| format!("{}:{}", l.file(), l.line()))
            .unwrap_or_else(|| "unknown".into());
        let thread = std::thread::current();
        let secs = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let line = entry(
            secs,
            thread.name().unwrap_or("unnamed"),
            &message,
            &location,
        );
        append(&log, &line);
        default(info);
    }));
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::TempDir;

    #[test]
    fn entry_format() {
        assert_eq!(
            entry(5, "scan-1", "boom", "src/x.rs:3"),
            "[5] panic in thread 'scan-1' at src/x.rs:3: boom\r\n"
        );
    }

    #[test]
    fn append_stops_at_1_mib() {
        let d = TempDir::new("crashlog");
        let log = d.path().join("sub").join("crash.log");
        append(&log, "one\r\n");
        append(&log, "two\r\n");
        assert_eq!(std::fs::read_to_string(&log).unwrap(), "one\r\ntwo\r\n");

        // Just under the limit: one more line still goes in.
        let under = vec![b'x'; MAX_LOG_BYTES as usize - 1];
        std::fs::write(&log, &under).unwrap();
        append(&log, "last\r\n");
        let len = std::fs::metadata(&log).unwrap().len();
        assert_eq!(len, MAX_LOG_BYTES - 1 + 6);
        // At or over the limit: nothing more.
        append(&log, "more\r\n");
        assert_eq!(std::fs::metadata(&log).unwrap().len(), len);
        std::fs::write(&log, vec![b'x'; MAX_LOG_BYTES as usize]).unwrap();
        append(&log, "more\r\n");
        assert_eq!(std::fs::metadata(&log).unwrap().len(), MAX_LOG_BYTES);
    }
}
