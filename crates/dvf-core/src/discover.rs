//! Discovery: the video files under the chosen folders (spec §6.1).

use std::collections::HashSet;
use std::fs;
use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
use std::os::windows::io::AsRawHandle;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use dvf_model::{CancelToken, ErrorKind, FileEntry, ScanError};
use windows_sys::Win32::Storage::FileSystem::{
    BY_HANDLE_FILE_INFORMATION, FILE_FLAG_BACKUP_SEMANTICS, GetFileInformationByHandle,
};

/// The video extensions, lower case.
pub const EXTENSIONS: [&str; 20] = [
    "mp4", "m4v", "mkv", "avi", "mov", "webm", "wmv", "flv", "mpg", "mpeg", "m2ts", "mts", "ts",
    "3gp", "3g2", "asf", "vob", "ogv", "divx", "f4v",
];

/// The result of a walk. `files` is sorted by path.
#[derive(Debug, Default)]
pub struct Discovered {
    pub files: Vec<FileEntry>,
    pub errors: Vec<ScanError>,
    pub skipped_same_file: u32,
    /// Online-only (cloud placeholder) video files, never opened. Not errors.
    pub skipped_online: u32,
}

/// `FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS`, `FILE_ATTRIBUTE_RECALL_ON_OPEN` and
/// `FILE_ATTRIBUTE_OFFLINE`: reading such a file makes OneDrive download it.
const PLACEHOLDER_ATTRS: u32 = 0x40_0000 | 0x4_0000 | 0x1000;

/// True for a cloud placeholder (online-only) file.
pub fn is_placeholder(attrs: u32) -> bool {
    attrs & PLACEHOLDER_ATTRS != 0
}

/// The system folders that a walk never enters (a root is scanned as given).
fn is_system_dir(path: &Path) -> bool {
    path.file_name().and_then(|n| n.to_str()).is_some_and(|n| {
        n.eq_ignore_ascii_case("$RECYCLE.BIN")
            || n.eq_ignore_ascii_case("System Volume Information")
    })
}

/// The identity of a file or folder: the volume serial number and the file index.
pub(crate) type FileId = (u32, u64);

/// Opens `path` with no access rights (a folder needs backup semantics) and reads its identity.
/// Links and junctions are followed.
pub(crate) fn file_id(path: &Path) -> std::io::Result<FileId> {
    let f = fs::OpenOptions::new()
        .access_mode(0)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
        .open(path)?;
    // SAFETY: the info struct is plain data; zero is a valid value.
    let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
    // SAFETY: the handle is open for the duration of the call.
    let ok = unsafe { GetFileInformationByHandle(f.as_raw_handle(), &mut info) };
    if ok == 0 {
        return Err(std::io::Error::last_os_error());
    }
    let index = (u64::from(info.nFileIndexHigh) << 32) | u64::from(info.nFileIndexLow);
    Ok((info.dwVolumeSerialNumber, index))
}

pub(crate) fn is_video(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| EXTENSIONS.iter().any(|x| x.eq_ignore_ascii_case(e)))
}

pub(crate) fn mtime_ns(md: &fs::Metadata) -> i64 {
    match md.modified() {
        Ok(t) => match t.duration_since(UNIX_EPOCH) {
            Ok(d) => i64::try_from(d.as_nanos()).unwrap_or(i64::MAX),
            Err(e) => -i64::try_from(e.duration().as_nanos()).unwrap_or(i64::MAX),
        },
        Err(_) => 0,
    }
}

fn io_error(path: &Path, what: &str, e: &std::io::Error) -> ScanError {
    ScanError {
        path: path.to_path_buf(),
        kind: ErrorKind::Io,
        message: format!("{what}: {e}"),
    }
}

struct Walk<'a> {
    recursive: bool,
    cancel: &'a CancelToken,
    on_file: &'a mut dyn FnMut(usize),
    visited_dirs: HashSet<FileId>,
    found: Vec<(PathBuf, fs::Metadata)>,
    errors: Vec<ScanError>,
    skipped_online: u32,
}

