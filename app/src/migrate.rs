//! The data folder at start-up, before anything opens a file in it and before the WebView
//! starts.
//!
//! The data folder is `%LOCALAPPDATA%\DuplicateVideoFinder`. Two older layouts can be on disk:
//!
//! - a folder of that name without the marker `app-data.json`: data of the earlier Python
//!   version (retired), in its own format (`fingerprints.sqlite3`, `settings.json`). It is
//!   renamed to `DuplicateVideoFinder.python-backup` (then `-2`, `-3`, …), never deleted;
//! - `%LOCALAPPDATA%\DuplicateVideoFinderV2`, the folder of the 2.0 and 2.1 builds: it is
//!   renamed to the new name, with its settings, cache, thumbs and window state.
//!
//! Then the folder is created and the marker written. An empty `%APPDATA%\DuplicateVideoFinderV2`
//! (made by the window-state plugin under the old identifier) is removed.
//!
//! Every step is best effort: a failure never stops the app. [`plan`] decides the steps from
//! what exists; [`apply`] carries them out.

use std::path::{Path, PathBuf};

/// The folder name of the data folder and of the Tauri identifier.
pub const APP_NAME: &str = "DuplicateVideoFinder";
/// The marker file that says the data folder belongs to this app.
pub const MARKER: &str = "app-data.json";
/// The suffix of the folder name of the 2.0 and 2.1 builds.
const OLD_SUFFIX: &str = "V2";
/// The most backup names tried (`.python-backup`, `-2` … `-N`).
const MAX_BACKUPS: u32 = 1000;

/// One step of the migration.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Step {
    /// Rename foreign (Python) data aside. When it fails, the steps after it are skipped, so
    /// that the foreign folder never gets the marker.
    Backup { from: PathBuf, to: PathBuf },
    /// Rename the folder of the 2.0/2.1 builds to the new name. A failure is ignored: the app
    /// then starts with fresh data.
    Adopt { from: PathBuf, to: PathBuf },
    /// Create the data folder (and its parents).
    CreateDir(PathBuf),
    /// Write the marker file.
    WriteMarker(PathBuf),
    /// Remove a folder only when it is empty.
    RemoveIfEmpty(PathBuf),
}

/// The marker's content.
pub fn marker_json() -> String {
    format!("{{\"app\": \"{APP_NAME}\", \"format\": 1}}\n")
}

/// The first free backup name next to the data folder, or `None` when all are taken.
fn free_backup(local: &Path, exists: &impl Fn(&Path) -> bool) -> Option<PathBuf> {
    (1..=MAX_BACKUPS)
        .map(|n| match n {
            1 => local.join(format!("{APP_NAME}.python-backup")),
            n => local.join(format!("{APP_NAME}.python-backup-{n}")),
        })
        .find(|p| !exists(p))
}

/// The steps for the folders that exist. `local` is the parent of the data folder
/// (`%LOCALAPPDATA%`), `roaming` that of Tauri's config folder (`%APPDATA%`), and `exists`
/// says whether a path exists. Pure: it reads nothing but `exists`.
pub fn plan(local: &Path, roaming: Option<&Path>, exists: impl Fn(&Path) -> bool) -> Vec<Step> {
    let new = local.join(APP_NAME);
    let old = local.join(format!("{APP_NAME}{OLD_SUFFIX}"));
    let marker = new.join(MARKER);
    let mut steps = Vec::new();

    let mut new_exists = exists(&new);
    let has_marker = new_exists && exists(&marker);
    if new_exists && !has_marker {
        match free_backup(local, &exists) {
            Some(to) => {
                steps.push(Step::Backup {
                    from: new.clone(),
                    to,
                });
                new_exists = false;
            }
            // No free name: leave everything as it is, and never mark the foreign folder.
            None => return steps,
        }
    }
    if !new_exists && exists(&old) {
        steps.push(Step::Adopt {
            from: old,
            to: new.clone(),
        });
    }
    steps.push(Step::CreateDir(new));
    if !has_marker {
        steps.push(Step::WriteMarker(marker));
    }
    if let Some(roaming) = roaming {
        let old_cfg = roaming.join(format!("{APP_NAME}{OLD_SUFFIX}"));
        if exists(&old_cfg) {
            steps.push(Step::RemoveIfEmpty(old_cfg));
        }
    }
    steps
}

