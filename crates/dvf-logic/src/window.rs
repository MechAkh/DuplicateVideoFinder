//! The duration prefilter: which pairs are worth a visual comparison (spec §6.5).

/// The largest duration difference, in seconds, that still makes a candidate pair:
/// 1 s plus 1 % of the shorter duration.
pub fn duration_tolerance(a: f64, b: f64) -> f64 {
    1.0 + 0.01 * a.min(b)
}

/// The pair test shared by the window and the brute force.
fn close(a: f64, b: f64) -> bool {
    (a - b).abs() <= duration_tolerance(a, b)
}

/// A duration that NaN or ≤ 0 takes part in no pair.
fn usable(d: f64) -> bool {
    d > 0.0
}

/// The candidate pairs (i, j), i < j, as original indices, sorted, without duplicates.
/// A sliding window over the durations sorted ascending; the same result as
/// [`duration_candidates_brute`].
pub fn duration_candidates(durations: &[f64]) -> Vec<(u32, u32)> {
    // An infinite duration pairs with nothing under `close` (inf - x = inf, inf - inf = NaN),
    // so leaving it out gives the brute-force result and keeps the window monotone.
    let mut sorted: Vec<(f64, u32)> = durations
        .iter()
        .enumerate()
        .filter(|&(_, &d)| usable(d) && d.is_finite())
        .map(|(i, &d)| (d, i as u32))
        .collect();
    sorted.sort_unstable_by(|x, y| x.0.total_cmp(&y.0).then(x.1.cmp(&y.1)));

    let mut out = Vec::new();
    for (k, &(a, ia)) in sorted.iter().enumerate() {
        // For a fixed smaller a, b - a only grows with b and the tolerance stays
        // 1 + 0.01 a, so the first failure ends the window.
        for &(b, ib) in &sorted[k + 1..] {
            if !close(a, b) {
                break;
            }
            out.push((ia.min(ib), ia.max(ib)));
        }
    }
    out.sort_unstable();
    out.dedup();
    out
}

/// The O(n²) reference for [`duration_candidates`].
pub fn duration_candidates_brute(durations: &[f64]) -> Vec<(u32, u32)> {
    let mut out = Vec::new();
    for (i, &a) in durations.iter().enumerate() {
        if !usable(a) {
            continue;
        }
        for (j, &b) in durations.iter().enumerate().skip(i + 1) {
            if usable(b) && close(a, b) {
                out.push((i as u32, j as u32));
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_rng::Rng;

    fn random_durations(rng: &mut Rng, n: usize) -> Vec<f64> {
        let mut v: Vec<f64> = Vec::with_capacity(n);
        while v.len() < n {
            let r = rng.below(10);
            let d = if r == 0 && !v.is_empty() {
                // An exact duplicate of an earlier value.
                v[rng.below(v.len() as u64) as usize]
            } else if r == 1 && !v.is_empty() {
                // A value at exactly the tolerance above an earlier value (and the float neighbours).
                let a = v[rng.below(v.len() as u64) as usize];
                let b = a + duration_tolerance(a, a);
                match rng.below(3) {
                    0 => b,
                    1 => f64::from_bits(b.to_bits() + 1),
                    _ => f64::from_bits(b.to_bits() - 1),
                }
            } else if r == 2 && !v.is_empty() {
                // The same below an earlier value: a - tol(a - x, a) = x solved roughly.
                let a = v[rng.below(v.len() as u64) as usize];
                (a - 1.0) / 1.01
            } else {
                rng.unit() * 7200.0
            };
            v.push(d);
        }
        // Values that take part in no pair.
        for (k, bad) in [f64::NAN, 0.0, -3.0, -0.0, f64::INFINITY]
            .into_iter()
            .enumerate()
        {
            let i = (k * 97 + 13) % n;
            v[i] = bad;
        }
        v
    }

    #[test]
    fn duration_candidates_match_brute_force_random() {
        for seed in [1u64, 42, 20_261_120, 0xDEAD_BEEF] {
            let mut rng = Rng::new(seed);
            let d = random_durations(&mut rng, 1000);
            let fast = duration_candidates(&d);
            let brute = duration_candidates_brute(&d);
            assert!(!brute.is_empty());
            assert_eq!(fast, brute, "seed {seed}");
        }
    }

    #[test]
    fn duration_candidates_match_brute_force_clusters() {
        for seed in [7u64, 8, 9] {
            let mut rng = Rng::new(seed);
            let mut d = Vec::new();
            for _ in 0..40 {
                let centre = 5.0 + rng.unit() * 7000.0;
                let spread = duration_tolerance(centre, centre) * 1.5;
                for _ in 0..rng.below(30) + 1 {
                    d.push(centre + (rng.unit() - 0.5) * spread);
                }
            }
            // Tiny durations near the 1 s floor of the tolerance.
            for _ in 0..50 {
                d.push(rng.unit() * 3.0);
            }
            rng.shuffle(&mut d);
            assert_eq!(
                duration_candidates(&d),
                duration_candidates_brute(&d),
                "seed {seed}"
            );
        }
    }

    #[test]
    fn duration_candidates_basic_shape() {
        // 100 and 102 are within 1 + 1.0 = 2.0; 100 and 102.5 are not.
        let d = [102.0, 100.0, f64::NAN, 102.5, 0.0, 100.0];
        assert_eq!(
            duration_candidates(&d),
            vec![(0, 1), (0, 3), (0, 5), (1, 5)]
        );
        assert_eq!(duration_candidates(&d), duration_candidates_brute(&d));
        assert!(duration_candidates(&[]).is_empty());
        assert_eq!(duration_tolerance(100.0, 300.0), 2.0);
    }
}
