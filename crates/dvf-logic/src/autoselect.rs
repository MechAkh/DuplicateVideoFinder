//! Auto-select: which member of a group to keep (spec §6.8, app family spec §3.7).

use std::path::Path;

use serde::{Deserialize, Serialize};

/// The member that each group keeps: "Keep: <label>". Every other member is ticked.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum KeepRule {
    #[default]
    LargestFile,
    SmallestFile,
    HighestResolution,
    LowestResolution,
    Longest,
    Shortest,
    Newest,
    Oldest,
    HighestBitrate,
    LowestBitrate,
    /// The first member inside a folder that the user picks. Never stored in the settings.
    PreferFolder,
}

impl KeepRule {
    /// Every rule, in the UI order.
    pub const ALL: [KeepRule; 11] = [
        KeepRule::LargestFile,
        KeepRule::SmallestFile,
        KeepRule::HighestResolution,
        KeepRule::LowestResolution,
        KeepRule::Longest,
        KeepRule::Shortest,
        KeepRule::Newest,
        KeepRule::Oldest,
        KeepRule::HighestBitrate,
        KeepRule::LowestBitrate,
        KeepRule::PreferFolder,
    ];

    /// The UI label, without the word "Keep:".
    pub fn label(self) -> &'static str {
        match self {
            KeepRule::LargestFile => "Largest file",
            KeepRule::SmallestFile => "Smallest file",
            KeepRule::HighestResolution => "Highest resolution",
            KeepRule::LowestResolution => "Lowest resolution",
            KeepRule::Longest => "Longest",
            KeepRule::Shortest => "Shortest",
            KeepRule::Newest => "Newest",
            KeepRule::Oldest => "Oldest",
            KeepRule::HighestBitrate => "Highest bit rate",
            KeepRule::LowestBitrate => "Lowest bit rate",
            KeepRule::PreferFolder => "Prefer a folder\u{2026}",
        }
    }

    /// The rule with the same keeper as a 2.0.0 `autoselect` value (the old criterion
    /// named what was deleted; the keeper is its opposite). None for any other text.
    pub fn from_legacy(s: &str) -> Option<KeepRule> {
        Some(match s {
            "smaller_size" => KeepRule::LargestFile,
            "larger_size" => KeepRule::SmallestFile,
            "lower_resolution" => KeepRule::HighestResolution,
            "higher_resolution" => KeepRule::LowestResolution,
            "shorter_duration" => KeepRule::Longest,
            "longer_duration" => KeepRule::Shortest,
            "older_date" => KeepRule::Newest,
            "newer_date" => KeepRule::Oldest,
            "lower_bitrate" => KeepRule::HighestBitrate,
            "higher_bitrate" => KeepRule::LowestBitrate,
            _ => return None,
        })
    }
}

/// The facts of one group member that the rules compare. `mtime` is in Unix seconds.
#[derive(Clone, Debug, PartialEq)]
pub struct KeeperKey {
    pub size: u64,
    pub pixels: u64,
    pub duration: f64,
    pub mtime: f64,
    pub bit_rate: u64,
    pub path: String,
}

/// A path for the folder test: no `\\?\` prefix, `/` as `\`, lower case.
fn fold_path(p: &str) -> String {
    let p = p.replace('/', "\\");
    let p = if let Some(rest) = p.strip_prefix(r"\\?\UNC\") {
        format!(r"\\{rest}")
    } else if let Some(rest) = p.strip_prefix(r"\\?\") {
        rest.to_string()
    } else {
        p
    };
    p.to_lowercase()
}

/// True when `path` is inside `folder`: a case-insensitive prefix that ends on a path
/// separator, so `C:\a\b` does not hold `C:\a\bc\x.mp4`.
fn is_inside(path: &str, folder: &str) -> bool {
    let mut f = fold_path(folder);
    while f.ends_with('\\') {
        f.pop();
    }
    if f.is_empty() {
        return false;
    }
    f.push('\\');
    fold_path(path).starts_with(&f)
}

