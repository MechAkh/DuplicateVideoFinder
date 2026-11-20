//! The candidate pairs: an inverted index of the fingerprint items, with votes per file pair
//! and offset bin (spec §6.6 step 2).

use std::collections::HashMap;

use dvf_model::AudioFp;

use crate::{POSTING_CAP, VOTE_MIN};

/// A file pair whose fingerprints share many items at one offset.
/// `a < b` (video ids); item i of `a` lines up with item `i + offset_items` of `b`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Candidate {
    pub a: u32,
    pub b: u32,
    pub offset_items: i32,
    pub votes: u32,
}

/// The width of an offset bin, in items.
const BIN: i32 = 2;

/// For each file, which positions take part: not a repeat of the item before it, and not a
/// key with more than [`POSTING_CAP`] postings over all files. The brute force uses this; the
/// fast path applies the same two rules through its sorted index.
fn usable_positions(fps: &[(u32, &AudioFp)]) -> Vec<Vec<bool>> {
    let mut usable: Vec<Vec<bool>> = fps
        .iter()
        .map(|(_, fp)| {
            (0..fp.items.len())
                .map(|p| not_repeat(&fp.items, p))
                .collect()
        })
        .collect();
    let mut count: HashMap<u32, usize> = HashMap::new();
    for ((_, fp), u) in fps.iter().zip(&usable) {
        for (item, _) in fp.items.iter().zip(u).filter(|(_, ok)| **ok) {
            *count.entry(*item).or_insert(0) += 1;
        }
    }
    for ((_, fp), u) in fps.iter().zip(usable.iter_mut()) {
        for (item, ok) in fp.items.iter().zip(u.iter_mut()) {
            if *ok && count[item] > POSTING_CAP {
                *ok = false;
            }
        }
    }
    usable
}

/// The bin of the most votes; a tie goes to the smallest |offset|, then the smallest offset.
/// Returns (bin, votes).
fn best_bin(bins: impl Iterator<Item = (i32, u32)>) -> Option<(i32, u32)> {
    bins.min_by_key(|&(bin, votes)| (std::cmp::Reverse(votes), (BIN * bin).abs(), bin))
}

fn candidate(a: u32, b: u32, bin: i32, votes: u32) -> Option<Candidate> {
    (votes >= VOTE_MIN).then_some(Candidate {
        a,
        b,
        offset_items: BIN * bin,
        votes,
    })
}

/// True when position `p` is not a repeat of the item before it.
fn not_repeat(items: &[u32], p: usize) -> bool {
    p == 0 || items[p] != items[p - 1]
}

/// One posting: (item, file index, position). The index is one flat array of these, sorted
/// by item, 12 bytes per posting.
type Posting = (u32, u32, u32);

/// The postings of `item`: its run in the sorted array, or an empty slice when the run is
/// longer than [`POSTING_CAP`] (a stop word).
fn postings_of<'a>(index: &'a [Posting], buckets: &[usize], item: u32) -> &'a [Posting] {
    // The bucket of the top 16 bits narrows the binary search to a few cache lines.
    let top = (item >> BUCKET_SHIFT) as usize;
    let bucket = &index[buckets[top]..buckets[top + 1]];
    let lo = bucket.partition_point(|p| p.0 < item);
    let run = bucket[lo..]
        .iter()
        .take(POSTING_CAP + 1)
        .take_while(|p| p.0 == item)
        .count();
    if run > POSTING_CAP {
        &[]
    } else {
        &bucket[lo..lo + run]
    }
}

/// The items are bucketed by their top 16 bits.
const BUCKET_SHIFT: u32 = 16;

/// `buckets[k]..buckets[k + 1]` is the range of the sorted index whose items have top bits k
/// (65,537 entries, 512 KB).
fn bucket_starts(index: &[Posting]) -> Vec<usize> {
    (0..=1usize << (32 - BUCKET_SHIFT))
        .map(|k| index.partition_point(|p| ((p.0 >> BUCKET_SHIFT) as usize) < k))
        .collect()
}

