//! Whole-copy similarity of two visual fingerprints.

use dvf_model::{Sample, VisualFp};

/// The fewest common non-flat positions that give a verdict.
const MIN_COMMON: usize = 4;

/// The similarity of two fingerprints, 0..=100 rounded to 0.1.
/// `None` when fewer than 4 positions are present and non-flat in both.
pub fn similarity(a: &VisualFp, b: &VisualFp) -> Option<f32> {
    similarity_of(&a.samples, &b.samples)
}

/// The same rule for slices of any length. Position i of `a` is compared with position i of `b`
/// only (a missing slot is never shifted). When the lengths differ, only the common prefix is used.
pub fn similarity_of(a: &[Option<Sample>], b: &[Option<Sample>]) -> Option<f32> {
    let mut dists: Vec<(u32, u32)> = a
        .iter()
        .zip(b)
        .filter_map(|pair| match pair {
            (Some(x), Some(y)) if !x.flat && !y.flat => Some((
                (x.dhash ^ y.dhash).count_ones(),
                (x.phash ^ y.phash).count_ones(),
            )),
            _ => None,
        })
        .collect();
    let n = dists.len();
    if n < MIN_COMMON {
        return None;
    }
    // Rank by the larger distance; a tie is broken by the smaller one, so the dropped
    // positions are the worst under both hashes. The result does not depend on position order.
    dists.sort_unstable_by_key(|&(d, p)| (d.max(p), d.min(p)));
    let kept = &dists[..n - n / 8];
    let len = kept.len() as f64;
    let mean_d = kept.iter().map(|&(d, _)| d as f64).sum::<f64>() / len;
    let mean_p = kept.iter().map(|&(_, p)| p as f64).sum::<f64>() / len;
    let sim = 100.0 * (1.0 - mean_d.max(mean_p) / 64.0);
    Some(((sim * 10.0).round() / 10.0) as f32)
}

#[cfg(test)]
mod tests {
    use super::*;
    use dvf_model::{CropBox, SAMPLE_COUNT};

    fn s(dhash: u64, phash: u64) -> Option<Sample> {
        Some(Sample {
            t_ms: 0,
            dhash,
            phash,
            flat: false,
        })
    }

    fn fp(samples: Vec<Option<Sample>>) -> VisualFp {
        VisualFp {
            samples,
            crop: CropBox::FULL,
        }
    }

    /// Distinct, well-spread hashes per position.
    fn h(i: usize) -> u64 {
        (i as u64 + 1).wrapping_mul(0x9E37_79B9_7F4A_7C15)
    }

    #[test]
    fn similarity_skips_missing_and_flat_positions() {
        // b has every position; a lacks slot 3. If a's later hashes were shifted one slot
        // earlier (bug B1 of the earlier Python version, retired), every later position
        // would mismatch.
        let b: Vec<_> = (0..SAMPLE_COUNT).map(|i| s(h(i), h(i + 100))).collect();
        let mut a = b.clone();
        a[3] = None;
        assert_eq!(similarity(&fp(a.clone()), &fp(b.clone())), Some(100.0));

        // The shifted form, as the Python version built it, does not match.
        let mut shifted: Vec<_> = b
            .iter()
            .enumerate()
            .filter(|(i, _)| *i != 3)
            .map(|(_, x)| *x)
            .collect();
        shifted.push(None);
        assert!(similarity(&fp(shifted), &fp(b.clone())).unwrap() < 90.0);

        // A flat position with far-apart hashes is ignored, on either side.
        let mut c = b.clone();
        c[5] = Some(Sample {
            t_ms: 0,
            dhash: !h(5),
            phash: !h(105),
            flat: true,
        });
        let mut d = b.clone();
        d[7] = Some(Sample {
            t_ms: 0,
            dhash: h(7),
            phash: h(107),
            flat: true,
        });
        c[7] = s(!h(7), !h(107));
        assert_eq!(similarity(&fp(c), &fp(d)), Some(100.0));
    }

    #[test]
    fn similarity_drops_worst_eighth() {
        let a: Vec<_> = (0..SAMPLE_COUNT).map(|i| s(h(i), h(i + 50))).collect();
        let mut b = a.clone();
        b[2] = s(!h(2), !h(52));
        b[11] = s(!h(11), !h(61));
        assert_eq!(similarity(&fp(a.clone()), &fp(b.clone())), Some(100.0));
        // A third bad position is not dropped.
        b[13] = s(!h(13), h(63));
        assert!(similarity(&fp(a), &fp(b)).unwrap() < 100.0);
    }

    #[test]
    fn similarity_none_below_four_common() {
        let full: Vec<_> = (0..SAMPLE_COUNT).map(|i| s(h(i), h(i))).collect();
        let mut sparse = vec![None; SAMPLE_COUNT];
        for i in [0, 4, 9] {
            sparse[i] = full[i];
        }
        assert_eq!(similarity(&fp(sparse.clone()), &fp(full.clone())), None);
        sparse[12] = full[12];
        assert_eq!(similarity(&fp(sparse), &fp(full.clone())), Some(100.0));
        // Flat positions do not count towards the four.
        let flat: Vec<_> = full
            .iter()
            .map(|x| {
                x.map(|mut v| {
                    v.flat = true;
                    v
                })
            })
            .collect();
        assert_eq!(similarity(&fp(flat), &fp(full)), None);
        assert_eq!(similarity_of(&[], &[]), None);
    }

    #[test]
    fn similarity_takes_worse_hash() {
        let a: Vec<_> = (0..SAMPLE_COUNT).map(|i| s(h(i), h(i + 9))).collect();
        let b: Vec<_> = (0..SAMPLE_COUNT)
            .map(|i| s(h(i), h(i + 9) ^ 0xFFFF))
            .collect();
        assert_eq!(similarity(&fp(a.clone()), &fp(b.clone())), Some(75.0));
        // Symmetric in the two hashes.
        let c: Vec<_> = (0..SAMPLE_COUNT)
            .map(|i| s(h(i) ^ 0xFFFF, h(i + 9)))
            .collect();
        assert_eq!(similarity(&fp(a), &fp(c)), Some(75.0));
    }

    #[test]
    fn similarity_rounds_to_one_decimal() {
        // 4 positions, distances 1,0,0,0 on dhash: mean 0.25 -> 100*(1-0.25/64) = 99.609 -> 99.6.
        let a: Vec<_> = (0..4).map(|i| s(h(i), h(i))).collect();
        let mut b = a.clone();
        b[0] = s(h(0) ^ 1, h(0));
        assert_eq!(similarity_of(&a, &b), Some(99.6));
    }

    #[test]
    fn similarity_of_uses_common_prefix() {
        let a: Vec<_> = (0..8).map(|i| s(h(i), h(i))).collect();
        let mut b: Vec<_> = (0..12).map(|i| s(h(i), h(i))).collect();
        for x in b.iter_mut().skip(8) {
            *x = s(0, u64::MAX);
        }
        assert_eq!(similarity_of(&a, &b), Some(100.0));
        assert_eq!(similarity_of(&b, &a), Some(100.0));
    }
}