/// The index of the member to keep. A tie goes to the lowest index. An empty slice gives 0.
/// `folder` is used by [`KeepRule::PreferFolder`] only: the first member inside it, else 0
/// (also when `folder` is None).
pub fn keeper_index(members: &[KeeperKey], rule: KeepRule, folder: Option<&Path>) -> usize {
    if rule == KeepRule::PreferFolder {
        let Some(folder) = folder else {
            return 0;
        };
        let folder = folder.to_string_lossy();
        return members
            .iter()
            .position(|m| is_inside(&m.path, &folder))
            .unwrap_or(0);
    }
    // `better(x, best)` is true when x is strictly a better keeper than the current best.
    let better = |x: &KeeperKey, best: &KeeperKey| -> bool {
        match rule {
            KeepRule::LargestFile => x.size > best.size,
            KeepRule::SmallestFile => x.size < best.size,
            KeepRule::HighestResolution => x.pixels > best.pixels,
            KeepRule::LowestResolution => x.pixels < best.pixels,
            KeepRule::Longest => x.duration > best.duration,
            KeepRule::Shortest => x.duration < best.duration,
            KeepRule::Newest => x.mtime > best.mtime,
            KeepRule::Oldest => x.mtime < best.mtime,
            KeepRule::HighestBitrate => x.bit_rate > best.bit_rate,
            KeepRule::LowestBitrate => x.bit_rate < best.bit_rate,
            KeepRule::PreferFolder => false,
        }
    };
    let mut best = 0;
    for (i, m) in members.iter().enumerate().skip(1) {
        if better(m, &members[best]) {
            best = i;
        }
    }
    best
}

#[cfg(test)]
mod tests {
    use super::*;

    fn k(size: u64, pixels: u64, duration: f64, mtime: f64, bit_rate: u64) -> KeeperKey {
        KeeperKey {
            size,
            pixels,
            duration,
            mtime,
            bit_rate,
            path: String::new(),
        }
    }

    fn at(path: &str) -> KeeperKey {
        KeeperKey {
            path: path.into(),
            ..k(1, 1, 1.0, 1.0, 1)
        }
    }

    #[test]
    fn keeper_each_rule() {
        // Each field has its maximum and its minimum at a different index. The expected
        // keepers are those of the old criteria (spec 3.7 table), in the same order.
        let m = vec![
            k(500, 100, 30.0, 1000.0, 9), // 0
            k(900, 50, 10.0, 3000.0, 1),  // 1
            k(100, 300, 20.0, 2000.0, 5), // 2
            k(300, 200, 40.0, 500.0, 7),  // 3
            k(700, 10, 5.0, 2500.0, 12),  // 4
        ];
        let cases = [
            (KeepRule::LargestFile, 1),       // was smaller_size
            (KeepRule::SmallestFile, 2),      // was larger_size
            (KeepRule::HighestResolution, 2), // was lower_resolution
            (KeepRule::LowestResolution, 4),  // was higher_resolution
            (KeepRule::Longest, 3),           // was shorter_duration
            (KeepRule::Shortest, 4),          // was longer_duration
            (KeepRule::Newest, 1),            // was older_date
            (KeepRule::Oldest, 3),            // was newer_date
            (KeepRule::HighestBitrate, 4),    // was lower_bitrate
            (KeepRule::LowestBitrate, 1),     // was higher_bitrate
        ];
        assert_eq!(cases.len() + 1, KeepRule::ALL.len());
        for (r, want) in cases {
            assert_eq!(keeper_index(&m, r, None), want, "{r:?}");
        }
    }

    #[test]
    fn keeper_ties_lowest_index() {
        let m = vec![
            k(5, 5, 5.0, 5.0, 5),
            k(9, 9, 9.0, 9.0, 9),
            k(9, 9, 9.0, 9.0, 9),
            k(1, 1, 1.0, 1.0, 1),
            k(1, 1, 1.0, 1.0, 1),
        ];
        for r in KeepRule::ALL {
            let want = match r {
                KeepRule::LargestFile
                | KeepRule::HighestResolution
                | KeepRule::Longest
                | KeepRule::Newest
                | KeepRule::HighestBitrate => 1,
                KeepRule::PreferFolder => 0,
                _ => 3,
            };
            assert_eq!(keeper_index(&m, r, None), want, "{r:?}");
        }
        let same = vec![k(1, 1, 1.0, 1.0, 1); 4];
        for r in KeepRule::ALL {
            assert_eq!(keeper_index(&same, r, None), 0);
        }
        assert_eq!(keeper_index(&[], KeepRule::LargestFile, None), 0);
        assert_eq!(
            keeper_index(&[], KeepRule::PreferFolder, Some(Path::new(r"C:\a"))),
            0
        );
    }