/// Carries out the steps, best effort. Returns the steps that failed (for the tests).
pub fn apply(steps: &[Step]) -> Vec<Step> {
    let mut failed = Vec::new();
    for step in steps {
        let ok = match step {
            Step::Backup { from, to } | Step::Adopt { from, to } => {
                std::fs::rename(from, to).is_ok()
            }
            Step::CreateDir(p) => std::fs::create_dir_all(p).is_ok(),
            Step::WriteMarker(p) => std::fs::write(p, marker_json()).is_ok(),
            // `remove_dir` fails on a folder that is not empty, which is what is wanted.
            Step::RemoveIfEmpty(p) => std::fs::remove_dir(p).is_ok(),
        };
        if !ok {
            failed.push(step.clone());
            if matches!(step, Step::Backup { .. }) {
                break;
            }
        }
    }
    failed
}

/// Plans and applies the migration against the real file system. Returns the data folder.
pub fn run(local: &Path, roaming: Option<&Path>) -> PathBuf {
    let steps = plan(local, roaming, |p| p.exists());
    let _ = apply(&steps);
    local.join(APP_NAME)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::TempDir;
    use std::collections::HashSet;

    fn set(paths: &[&Path]) -> HashSet<PathBuf> {
        paths.iter().map(|p| p.to_path_buf()).collect()
    }

    fn l() -> PathBuf {
        PathBuf::from(r"C:\L")
    }

    fn r() -> PathBuf {
        PathBuf::from(r"C:\R")
    }

    #[test]
    fn plan_fresh_install_creates_and_marks() {
        let s = plan(&l(), Some(&r()), |_| false);
        assert_eq!(
            s,
            vec![
                Step::CreateDir(l().join(APP_NAME)),
                Step::WriteMarker(l().join(APP_NAME).join(MARKER)),
            ]
        );
    }

    #[test]
    fn plan_marked_folder_is_left_alone() {
        let new = l().join(APP_NAME);
        let fs = set(&[&new, &new.join(MARKER), &l().join("DuplicateVideoFinderV2")]);
        let s = plan(&l(), None, |p| fs.contains(p));
        assert_eq!(s, vec![Step::CreateDir(new)]);
    }

    #[test]
    fn plan_adopts_the_v2_folder() {
        let old = l().join("DuplicateVideoFinderV2");
        let fs = set(&[&old]);
        let s = plan(&l(), None, |p| fs.contains(p));
        let new = l().join(APP_NAME);
        assert_eq!(
            s,
            vec![
                Step::Adopt {
                    from: old,
                    to: new.clone()
                },
                Step::CreateDir(new.clone()),
                Step::WriteMarker(new.join(MARKER)),
            ]
        );
    }

    #[test]
    fn plan_backs_up_python_data_then_adopts() {
        let new = l().join(APP_NAME);
        let old = l().join("DuplicateVideoFinderV2");
        let b1 = l().join("DuplicateVideoFinder.python-backup");
        let b2 = l().join("DuplicateVideoFinder.python-backup-2");
        let fs = set(&[&new, &new.join("fingerprints.sqlite3"), &old, &b1, &b2]);
        let s = plan(&l(), None, |p| fs.contains(p));
        assert_eq!(
            s,
            vec![
                Step::Backup {
                    from: new.clone(),
                    to: l().join("DuplicateVideoFinder.python-backup-3"),
                },
                Step::Adopt {
                    from: old,
                    to: new.clone()
                },
                Step::CreateDir(new.clone()),
                Step::WriteMarker(new.join(MARKER)),
            ]
        );
    }

    #[test]
    fn plan_no_free_backup_name_changes_nothing() {
        let new = l().join(APP_NAME);
        let s = plan(&l(), None, |p| p != new.join(MARKER));
        assert!(s.is_empty());
    }

    #[test]
    fn plan_removes_the_old_roaming_folder_if_empty() {
        let old_cfg = r().join("DuplicateVideoFinderV2");
        let fs = set(&[&old_cfg]);
        let s = plan(&l(), Some(&r()), |p| fs.contains(p));
        assert_eq!(s.last(), Some(&Step::RemoveIfEmpty(old_cfg)));
    }

    #[test]
    fn run_moves_python_data_aside_and_adopts_v2() {
        let d = TempDir::new("migrate");
        let (local, roaming) = (d.path().join("local"), d.path().join("roaming"));
        let new = local.join(APP_NAME);
        let old = local.join("DuplicateVideoFinderV2");
        std::fs::create_dir_all(&new).unwrap();
        std::fs::write(new.join("fingerprints.sqlite3"), b"py").unwrap();
        std::fs::create_dir_all(old.join("thumbs")).unwrap();
        std::fs::write(old.join("settings.json"), b"{}").unwrap();
        std::fs::create_dir_all(roaming.join("DuplicateVideoFinderV2")).unwrap();

        let dir = run(&local, Some(&roaming));

        assert_eq!(dir, new);
        let backup = local.join("DuplicateVideoFinder.python-backup");
        assert_eq!(
            std::fs::read(backup.join("fingerprints.sqlite3")).unwrap(),
            b"py"
        );
        assert!(!old.exists());
        assert_eq!(std::fs::read(new.join("settings.json")).unwrap(), b"{}");
        assert!(new.join("thumbs").is_dir());
        assert_eq!(
            std::fs::read_to_string(new.join(MARKER)).unwrap(),
            marker_json()
        );
        assert!(!roaming.join("DuplicateVideoFinderV2").exists());

        // A second start changes nothing.
        let again = plan(&local, Some(&roaming), |p| p.exists());
        assert_eq!(again, vec![Step::CreateDir(new.clone())]);
    }

    #[test]
    fn run_keeps_a_roaming_folder_that_is_not_empty() {
        let d = TempDir::new("migrateroam");
        let (local, roaming) = (d.path().join("local"), d.path().join("roaming"));
        let old_cfg = roaming.join("DuplicateVideoFinderV2");
        std::fs::create_dir_all(&old_cfg).unwrap();
        std::fs::write(old_cfg.join("keep.txt"), b"x").unwrap();
        run(&local, Some(&roaming));
        assert!(old_cfg.join("keep.txt").is_file());
        assert!(local.join(APP_NAME).join(MARKER).is_file());
    }

    #[test]
    fn a_failed_backup_stops_before_the_marker() {
        let d = TempDir::new("migratefail");
        let local = d.path().join("local");
        let new = local.join(APP_NAME);
        std::fs::create_dir_all(&new).unwrap();
        // The backup target is a file in a folder that does not exist: the rename fails.
        let steps = vec![
            Step::Backup {
                from: new.clone(),
                to: d.path().join("missing").join("x"),
            },
            Step::CreateDir(new.clone()),
            Step::WriteMarker(new.join(MARKER)),
        ];
        let failed = apply(&steps);
        assert_eq!(failed.len(), 1);
        assert!(new.is_dir());
        assert!(!new.join(MARKER).exists());
    }

    #[test]
    fn a_failed_adopt_still_creates_a_fresh_folder() {
        let d = TempDir::new("migrateadopt");
        let local = d.path().join("local");
        let new = local.join(APP_NAME);
        let steps = vec![
            Step::Adopt {
                from: local.join("DuplicateVideoFinderV2"),
                to: new.clone(),
            },
            Step::CreateDir(new.clone()),
            Step::WriteMarker(new.join(MARKER)),
        ];
        let failed = apply(&steps);
        assert_eq!(failed.len(), 1);
        assert!(new.join(MARKER).is_file());
    }
}
