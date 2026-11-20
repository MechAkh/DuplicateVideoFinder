//! `settings.json`: parsed field by field, written atomically (spec §6.12).

use std::fs::{self, File};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::autoselect::KeepRule;

/// The settings file format version.
pub const VERSION: u64 = 1;
pub const THRESHOLD_MIN: u8 = 60;
pub const THRESHOLD_MAX: u8 = 100;
pub const THRESHOLD_DEFAULT: u8 = 90;
/// The largest tile width in CSS px: 200..480 in steps of 10.
pub const TILE_SIZE_MIN: u32 = 200;
pub const TILE_SIZE_MAX: u32 = 480;
pub const TILE_SIZE_STEP: u32 = 10;
pub const TILE_SIZE_DEFAULT: u32 = 340;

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
    /// Never [`KeepRule::PreferFolder`] after a parse: that rule is not stored.
    pub keep_rule: KeepRule,
    pub tile_size: u32,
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
            keep_rule: KeepRule::LargestFile,
            tile_size: TILE_SIZE_DEFAULT,
            theme: Theme::Dark,
            ffmpeg_dir: String::new(),
            sort: SortKey::Space,
        }
    }
}

impl Settings {
    /// The JSON object that `save` writes: the camelCase fields plus `"version": 1`.
    /// A `prefer_folder` rule is written as the default rule: it is never stored.
    pub fn to_json(&self) -> Value {
        let mut obj = Map::new();
        obj.insert("version".into(), Value::from(VERSION));
        let mut s = self.clone();
        if s.keep_rule == KeepRule::PreferFolder {
            s.keep_rule = KeepRule::default();
        }
        if let Ok(Value::Object(fields)) = serde_json::to_value(&s) {
            obj.extend(fields);
        }
        Value::Object(obj)
    }
}

fn parse_tile_size(v: &Value) -> Option<u32> {
    let x = v.as_f64()?;
    if !x.is_finite() {
        return Some(if x > 0.0 {
            TILE_SIZE_MAX
        } else {
            TILE_SIZE_MIN
        });
    }
    let step = f64::from(TILE_SIZE_STEP);
    let x = ((x / step).round() * step).clamp(f64::from(TILE_SIZE_MIN), f64::from(TILE_SIZE_MAX));
    Some(x as u32)
}