    #[test]
    fn prefer_folder_first_member_inside() {
        let m = vec![
            at(r"C:\x\a.mp4"),
            at(r"C:\keep\sub\b.mp4"),
            at(r"C:\keep\c.mp4"),
        ];
        let f = Some(Path::new(r"C:\keep"));
        assert_eq!(keeper_index(&m, KeepRule::PreferFolder, f), 1);
        // A trailing separator and a verbatim prefix change nothing.
        assert_eq!(
            keeper_index(&m, KeepRule::PreferFolder, Some(Path::new(r"C:\keep\"))),
            1
        );
        let v = vec![at(r"C:\x\a.mp4"), at(r"\\?\C:\keep\b.mp4")];
        assert_eq!(keeper_index(&v, KeepRule::PreferFolder, f), 1);
        let s = vec![at(r"C:\x\a.mp4"), at("C:/keep/b.mp4")];
        assert_eq!(keeper_index(&s, KeepRule::PreferFolder, f), 1);
    }

    #[test]
    fn prefer_folder_separator_boundary() {
        let m = vec![at(r"C:\z\a.mp4"), at(r"C:\a\bc\x.mp4"), at(r"C:\a\b\y.mp4")];
        assert_eq!(
            keeper_index(&m, KeepRule::PreferFolder, Some(Path::new(r"C:\a\b"))),
            2
        );
        // The folder itself as a file name is not inside it.
        let n = vec![at(r"C:\z\a.mp4"), at(r"C:\a\b")];
        assert_eq!(
            keeper_index(&n, KeepRule::PreferFolder, Some(Path::new(r"C:\a\b"))),
            0
        );
    }

    #[test]
    fn prefer_folder_case_insensitive() {
        let m = vec![at(r"D:\Other\a.mp4"), at(r"d:\VIDEOS\Ünï\b.mp4")];
        assert_eq!(
            keeper_index(
                &m,
                KeepRule::PreferFolder,
                Some(Path::new(r"D:\videos\üNÏ"))
            ),
            1
        );
    }

    #[test]
    fn prefer_folder_none_inside_keeps_member_0() {
        let m = vec![at(r"C:\x\a.mp4"), at(r"C:\y\b.mp4")];
        assert_eq!(
            keeper_index(&m, KeepRule::PreferFolder, Some(Path::new(r"E:\keep"))),
            0
        );
        assert_eq!(keeper_index(&m, KeepRule::PreferFolder, None), 0);
    }

    #[test]
    fn keep_rule_json_and_labels() {
        assert_eq!(
            serde_json::to_string(&KeepRule::HighestBitrate).unwrap(),
            "\"highest_bitrate\""
        );
        assert_eq!(
            serde_json::from_str::<KeepRule>("\"prefer_folder\"").unwrap(),
            KeepRule::PreferFolder
        );
        let json: Vec<String> = KeepRule::ALL
            .iter()
            .map(|r| serde_json::to_string(r).unwrap())
            .collect();
        assert_eq!(
            json,
            [
                "\"largest_file\"",
                "\"smallest_file\"",
                "\"highest_resolution\"",
                "\"lowest_resolution\"",
                "\"longest\"",
                "\"shortest\"",
                "\"newest\"",
                "\"oldest\"",
                "\"highest_bitrate\"",
                "\"lowest_bitrate\"",
                "\"prefer_folder\""
            ]
        );
        let labels: Vec<&str> = KeepRule::ALL.iter().map(|r| r.label()).collect();
        assert_eq!(
            labels,
            [
                "Largest file",
                "Smallest file",
                "Highest resolution",
                "Lowest resolution",
                "Longest",
                "Shortest",
                "Newest",
                "Oldest",
                "Highest bit rate",
                "Lowest bit rate",
                "Prefer a folder…"
            ]
        );
        assert_eq!(KeepRule::default(), KeepRule::LargestFile);
    }
}