/// The candidate pairs, sorted by (a, b). One file at a time, with a vote map for that file
/// only, so the memory stays bounded by the index (12 bytes per posting) plus one file's votes.
pub fn candidates(fps: &[(u32, &AudioFp)]) -> Vec<Candidate> {
    let total: usize = fps.iter().map(|(_, fp)| fp.items.len()).sum();
    let mut index: Vec<Posting> = Vec::with_capacity(total);
    for (f, (_, fp)) in fps.iter().enumerate() {
        for (pos, &item) in fp.items.iter().enumerate() {
            if not_repeat(&fp.items, pos) {
                index.push((item, f as u32, pos as u32));
            }
        }
    }
    index.sort_unstable();
    let buckets = bucket_starts(&index);
    let mut out = Vec::new();
    let mut votes: HashMap<(u32, i32), u32> = HashMap::new();
    for (f, (id_f, fp)) in fps.iter().enumerate() {
        votes.clear();
        for (pos_f, &item) in fp.items.iter().enumerate() {
            if !not_repeat(&fp.items, pos_f) {
                continue;
            }
            for &(_, g, pos_g) in postings_of(&index, &buckets, item) {
                let id_g = fps[g as usize].0;
                if g as usize == f || id_g == *id_f {
                    continue;
                }
                // Vote only from the file of the smaller id, so each pair is counted once.
                if *id_f > id_g {
                    continue;
                }
                let offset = pos_g as i64 - pos_f as i64;
                let bin = (offset as i32).div_euclid(BIN);
                *votes.entry((g, bin)).or_insert(0) += 1;
            }
        }
        let mut per_file: HashMap<u32, Vec<(i32, u32)>> = HashMap::new();
        for (&(g, bin), &v) in &votes {
            per_file.entry(g).or_default().push((bin, v));
        }
        for (g, bins) in per_file {
            if let Some((bin, v)) = best_bin(bins.into_iter())
                && let Some(c) = candidate(*id_f, fps[g as usize].0, bin, v)
            {
                out.push(c);
            }
        }
    }
    out.sort_by_key(|c| (c.a, c.b));
    out
}