impl Walk<'_> {
    fn dir(&mut self, dir: &Path) {
        if self.cancel.is_cancelled() {
            return;
        }
        match file_id(dir) {
            Ok(id) => {
                if !self.visited_dirs.insert(id) {
                    // A junction loop, an alias or a folder given twice: walked already.
                    return;
                }
            }
            Err(e) => {
                self.errors
                    .push(io_error(dir, "cannot open the folder", &e));
                return;
            }
        }
        let rd = match fs::read_dir(dir) {
            Ok(rd) => rd,
            Err(e) => {
                self.errors
                    .push(io_error(dir, "cannot read the folder", &e));
                return;
            }
        };
        // The entry type and attributes come from the directory listing, with no
        // extra open (on Windows `DirEntry::metadata` uses the find data).
        let mut entries: Vec<(PathBuf, Option<fs::FileType>, u32)> = Vec::new();
        for ent in rd {
            match ent {
                Ok(ent) => {
                    let attrs = ent.metadata().map(|m| m.file_attributes()).unwrap_or(0);
                    entries.push((ent.path(), ent.file_type().ok(), attrs));
                }
                Err(e) => self
                    .errors
                    .push(io_error(dir, "cannot read the folder", &e)),
            }
        }
        entries.sort_by(|a, b| a.0.cmp(&b.0));
        let mut subdirs = Vec::new();
        for (p, ft, attrs) in entries {
            if self.cancel.is_cancelled() {
                return;
            }
            let link = match ft {
                // A plain folder: recurse with no call.
                Some(t) if t.is_dir() && !t.is_symlink() => {
                    if self.recursive && !is_system_dir(&p) {
                        subdirs.push(p);
                    }
                    continue;
                }
                // A plain file that is not a video: skip with no call.
                Some(t) if t.is_file() && !t.is_symlink() && !is_video(&p) => continue,
                // An online-only video: counted, never opened.
                Some(t) if t.is_file() && !t.is_symlink() && is_placeholder(attrs) => {
                    self.skipped_online += 1;
                    continue;
                }
                Some(t) => t.is_symlink(),
                None => true,
            };
            // A link that is not a video name only matters as a folder to recurse into.
            if link && !self.recursive && !is_video(&p) {
                continue;
            }
            // `metadata` follows symlinks and junctions.
            let md = match fs::metadata(&p) {
                Ok(md) => md,
                Err(e) => {
                    // A dangling link, or an entry that went away during the walk.
                    if is_video(&p) {
                        self.errors.push(io_error(&p, "cannot read the file", &e));
                    }
                    continue;
                }
            };
            if md.is_dir() {
                if self.recursive && !is_system_dir(&p) {
                    subdirs.push(p);
                }
            } else if md.is_file() && is_video(&p) && is_placeholder(md.file_attributes()) {
                self.skipped_online += 1;
            } else if md.is_file() && is_video(&p) {
                self.found.push((p, md));
                (self.on_file)(self.found.len());
            }
        }
        for d in subdirs {
            self.dir(&d);
        }
    }
}

