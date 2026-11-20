//! Auto-select: which member of a group to keep (spec §6.8).

use serde::{Deserialize, Serialize};

/// What gets deleted: "Delete files with <label>". The keeper is the opposite extreme.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Criterion {
    #[default]
    SmallerSize,
    LargerSize,
    LowerResolution,
    HigherResolution,
    ShorterDuration,
    LongerDuration,
    OlderDate,
    NewerDate,
    LowerBitrate,
    HigherBitrate,
}

impl Criterion {
    /// Every criterion, in the UI order.
    pub const ALL: [Criterion; 10] = [
        Criterion::SmallerSize,
        Criterion::LargerSize,
        Criterion::LowerResolution,
        Criterion::HigherResolution,
        Criterion::ShorterDuration,
        Criterion::LongerDuration,
        Criterion::OlderDate,
        Criterion::NewerDate,
        Criterion::LowerBitrate,
        Criterion::HigherBitrate,
    ];

    /// The UI label, without the words "Delete files with".
    pub fn label(self) -> &'static str {
        match self {
            Criterion::SmallerSize => "Smaller file size",
            Criterion::LargerSize => "Larger file size",
            Criterion::LowerResolution => "Lower resolution",
            Criterion::HigherResolution => "Higher resolution",
            Criterion::ShorterDuration => "Shorter duration",
            Criterion::LongerDuration => "Longer duration",
            Criterion::OlderDate => "Older date",
            Criterion::NewerDate => "Newer date",
            Criterion::LowerBitrate => "Lower bit rate",
            Criterion::HigherBitrate => "Higher bit rate",
        }
    }
}

/// The facts of one group member that the criteria compare. `mtime` is in Unix seconds.
#[derive(Clone, Debug, PartialEq)]
pub struct KeeperKey {
    pub size: u64,
    pub pixels: u64,
    pub duration: f64,
    pub mtime: f64,
    pub bit_rate: u64,
}

/// The index of the member to keep. A tie goes to the lowest index. An empty slice gives 0.
pub fn keeper_index(members: &[KeeperKey], c: Criterion) -> usize {
    // `better(x, best)` is true when x is strictly a better keeper than the current best.
    let better = |x: &KeeperKey, best: &KeeperKey| -> bool {
        match c {
            Criterion::SmallerSize => x.size > best.size,
            Criterion::LargerSize => x.size < best.size,
            Criterion::LowerResolution => x.pixels > best.pixels,
            Criterion::HigherResolution => x.pixels < best.pixels,
            Criterion::ShorterDuration => x.duration > best.duration,
            Criterion::LongerDuration => x.duration < best.duration,
            Criterion::OlderDate => x.mtime > best.mtime,
            Criterion::NewerDate => x.mtime < best.mtime,
            Criterion::LowerBitrate => x.bit_rate > best.bit_rate,
            Criterion::HigherBitrate => x.bit_rate < best.bit_rate,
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
        }
    }

    #[test]
    fn keeper_each_criterion() {
        // Each field has its maximum and its minimum at a different index.
        let m = vec![
            k(500, 100, 30.0, 1000.0, 9), // 0
            k(900, 50, 10.0, 3000.0, 1),  // 1
            k(100, 300, 20.0, 2000.0, 5), // 2
            k(300, 200, 40.0, 500.0, 7),  // 3
            k(700, 10, 5.0, 2500.0, 12),  // 4
        ];
        let cases = [
            (Criterion::SmallerSize, 1),      // keep the largest file
            (Criterion::LargerSize, 2),       // keep the smallest
            (Criterion::LowerResolution, 2),  // keep the most pixels
            (Criterion::HigherResolution, 4), // keep the fewest
            (Criterion::ShorterDuration, 3),  // keep the longest
            (Criterion::LongerDuration, 4),   // keep the shortest
            (Criterion::OlderDate, 1),        // keep the newest
            (Criterion::NewerDate, 3),        // keep the oldest
            (Criterion::LowerBitrate, 4),     // keep the highest bit rate
            (Criterion::HigherBitrate, 1),    // keep the lowest
        ];
        assert_eq!(cases.len(), Criterion::ALL.len());
        for (c, want) in cases {
            assert_eq!(keeper_index(&m, c), want, "{c:?}");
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
        for c in Criterion::ALL {
            let want = match c {
                Criterion::SmallerSize
                | Criterion::LowerResolution
                | Criterion::ShorterDuration
                | Criterion::OlderDate
                | Criterion::LowerBitrate => 1,
                _ => 3,
            };
            assert_eq!(keeper_index(&m, c), want, "{c:?}");
        }
        let same = vec![k(1, 1, 1.0, 1.0, 1); 4];
        for c in Criterion::ALL {
            assert_eq!(keeper_index(&same, c), 0);
        }
        assert_eq!(keeper_index(&[], Criterion::SmallerSize), 0);
    }

    #[test]
    fn criterion_json_and_labels() {
        assert_eq!(
            serde_json::to_string(&Criterion::LowerBitrate).unwrap(),
            "\"lower_bitrate\""
        );
        assert_eq!(
            serde_json::from_str::<Criterion>("\"older_date\"").unwrap(),
            Criterion::OlderDate
        );
        let labels: Vec<&str> = Criterion::ALL.iter().map(|c| c.label()).collect();
        assert_eq!(
            labels,
            [
                "Smaller file size",
                "Larger file size",
                "Lower resolution",
                "Higher resolution",
                "Shorter duration",
                "Longer duration",
                "Older date",
                "Newer date",
                "Lower bit rate",
                "Higher bit rate"
            ]
        );
        assert_eq!(Criterion::default(), Criterion::SmallerSize);
    }
}