/// The same answer by brute force: every pair, every offset, counting equal items, after the
/// same skip rules.
pub fn candidates_brute(fps: &[(u32, &AudioFp)]) -> Vec<Candidate> {
    let usable = usable_positions(fps);
    let mut out = Vec::new();
    for i in 0..fps.len() {
        for j in 0..fps.len() {
            let (ia, fa) = fps[i];
            let (ib, fb) = fps[j];
            if ia >= ib {
                continue;
            }
            let (xa, xb) = (&fa.items, &fb.items);
            let mut bins: HashMap<i32, u32> = HashMap::new();
            let lo = -(xa.len() as i64) + 1;
            let hi = xb.len() as i64 - 1;
            for offset in lo..=hi {
                let mut n = 0u32;
                for pa in 0..xa.len() as i64 {
                    let pb = pa + offset;
                    if pb < 0 || pb >= xb.len() as i64 {
                        continue;
                    }
                    let (pa, pb) = (pa as usize, pb as usize);
                    if usable[i][pa] && usable[j][pb] && xa[pa] == xb[pb] {
                        n += 1;
                    }
                }
                if n > 0 {
                    *bins.entry((offset as i32).div_euclid(BIN)).or_insert(0) += n;
                }
            }
            if let Some((bin, v)) = best_bin(bins.into_iter())
                && let Some(c) = candidate(ia, ib, bin, v)
            {
                out.push(c);
            }
        }
    }
    out.sort_by_key(|c| (c.a, c.b));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// splitmix64.
    struct Rng(u64);
    impl Rng {
        fn next(&mut self) -> u64 {
            self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
            let mut z = self.0;
            z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
            z ^ (z >> 31)
        }
        fn below(&mut self, n: u64) -> u64 {
            self.next() % n
        }
    }

    fn fp(items: Vec<u32>) -> AudioFp {
        let span_secs = items.len() as f64 * 0.1238;
        AudioFp {
            items,
            item_secs: 0.1238,
            span_secs,
        }
    }

    /// A random item sequence over a small alphabet (so chance matches happen), with
    /// stop-word runs of one value.
    fn random_items(rng: &mut Rng, n: usize, alphabet: u64) -> Vec<u32> {
        let mut v = Vec::with_capacity(n);
        while v.len() < n {
            if rng.below(40) == 0 {
                let run = 3 + rng.below(30) as usize;
                v.extend(std::iter::repeat_n(0xdead_beef, run));
            } else {
                v.push(rng.below(alphabet) as u32);
            }
        }
        v.truncate(n);
        v
    }

    /// A copy of `src[from..to]` with a share of the items changed.
    fn noisy_copy(rng: &mut Rng, src: &[u32], from: usize, to: usize, noise: u64) -> Vec<u32> {
        src[from..to]
            .iter()
            .map(|&x| {
                if rng.below(100) < noise {
                    x ^ (1 << rng.below(32))
                } else {
                    x
                }
            })
            .collect()
    }

    #[test]
    fn candidates_match_brute_force() {
        for seed in 0..12u64 {
            let mut rng = Rng(seed);
            let mut files: Vec<Vec<u32>> = Vec::new();
            for _ in 0..3 {
                let n = 150 + rng.below(200) as usize;
                files.push(random_items(&mut rng, n, 2_000 + seed * 5_000));
            }
            // Planted shifted copies, with noise, at both signs of offset.
            let src = files[0].clone();
            let from = rng.below(40) as usize;
            let to = src.len() - rng.below(40) as usize;
            files.push(noisy_copy(&mut rng, &src, from, to, 20));
            let src = files[1].clone();
            let n_pre = 30 + rng.below(30) as usize;
            let mut pre = random_items(&mut rng, n_pre, 1_000_000);
            pre.extend(noisy_copy(&mut rng, &src, 0, src.len() / 2, 35));
            files.push(pre);
            let mut ids: Vec<u32> = (0..files.len() as u32).map(|i| i * 7 % 11 + 3).collect();
            if seed % 2 == 1 {
                ids.reverse();
            }
            let fps: Vec<AudioFp> = files.into_iter().map(fp).collect();
            let refs: Vec<(u32, &AudioFp)> = ids.iter().copied().zip(&fps).collect();
            let fast = candidates(&refs);
            let brute = candidates_brute(&refs);
            assert_eq!(fast, brute, "seed {seed}");
            assert!(
                fast.len() >= 2,
                "seed {seed}: planted copies not found: {fast:?}"
            );
        }
    }

    #[test]
    fn planted_offset_is_found() {
        let mut rng = Rng(99);
        let a = random_items(&mut rng, 400, 1 << 30);
        let b: Vec<u32> = a[57..300].to_vec();
        let fps = [fp(a), fp(b)];
        let refs = [(1, &fps[0]), (2, &fps[1])];
        let c = candidates(&refs);
        assert_eq!(c.len(), 1);
        // Item i of 1 lines up with item i - 57 of 2: the bin of -57 starts at -58.
        assert_eq!(c[0].offset_items, -58);
        assert_eq!((c[0].a, c[0].b), (1, 2));
        // With the ids swapped, the sign flips.
        let refs = [(2, &fps[0]), (1, &fps[1])];
        let c = candidates(&refs);
        assert_eq!(c[0].offset_items, 56);
        assert_eq!((c[0].a, c[0].b), (1, 2));
    }

    #[test]
    fn posting_cap_skips_silence() {
        // 100 files share one "silence" item many times, separated by distinct items so that
        // the run rule alone would not drop it. Only the cap keeps them from being candidates.
        let mut rng = Rng(5);
        let fps: Vec<AudioFp> = (0..100)
            .map(|_| {
                let mut v = Vec::new();
                for _ in 0..40 {
                    v.push(7);
                    v.push(rng.next() as u32 | 0x100);
                }
                fp(v)
            })
            .collect();
        let refs: Vec<(u32, &AudioFp)> = (0..100u32).zip(&fps).collect();
        assert!(candidates(&refs).is_empty());
        assert!(candidates_brute(&refs[..10]).is_empty());

        // A run of one item counts once: two files of a long tone do not match.
        let tone = [fp(vec![42; 500]), fp(vec![42; 300])];
        let refs = [(1, &tone[0]), (2, &tone[1])];
        assert!(candidates(&refs).is_empty());
    }

    #[test]
    fn ties_prefer_the_smallest_offset() {
        assert_eq!(
            best_bin([(3, 5), (-1, 5), (1, 5)].into_iter()),
            Some((-1, 5))
        );
        assert_eq!(best_bin([(3, 5), (2, 4)].into_iter()), Some((3, 5)));
        // |2*-1| = 2 = |2*1|: the smaller offset wins.
        assert_eq!(best_bin([(1, 5), (-1, 5)].into_iter()), Some((-1, 5)));
        // Bin 0 (offset 0) beats bin -1 (offset -2).
        assert_eq!(best_bin([(-1, 5), (0, 5)].into_iter()), Some((0, 5)));
    }
}