/// Walks `folders`. A folder that cannot be read becomes an Io error and the walk goes on.
/// A file whose identity was already seen is skipped and counted; a 0-byte file is an error.
/// `on_file` gets the running count of the files found.
pub fn discover(
    folders: &[PathBuf],
    recursive: bool,
    cancel: &CancelToken,
    on_file: &mut dyn FnMut(usize),
) -> Discovered {
    let mut walk = Walk {
        recursive,
        cancel,
        on_file,
        visited_dirs: HashSet::new(),
        found: Vec::new(),
        errors: Vec::new(),
        skipped_online: 0,
    };
    for f in folders {
        let abs = std::path::absolute(f).unwrap_or_else(|_| f.clone());
        walk.dir(&abs);
    }
    let Walk {
        mut found,
        mut errors,
        skipped_online,
        ..
    } = walk;

    // Sorted by path, so that the copy that is kept, and the ids, never depend on the walk order.
    found.sort_by(|a, b| a.0.cmp(&b.0));
    let mut seen: HashSet<FileId> = HashSet::new();
    let mut out = Discovered {
        skipped_online,
        ..Discovered::default()
    };
    for (path, md) in found {
        if cancel.is_cancelled() {
            break;
        }
        match file_id(&path) {
            Ok(id) => {
                if !seen.insert(id) {
                    out.skipped_same_file += 1;
                    continue;
                }
            }
            Err(e) => {
                errors.push(io_error(&path, "cannot open the file", &e));
                continue;
            }
        }
        if md.len() == 0 {
            errors.push(ScanError {
                path,
                kind: ErrorKind::Unreadable,
                message: "empty file".into(),
            });
            continue;
        }
        out.files.push(FileEntry {
            size: md.len(),
            mtime_ns: mtime_ns(&md),
            path,
        });
    }
    errors.sort_by(|a, b| a.path.cmp(&b.path));
    out.errors = errors;
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::TempDir;

    fn run(folders: &[PathBuf], recursive: bool) -> Discovered {
        discover(folders, recursive, &CancelToken::new(), &mut |_| {})
    }

    #[test]
    #[ignore = "timing: 20,000 non-video files; run with --release -- --ignored --nocapture"]
    fn discover_skips_non_videos_cheaply() {
        let tmp = TempDir::new("many");
        for d in 0..20 {
            let sub = tmp.path().join(format!("photos {d}"));
            fs::create_dir_all(&sub).unwrap();
            for i in 0..1000 {
                fs::write(sub.join(format!("img_{i:04}.jpg")), b"jpeg").unwrap();
            }
        }
        for i in 0..10 {
            fs::write(tmp.path().join(format!("v{i}.mp4")), b"video").unwrap();
        }
        let mut best = f64::INFINITY;
        for _ in 0..3 {
            let t = std::time::Instant::now();
            let d = run(&[tmp.path().to_path_buf()], true);
            best = best.min(t.elapsed().as_secs_f64());
            assert_eq!(d.files.len(), 10);
        }
        println!(
            "discover over 20,000 non-video files + 10 videos: {:.1} ms (best of 3)",
            best * 1000.0
        );
    }

    #[test]
    fn extensions_are_case_insensitive() {
        assert!(is_video(Path::new("a.MP4")));
        assert!(is_video(Path::new("a.Mkv")));
        assert!(is_video(Path::new("a.3g2")));
        assert!(!is_video(Path::new("a.txt")));
        assert!(!is_video(Path::new("mp4")));
    }

    #[test]
    fn discovers_long_and_unicode_paths() {
        let tmp = TempDir::new("long");
        let mut deep = tmp.path().to_path_buf();
        // More than 260 characters in total, with awkward characters in the names.
        for i in 0..6 {
            deep.push(format!(
                "folder {i} ünïcødé [x] & 'q', 50% #{i} — 長い名前のフォルダ"
            ));
        }
        fs::create_dir_all(&deep).unwrap();
        let file = deep.join("clip ☃ [1] & 'a', 100% #2.mp4");
        fs::write(&file, b"not really a video").unwrap();
        fs::write(deep.join("notes.txt"), b"x").unwrap();
        assert!(file.as_os_str().len() > 260, "{}", file.display());

        let d = run(&[tmp.path().to_path_buf()], true);
        assert_eq!(d.files.len(), 1, "{:?}", d.errors);
        assert_eq!(d.files[0].path, file);
        assert_eq!(d.files[0].size, 18);
        assert!(d.errors.is_empty());

        // Not recursive: nothing directly in the root.
        assert!(run(&[tmp.path().to_path_buf()], false).files.is_empty());
    }

    #[test]
    fn hardlink_counted_as_same_file() {
        let tmp = TempDir::new("hardlink");
        let a = tmp.path().join("a.mp4");
        fs::write(&a, b"0123456789").unwrap();
        fs::hard_link(&a, tmp.path().join("b.mp4")).unwrap();
        fs::write(tmp.path().join("c.mp4"), b"0123456789").unwrap();

        // The same folder given twice changes nothing.
        let d = run(&[tmp.path().to_path_buf(), tmp.path().to_path_buf()], true);
        let names: Vec<_> = d
            .files
            .iter()
            .map(|f| f.path.file_name().unwrap().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names, ["a.mp4", "c.mp4"]);
        assert_eq!(d.skipped_same_file, 1);
    }

    #[test]
    fn zero_byte_file_is_an_error() {
        let tmp = TempDir::new("empty");
        fs::write(tmp.path().join("e.mp4"), b"").unwrap();
        let d = run(&[tmp.path().to_path_buf()], true);
        assert!(d.files.is_empty());
        assert_eq!(d.errors.len(), 1);
        assert_eq!(d.errors[0].message, "empty file");
    }

    #[test]
    fn missing_folder_is_an_io_error() {
        let tmp = TempDir::new("missing");
        let d = run(&[tmp.path().join("nope")], true);
        assert_eq!(d.errors.len(), 1);
        assert_eq!(d.errors[0].kind, ErrorKind::Io);
    }

    #[test]
    fn is_placeholder_bits() {
        assert!(is_placeholder(0x40_0000));
        assert!(is_placeholder(0x4_0000));
        assert!(is_placeholder(0x1000));
        assert!(is_placeholder(0x1000 | 0x20));
        assert!(!is_placeholder(0));
        assert!(!is_placeholder(0x20 | 0x80 | 0x10 | 0x400));
    }

    #[test]
    fn skips_recycle_bin_and_svi_dirs_case_insensitive() {
        let tmp = TempDir::new("sysdirs");
        for d in ["$Recycle.Bin", "system volume information", "normal"] {
            let sub = tmp.path().join(d);
            fs::create_dir_all(&sub).unwrap();
            fs::write(sub.join("x.mp4"), b"video").unwrap();
        }
        let d = run(&[tmp.path().to_path_buf()], true);
        let names: Vec<_> = d
            .files
            .iter()
            .map(|f| f.path.strip_prefix(tmp.path()).unwrap().to_path_buf())
            .collect();
        assert_eq!(names, [Path::new("normal").join("x.mp4")]);
        assert!(d.errors.is_empty(), "{:?}", d.errors);
    }

    #[test]
    fn root_named_recycle_bin_is_scanned() {
        let tmp = TempDir::new("rootbin");
        let root = tmp.path().join("$RECYCLE.BIN");
        fs::create_dir_all(&root).unwrap();
        fs::write(root.join("x.mp4"), b"video").unwrap();
        let d = run(std::slice::from_ref(&root), true);
        assert_eq!(d.files.len(), 1, "{:?}", d.errors);
        assert_eq!(d.files[0].path, root.join("x.mp4"));
    }

    #[test]
    fn offline_file_is_skipped_and_counted() {
        use std::os::windows::ffi::OsStrExt;
        use windows_sys::Win32::Storage::FileSystem::{FILE_ATTRIBUTE_OFFLINE, SetFileAttributesW};
        let tmp = TempDir::new("offline");
        let off = tmp.path().join("cloud.mp4");
        fs::write(&off, b"video").unwrap();
        fs::write(tmp.path().join("local.mp4"), b"video").unwrap();
        let wide: Vec<u16> = off.as_os_str().encode_wide().chain([0]).collect();
        // SAFETY: a NUL-terminated path that lives across the call.
        let ok = unsafe { SetFileAttributesW(wide.as_ptr(), FILE_ATTRIBUTE_OFFLINE) };
        assert_ne!(ok, 0, "SetFileAttributesW failed");
        assert!(is_placeholder(
            fs::metadata(&off).unwrap().file_attributes()
        ));

        let d = run(&[tmp.path().to_path_buf()], true);
        let names: Vec<_> = d
            .files
            .iter()
            .map(|f| f.path.file_name().unwrap().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names, ["local.mp4"]);
        assert_eq!(d.skipped_online, 1);
        assert!(d.errors.is_empty(), "{:?}", d.errors);
    }

    #[test]
    fn junction_loop_terminates() {
        let tmp = TempDir::new("junction");
        let root = tmp.path().join("root");
        fs::create_dir_all(root.join("sub")).unwrap();
        fs::write(root.join("a.mp4"), b"aaaa").unwrap();
        fs::write(root.join("sub").join("b.mp4"), b"bbbb").unwrap();
        let link = root.join("sub").join("loop");
        assert!(
            crate::testutil::make_junction(&link, &root),
            "mklink /J failed (it needs no admin rights)"
        );
        assert!(
            fs::metadata(link.join("a.mp4")).is_ok(),
            "the junction does not resolve"
        );
        let d = run(std::slice::from_ref(&root), true);
        let names: Vec<_> = d
            .files
            .iter()
            .map(|f| f.path.strip_prefix(&root).unwrap().to_path_buf())
            .collect();
        assert_eq!(
            names,
            [PathBuf::from("a.mp4"), Path::new("sub").join("b.mp4")]
        );
        assert_eq!(d.skipped_same_file, 0);
    }
}
