//! `settings.json`: parsed field by field, written atomically (spec §6.12).

use std::fs::{self, File};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::autoselect::Criterion;

/// The settings file format version.
pub const VERSION: u64 = 1;
pub const THRESHOLD_MIN: u8 = 60;
pub const THRESHOLD_MAX: u8 = 100;
pub const THRESHOLD_DEFAULT: u8 = 90;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Theme {
    #[default]
    Dark,
    Light,
    System,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SortKey {
    #[default]
    Space,
    Files,
    Match,
    Path,
}

/// The saved settings. The folder list is never saved.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Settings {
    pub threshold: u8,
    pub recursive: bool,
    pub use_cache: bool,
    pub find_cut_copies: bool,
    pub autoselect: Criterion,
    pub theme: Theme,
    pub ffmpeg_dir: String,
    pub sort: SortKey,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            threshold: THRESHOLD_DEFAULT,
            recursive: true,
            use_cache: true,
            find_cut_copies: false,
            autoselect: Criterion::SmallerSize,
            theme: Theme::Dark,
            ffmpeg_dir: String::new(),
            sort: SortKey::Space,
        }
    }
}

impl Settings {
    /// The JSON object that `save` writes: the camelCase fields plus `"version": 1`.
    pub fn to_json(&self) -> Value {
        let mut obj = Map::new();
        obj.insert("version".into(), Value::from(VERSION));
        if let Ok(Value::Object(fields)) = serde_json::to_value(self) {
            obj.extend(fields);
        }
        Value::Object(obj)
    }
}

fn parse_threshold(v: &Value) -> Option<u8> {
    let x = v.as_f64()?.round();
    Some(x.clamp(THRESHOLD_MIN as f64, THRESHOLD_MAX as f64) as u8)
}

fn parse_theme(v: &Value) -> Option<Theme> {
    match v.as_str()? {
        "dark" => Some(Theme::Dark),
        "light" => Some(Theme::Light),
        "system" => Some(Theme::System),
        _ => None,
    }
}

fn parse_sort(v: &Value) -> Option<SortKey> {
    match v.as_str()? {
        "space" => Some(SortKey::Space),
        "files" => Some(SortKey::Files),
        "match" => Some(SortKey::Match),
        "path" => Some(SortKey::Path),
        _ => None,
    }
}

/// Reads the settings field by field. A missing or wrong-typed field gets its default;
/// unknown keys (and `folders`) are ignored. Text that is not a JSON object gives the defaults.
pub fn parse(json: &str) -> Settings {
    let mut s = Settings::default();
    let Ok(Value::Object(obj)) = serde_json::from_str::<Value>(json.trim_start_matches('\u{feff}'))
    else {
        return s;
    };
    let get = |key: &str| obj.get(key);
    if let Some(v) = get("threshold").and_then(parse_threshold) {
        s.threshold = v;
    }
    if let Some(v) = get("recursive").and_then(Value::as_bool) {
        s.recursive = v;
    }
    if let Some(v) = get("useCache").and_then(Value::as_bool) {
        s.use_cache = v;
    }
    if let Some(v) = get("findCutCopies").and_then(Value::as_bool) {
        s.find_cut_copies = v;
    }
    if let Some(v) = get("autoselect").and_then(|v| Criterion::deserialize(v).ok()) {
        s.autoselect = v;
    }
    if let Some(v) = get("theme").and_then(parse_theme) {
        s.theme = v;
    }
    if let Some(v) = get("ffmpegDir").and_then(Value::as_str) {
        s.ffmpeg_dir = v.to_string();
    }
    if let Some(v) = get("sort").and_then(parse_sort) {
        s.sort = v;
    }
    s
}

/// Loads the settings file. A missing or broken file gives the defaults; it never panics.
pub fn load(path: &Path) -> Settings {
    match fs::read(path) {
        Ok(bytes) => match String::from_utf8(bytes) {
            Ok(text) => parse(&text),
            Err(_) => Settings::default(),
        },
        Err(_) => Settings::default(),
    }
}

fn tmp_path(path: &Path) -> PathBuf {
    let mut name = path
        .file_name()
        .map(|n| n.to_os_string())
        .unwrap_or_else(|| "settings".into());
    name.push(".tmp");
    path.with_file_name(name)
}

