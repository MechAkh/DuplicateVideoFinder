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

/// The byte-identical copies to tick in one group, in member order.
///
/// `ids` are the group's members in their order (Best first) and `keys` their facts, in the
/// same order. The active members fall into byte-identical sets, joined by `is_exact`
/// (exact is transitive). Each set of two or more keeps one file and returns the rest: Best
/// (`ids[0]`) when it is in the set, else the keeper of the set by `rule`. A member with no
/// byte-identical active partner is never returned.
pub fn exact_copies(
    ids: &[u32],
    keys: &[KeeperKey],
    rule: KeepRule,
    folder: Option<&Path>,
    active: impl Fn(u32) -> bool,
    is_exact: impl Fn(u32, u32) -> bool,
) -> Vec<u32> {
    let n = ids.len().min(keys.len());
    let live: Vec<usize> = (0..n).filter(|&i| active(ids[i])).collect();
    // Union-find over the positions.
    let mut parent: Vec<usize> = (0..n).collect();
    fn root(parent: &mut [usize], mut x: usize) -> usize {
        while parent[x] != x {
            parent[x] = parent[parent[x]];
            x = parent[x];
        }
        x
    }
    for (k, &i) in live.iter().enumerate() {
        for &j in &live[k + 1..] {
            if is_exact(ids[i], ids[j]) {
                let (ri, rj) = (root(&mut parent, i), root(&mut parent, j));
                if ri != rj {
                    parent[ri.max(rj)] = ri.min(rj);
                }
            }
        }
    }
    let mut sets: Vec<Vec<usize>> = Vec::new();
    let mut slot: Vec<Option<usize>> = vec![None; n];
    for &i in &live {
        let r = root(&mut parent, i);
        match slot[r] {
            Some(s) => sets[s].push(i),
            None => {
                slot[r] = Some(sets.len());
                sets.push(vec![i]);
            }
        }
    }
    let mut out = Vec::new();
    for set in sets.iter().filter(|s| s.len() >= 2) {
        let keep = if set[0] == 0 {
            0
        } else {
            let set_keys: Vec<KeeperKey> = set.iter().map(|&i| keys[i].clone()).collect();
            set[keeper_index(&set_keys, rule, folder)]
        };
        out.extend(set.iter().filter(|&&i| i != keep).map(|&i| ids[i]));
    }
    let order: std::collections::HashMap<u32, usize> =
        ids.iter().enumerate().map(|(i, &id)| (id, i)).collect();
    out.sort_by_key(|id| order[id]);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn exact_pairs(sets: &[&[u32]]) -> impl Fn(u32, u32) -> bool {
        let sets: Vec<Vec<u32>> = sets.iter().map(|s| s.to_vec()).collect();
        move |a, b| sets.iter().any(|s| s.contains(&a) && s.contains(&b))
    }

    #[test]
    fn exact_copies_best_in_the_set() {
        // Members 10 (Best), 11, 12, 13; 10, 11, 12 are identical, 13 is only similar.
        let ids = [10, 11, 12, 13];
        let keys = vec![
            k(5, 1, 1.0, 1.0, 1),
            k(9, 1, 1.0, 1.0, 1),
            k(1, 1, 1.0, 1.0, 1),
            k(7, 1, 1.0, 1.0, 1),
        ];
        for r in KeepRule::ALL {
            let got = exact_copies(
                &ids,
                &keys,
                r,
                None,
                |_| true,
                exact_pairs(&[&[10, 11, 12]]),
            );
            assert_eq!(got, vec![11, 12], "{r:?}");
        }
    }

    #[test]
    fn exact_copies_best_outside_the_set() {
        // Best 10 is only similar; 11 (size 3) and 12 (size 8) are identical.
        let ids = [10, 11, 12];
        let keys = vec![
            k(5, 1, 1.0, 1.0, 1),
            k(3, 1, 1.0, 1.0, 1),
            k(8, 1, 1.0, 1.0, 1),
        ];
        let pairs = exact_pairs(&[&[11, 12]]);
        assert_eq!(
            exact_copies(&ids, &keys, KeepRule::LargestFile, None, |_| true, &pairs),
            vec![11]
        );
        assert_eq!(
            exact_copies(&ids, &keys, KeepRule::SmallestFile, None, |_| true, &pairs),
            vec![12]
        );
        // A tie (same size, as identical files have) goes to the first of the set.
        let same = vec![
            k(5, 1, 1.0, 1.0, 1),
            k(4, 1, 1.0, 1.0, 1),
            k(4, 1, 1.0, 1.0, 1),
        ];
        assert_eq!(
            exact_copies(&ids, &same, KeepRule::LargestFile, None, |_| true, &pairs),
            vec![12]
        );
        // Prefer a folder: the member inside the folder is kept.
        let at_keys = vec![at(r"C:\x\a.mp4"), at(r"C:\x\b.mp4"), at(r"C:\keep\c.mp4")];
        assert_eq!(
            exact_copies(
                &ids,
                &at_keys,
                KeepRule::PreferFolder,
                Some(Path::new(r"C:\keep")),
                |_| true,
                &pairs
            ),
            vec![11]
        );
    }

    #[test]
    fn exact_copies_two_sets_in_one_group() {
        // {10, 12} and {11, 13, 14}; 15 alone.
        let ids = [10, 11, 12, 13, 14, 15];
        let keys = vec![
            k(5, 1, 1.0, 1.0, 1),
            k(2, 1, 1.0, 1.0, 1),
            k(5, 1, 1.0, 1.0, 1),
            k(2, 1, 1.0, 1.0, 1),
            k(2, 1, 1.0, 1.0, 1),
            k(9, 1, 1.0, 1.0, 1),
        ];
        // Exact is transitive: 11–13 and 13–14 join 11 and 14 without their own edge.
        let is_exact = |a: u32, b: u32| {
            let p = (a.min(b), a.max(b));
            matches!(p, (10, 12) | (11, 13) | (13, 14))
        };
        let got = exact_copies(&ids, &keys, KeepRule::Newest, None, |_| true, is_exact);
        assert_eq!(got, vec![12, 13, 14]);
    }

    #[test]
    fn exact_copies_skip_inactive_members() {
        let ids = [10, 11, 12, 13];
        let keys = vec![k(1, 1, 1.0, 1.0, 1); 4];
        let pairs = exact_pairs(&[&[10, 11], &[12, 13]]);
        // 11 recycled: 10 has no partner left. 12 recycled: 13 has none either.
        let got = exact_copies(
            &ids,
            &keys,
            KeepRule::LargestFile,
            None,
            |id| id != 11 && id != 12,
            &pairs,
        );
        assert!(got.is_empty());
        // Best recycled: 11 and the 12/13 set each keep their first file.
        let pairs = exact_pairs(&[&[10, 11, 12]]);
        let got = exact_copies(
            &ids,
            &keys,
            KeepRule::LargestFile,
            None,
            |id| id != 10,
            &pairs,
        );
        assert_eq!(got, vec![12]);
        assert!(
            exact_copies(
                &ids,
                &keys,
                KeepRule::LargestFile,
                None,
                |_| true,
                |_, _| false
            )
            .is_empty()
        );
    }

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