/// A stored keep rule: any value but `prefer_folder`.
fn parse_keep_rule(v: &Value) -> Option<KeepRule> {
    KeepRule::deserialize(v)
        .ok()
        .filter(|r| *r != KeepRule::PreferFolder)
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
    // `keepRule`, else the 2.0.0 `autoselect` value mapped to the rule with the same keeper.
    if let Some(v) = get("keepRule").and_then(parse_keep_rule) {
        s.keep_rule = v;
    } else if let Some(v) = get("autoselect")
        .and_then(Value::as_str)
        .and_then(KeepRule::from_legacy)
    {
        s.keep_rule = v;
    }
    if let Some(v) = get("tileSize").and_then(parse_tile_size) {
        s.tile_size = v;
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

/// Settings sent by the UI, parsed like [`parse`]. A `keepRule` of `prefer_folder` keeps
/// the rule of `previous`: that rule is chosen per Auto-select and never stored.
pub fn parse_update(json: &str, previous: &Settings) -> Settings {
    let mut s = parse(json);
    let wants_folder = serde_json::from_str::<Value>(json.trim_start_matches('\u{feff}'))
        .ok()
        .and_then(|v| v.get("keepRule").cloned())
        .is_some_and(|v| v == "prefer_folder");
    if wants_folder {
        s.keep_rule = match previous.keep_rule {
            KeepRule::PreferFolder => KeepRule::default(),
            r => r,
        };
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
                "keepRule":"bogus","autoselect":3,"tileSize":"big",
                "theme":"light","ffmpegDir":7,"sort":"match"}"#,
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
            r#"{"keepRule":"oldest","tileSize":250,"theme":"system","ffmpegDir":"C:\\ff","sort":"path"}"#,
        );
        assert_eq!(s.keep_rule, KeepRule::Oldest);
        assert_eq!(s.tile_size, 250);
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
                "ffmpegDir",
                "findCutCopies",
                "keepRule",
                "recursive",
                "sort",
                "theme",
                "threshold",
                "tileSize",
                "useCache",
                "version"
            ]
        );
        assert_eq!(obj["version"], 1);
        assert_eq!(obj["keepRule"], "largest_file");
        assert_eq!(obj["tileSize"], 340);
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
            keep_rule: KeepRule::LowestBitrate,
            tile_size: 420,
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

    #[test]
    fn legacy_autoselect_is_mapped() {
        let table = [
            ("smaller_size", KeepRule::LargestFile),
            ("larger_size", KeepRule::SmallestFile),
            ("lower_resolution", KeepRule::HighestResolution),
            ("higher_resolution", KeepRule::LowestResolution),
            ("shorter_duration", KeepRule::Longest),
            ("longer_duration", KeepRule::Shortest),
            ("older_date", KeepRule::Newest),
            ("newer_date", KeepRule::Oldest),
            ("lower_bitrate", KeepRule::HighestBitrate),
            ("higher_bitrate", KeepRule::LowestBitrate),
        ];
        for (old, rule) in table {
            assert_eq!(KeepRule::from_legacy(old), Some(rule));
            let s = parse(&format!(r#"{{"version":1,"autoselect":"{old}"}}"#));
            assert_eq!(s.keep_rule, rule, "{old}");
        }
        assert_eq!(KeepRule::from_legacy("bogus"), None);
        assert_eq!(KeepRule::from_legacy("largest_file"), None);

        // A 2.0.0 file: no keepRule, no tileSize. The next save writes keepRule.
        let v200 = r#"{"version":1,"threshold":85,"recursive":true,"useCache":true,
            "findCutCopies":false,"autoselect":"smaller_size","theme":"dark",
            "ffmpegDir":"","sort":"space"}"#;
        let s = parse(v200);
        assert_eq!(s.keep_rule, KeepRule::LargestFile);
        assert_eq!(s.tile_size, 340);
        assert_eq!(s.threshold, 85);
        let obj = s.to_json();
        assert_eq!(obj["keepRule"], "largest_file");
        assert!(obj.get("autoselect").is_none());

        // keepRule wins over an old autoselect value.
        let s = parse(r#"{"keepRule":"newest","autoselect":"smaller_size"}"#);
        assert_eq!(s.keep_rule, KeepRule::Newest);
        let s = parse(r#"{"keepRule":"prefer_folder","autoselect":"newer_date"}"#);
        assert_eq!(s.keep_rule, KeepRule::Oldest);
    }

    #[test]
    fn prefer_folder_is_never_stored() {
        let dir = TempDir::new();
        let path = dir.0.join("settings.json");
        let previous = Settings {
            keep_rule: KeepRule::Shortest,
            ..Settings::default()
        };
        let s = parse_update(r#"{"keepRule":"prefer_folder","threshold":70}"#, &previous);
        assert_eq!(s.keep_rule, KeepRule::Shortest);
        assert_eq!(s.threshold, 70);
        save(&path, &s).unwrap();
        let text = fs::read_to_string(&path).unwrap();
        assert!(!text.contains("prefer_folder"), "{text}");
        assert_eq!(load(&path).keep_rule, KeepRule::Shortest);

        // Any other rule from the UI is taken as it is.
        let s = parse_update(r#"{"keepRule":"newest"}"#, &previous);
        assert_eq!(s.keep_rule, KeepRule::Newest);
        // A plain parse never yields prefer_folder.
        assert_eq!(
            parse(r#"{"keepRule":"prefer_folder"}"#).keep_rule,
            KeepRule::LargestFile
        );
        // Even a value set in code is not written.
        let forced = Settings {
            keep_rule: KeepRule::PreferFolder,
            ..Settings::default()
        };
        save(&path, &forced).unwrap();
        let text = fs::read_to_string(&path).unwrap();
        assert!(!text.contains("prefer_folder"), "{text}");
        assert_eq!(load(&path).keep_rule, KeepRule::LargestFile);
    }

    #[test]
    fn tile_size_is_clamped_and_stepped() {
        let t = |json: &str| parse(json).tile_size;
        assert_eq!(t(r#"{"tileSize":100}"#), 200);
        assert_eq!(t(r#"{"tileSize":205}"#), 210);
        assert_eq!(t(r#"{"tileSize":204}"#), 200);
        assert_eq!(t(r#"{"tileSize":999}"#), 480);
        assert_eq!(t(r#"{"tileSize":"x"}"#), 340);
        assert_eq!(t(r#"{"tileSize":null}"#), 340);
        assert_eq!(t(r#"{"tileSize":-50}"#), 200);
        assert_eq!(t(r#"{"tileSize":1e300}"#), 480);
        assert_eq!(t(r#"{"tileSize":480}"#), 480);
        assert_eq!(t(r#"{"tileSize":336.2}"#), 340);
        assert_eq!(t("{}"), 340);
    }
}