/// Writes the settings atomically: `<name>.tmp` in the same folder (flushed and synced),
/// then a rename over the target (MoveFileExW with REPLACE_EXISTING on Windows).
pub fn save(path: &Path, s: &Settings) -> io::Result<()> {
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        fs::create_dir_all(parent)?;
    }
    let text = serde_json::to_string_pretty(&s.to_json()).map_err(io::Error::other)?;
    let tmp = tmp_path(path);
    let written = (|| {
        let mut f = File::create(&tmp)?;
        f.write_all(text.as_bytes())?;
        f.flush()?;
        f.sync_all()?;
        drop(f);
        fs::rename(&tmp, path)
    })();
    if written.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    written
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU32, Ordering};

    /// A fresh folder under the system temp folder, removed on drop.
    struct TempDir(PathBuf);

    impl TempDir {
        fn new() -> Self {
            static N: AtomicU32 = AtomicU32::new(0);
            let nanos = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0);
            let p = std::env::temp_dir().join(format!(
                "dvf-logic-test-{}-{}-{}",
                std::process::id(),
                nanos,
                N.fetch_add(1, Ordering::SeqCst)
            ));
            fs::create_dir_all(&p).unwrap();
            TempDir(p)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn settings_bad_types_fall_back_per_field() {
        let s = parse(r#"{"threshold":"x","recursive":false}"#);
        assert_eq!(s.threshold, 90);
        assert!(!s.recursive);
        assert_eq!(
            Settings {
                recursive: true,
                ..s
            },
            Settings::default()
        );

        let s = parse(
            r#"{"threshold":75,"recursive":"no","useCache":0,"findCutCopies":true,
                "autoselect":"bogus","theme":"light","ffmpegDir":7,"sort":"match"}"#,
        );
        let want = Settings {
            threshold: 75,
            find_cut_copies: true,
            theme: Theme::Light,
            sort: SortKey::Match,
            ..Settings::default()
        };
        assert_eq!(s, want);

        for junk in ["", "null", "[1,2]", "{", "\"text\"", "42"] {
            assert_eq!(parse(junk), Settings::default(), "{junk:?}");
        }
        let s = parse(
            r#"{"autoselect":"newer_date","theme":"system","ffmpegDir":"C:\\ff","sort":"path"}"#,
        );
        assert_eq!(s.autoselect, Criterion::NewerDate);
        assert_eq!(s.theme, Theme::System);
        assert_eq!(s.ffmpeg_dir, r"C:\ff");
        assert_eq!(s.sort, SortKey::Path);
    }

    #[test]
    fn settings_clamps_threshold() {
        let t = |json: &str| parse(json).threshold;
        assert_eq!(t(r#"{"threshold":10}"#), 60);
        assert_eq!(t(r#"{"threshold":-5}"#), 60);
        assert_eq!(t(r#"{"threshold":150}"#), 100);
        assert_eq!(t(r#"{"threshold":1e300}"#), 100);
        assert_eq!(t(r#"{"threshold":87.4}"#), 87);
        assert_eq!(t(r#"{"threshold":87.5}"#), 88);
        assert_eq!(t(r#"{"threshold":49.5}"#), 60);
        assert_eq!(t(r#"{"threshold":100}"#), 100);
        assert_eq!(t(r#"{"threshold":18446744073709551615}"#), 100);
        assert_eq!(t(r#"{"threshold":null}"#), 90);
    }

    #[test]
    fn settings_unknown_and_folders_keys_ignored() {
        let s = parse(
            r#"{"version":7,"folders":["C:\\a","D:\\b"],"extra":{"x":1},"threshold":60,"Theme":"light"}"#,
        );
        assert_eq!(
            s,
            Settings {
                threshold: 60,
                ..Settings::default()
            }
        );
        let json = Settings::default().to_json();
        let obj = json.as_object().unwrap();
        assert!(!obj.contains_key("folders"));
        let mut keys: Vec<&str> = obj.keys().map(String::as_str).collect();
        keys.sort_unstable();
        assert_eq!(
            keys,
            [
                "autoselect",
                "ffmpegDir",
                "findCutCopies",
                "recursive",
                "sort",
                "theme",
                "threshold",
                "useCache",
                "version"
            ]
        );
        assert_eq!(obj["version"], 1);
        assert_eq!(obj["autoselect"], "smaller_size");
        assert_eq!(obj["theme"], "dark");
        assert_eq!(obj["sort"], "space");
    }

    #[test]
    fn settings_save_is_atomic_roundtrip() {
        let dir = TempDir::new();
        let path = dir.0.join("nested").join("deeper").join("settings.json");
        // A missing file gives the defaults.
        assert_eq!(load(&path), Settings::default());

        let s = Settings {
            threshold: 72,
            recursive: false,
            use_cache: false,
            find_cut_copies: true,
            autoselect: Criterion::HigherBitrate,
            theme: Theme::System,
            ffmpeg_dir: r"D:\tools\ffmpeg ü [x]".into(),
            sort: SortKey::Files,
        };
        save(&path, &s).unwrap();
        assert_eq!(load(&path), s);
        assert!(!tmp_path(&path).exists());

        // Saving again replaces the existing file.
        let s2 = Settings {
            threshold: 99,
            ..s.clone()
        };
        save(&path, &s2).unwrap();
        assert_eq!(load(&path), s2);
        assert!(!tmp_path(&path).exists());
        let names: Vec<_> = fs::read_dir(path.parent().unwrap())
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(names, vec![std::ffi::OsString::from("settings.json")]);

        // A stale tmp file from a crash does not break the next save.
        fs::write(tmp_path(&path), b"garbage").unwrap();
        save(&path, &s).unwrap();
        assert_eq!(load(&path), s);

        // A broken file gives the defaults and never panics.
        fs::write(&path, b"{\"threshold\": 7").unwrap();
        assert_eq!(load(&path), Settings::default());
        fs::write(&path, [0xFFu8, 0xFE, 0x00, 0x7B]).unwrap();
        assert_eq!(load(&path), Settings::default());
        // A directory in place of the file gives the defaults too.
        let as_dir = dir.0.join("dir.json");
        fs::create_dir_all(&as_dir).unwrap();
        assert_eq!(load(&as_dir), Settings::default());
    }
}
