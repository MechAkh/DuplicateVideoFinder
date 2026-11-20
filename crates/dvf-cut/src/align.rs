//! Alignment of a candidate pair: refine the offset, find the matched span, and accept or
//! reject the pair (spec §6.6 step 3).

use dvf_logic::duration_tolerance;
use dvf_model::{AudioFp, CutInfo};

use crate::index::Candidate;
use crate::{BER_MAX, BER_WINDOW, CUT_MIN_COVERAGE, CUT_MIN_SPAN_SECS};

/// The largest gap between matched windows, in items, that still joins them into one span
/// (about 2 s, for a short glitch).
pub const SPAN_GAP_ITEMS: usize = 16;

/// An accepted pair, with the matched span for the visual check.
#[derive(Clone, Debug, PartialEq)]
pub struct Alignment {
    pub info: CutInfo,
    /// The refined offset: item i of the candidate's `a` lines up with item i + offset of `b`.
    pub offset_items: i32,
    /// The start of the matched span, in seconds of the shorter file.
    pub span_start_secs: f64,
}

/// The overlap of `a[i]` and `b[i + off]`: the range of i.
fn overlap(len_a: usize, len_b: usize, off: i64) -> std::ops::Range<usize> {
    let lo = (-off).max(0) as usize;
    let hi = (len_b as i64 - off).min(len_a as i64).max(0) as usize;
    lo..hi.max(lo)
}

fn bits(a: u32, b: u32) -> u32 {
    (a ^ b).count_ones()
}

/// The mean bit-error rate over the overlap at `off`, or None when the overlap is shorter
/// than one window.
fn mean_ber(a: &[u32], b: &[u32], off: i64) -> Option<f64> {
    let r = overlap(a.len(), b.len(), off);
    if r.len() < BER_WINDOW {
        return None;
    }
    let n = r.len() as f64;
    let sum: u64 = r
        .map(|i| bits(a[i], b[(i as i64 + off) as usize]) as u64)
        .sum();
    Some(sum as f64 / (32.0 * n))
}

/// The offset in `c.offset_items - 2 ..= c.offset_items + 3` with the lowest mean BER.
/// A tie keeps the first (smallest) offset.
pub fn refine(a: &[u32], b: &[u32], offset_items: i32) -> Option<(i32, f64)> {
    let mut best: Option<(i32, f64)> = None;
    for off in offset_items - 2..=offset_items + 3 {
        if let Some(ber) = mean_ber(a, b, off as i64)
            && best.is_none_or(|(_, x)| ber < x)
        {
            best = Some((off, ber));
        }
    }
    best
}

/// The longest matched span at `off`, as a range of i (positions in `a`). A window of
/// [`BER_WINDOW`] items matches when its BER is at most [`BER_MAX`]; the items of the matched
/// windows are joined across gaps of at most [`SPAN_GAP_ITEMS`].
pub fn matched_span(a: &[u32], b: &[u32], off: i64) -> Option<std::ops::Range<usize>> {
    let r = overlap(a.len(), b.len(), off);
    if r.len() < BER_WINDOW {
        return None;
    }
    let err: Vec<u32> = r
        .clone()
        .map(|i| bits(a[i], b[(i as i64 + off) as usize]))
        .collect();
    let limit = BER_MAX * 32.0 * BER_WINDOW as f64;
    let mut sum: u32 = err[..BER_WINDOW].iter().sum();
    // Intervals of covered positions (relative to r.start), merged as they are found.
    let mut best: Option<(usize, usize)> = None;
    let mut cur: Option<(usize, usize)> = None;
    for k in 0..=err.len() - BER_WINDOW {
        if k > 0 {
            sum = sum + err[k + BER_WINDOW - 1] - err[k - 1];
        }
        if sum as f64 > limit {
            continue;
        }
        let (s, e) = (k, k + BER_WINDOW);
        cur = match cur {
            Some((cs, ce)) if s <= ce + SPAN_GAP_ITEMS => Some((cs, ce.max(e))),
            Some(done) => {
                if best.is_none_or(|(bs, be)| done.1 - done.0 > be - bs) {
                    best = Some(done);
                }
                Some((s, e))
            }
            None => Some((s, e)),
        };
    }
    if let Some(done) = cur
        && best.is_none_or(|(bs, be)| done.1 - done.0 > be - bs)
    {
        best = Some(done);
    }
    best.map(|(s, e)| r.start + s..r.start + e)
}

/// The full alignment of a candidate: `a` and `b` are the fingerprints of `c.a` and `c.b`,
/// `dur_a` and `dur_b` their full probed durations.
///
/// The span and the possible overlap are both in item time. [`CUT_MIN_SPAN_SECS`] applies to
/// the item span, and a file's items end about 2.7 s before its audio, so the shortest copy
/// that can be accepted has about 15 + 2.7 s of audio. `overlap_secs` is at most the shorter
/// file's duration, and `coverage` at most 1.
pub fn align(a: &AudioFp, b: &AudioFp, dur_a: f64, dur_b: f64, c: &Candidate) -> Option<Alignment> {
    let (off, _) = refine(&a.items, &b.items, c.offset_items)?;
    let span = matched_span(&a.items, &b.items, off as i64)?;
    let item = a.item_secs;
    let span_secs = span.len() as f64 * item;
    // Time in b = time in a + d.
    let d = off as f64 * item;
    // The possible overlap in item time, like the span: the items of a file end about 2.7 s
    // before its decoded audio does, so the PCM spans would cost a short copy that much
    // coverage.
    let possible = overlap(a.items.len(), b.items.len(), off as i64).len() as f64 * item;
    if possible <= 0.0 || span_secs < CUT_MIN_SPAN_SECS.max(CUT_MIN_COVERAGE * possible) {
        return None;
    }
    // Containment: the shorter file lies inside the longer one, in the longer file's time.
    let tol = duration_tolerance(dur_a, dur_b);
    let a_shorter = dur_a <= dur_b;
    let (shorter, start, short_dur, long_dur) = if a_shorter {
        (c.a, d, dur_a, dur_b)
    } else {
        (c.b, -d, dur_b, dur_a)
    };
    if start < -tol || start + short_dur > long_dur + tol {
        return None;
    }
    let a_start = span.start as f64 * item;
    let span_start_secs = if a_shorter { a_start } else { a_start + d };
    Some(Alignment {
        info: CutInfo {
            shorter,
            offset_secs: start,
            overlap_secs: span_secs.min(short_dur),
            coverage: (span_secs / possible).min(1.0),
        },
        offset_items: off,
        span_start_secs,
    })
}

/// Accepts or rejects a candidate; see [`align`].
pub fn accept(a: &AudioFp, b: &AudioFp, dur_a: f64, dur_b: f64, c: &Candidate) -> Option<CutInfo> {
    align(a, b, dur_a, dur_b, c).map(|al| al.info)
}

#[cfg(test)]
mod tests {
    use super::*;

    const ITEM: f64 = 1365.0 / 11025.0;

    struct Rng(u64);
    impl Rng {
        fn next(&mut self) -> u64 {
            self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
            let mut z = self.0;
            z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
            z ^ (z >> 31)
        }
    }

    fn items_for(rng: &mut Rng, secs: f64) -> Vec<u32> {
        (0..(secs / ITEM) as usize)
            .map(|_| rng.next() as u32)
            .collect()
    }

    /// A fingerprint of items whose decoded span is `span_secs`.
    fn fp(items: Vec<u32>, span_secs: f64) -> AudioFp {
        AudioFp {
            items,
            item_secs: ITEM,
            span_secs,
        }
    }

    /// Flips about `bits_per_item` of the 32 bits of each item.
    fn noisy(rng: &mut Rng, src: &[u32], bits_per_item: u32) -> Vec<u32> {
        src.iter()
            .map(|&x| {
                let mut m = 0u32;
                for _ in 0..bits_per_item {
                    m |= 1 << (rng.next() % 32);
                }
                x ^ m
            })
            .collect()
    }

    fn cand(a: u32, b: u32, offset_items: i32) -> Candidate {
        Candidate {
            a,
            b,
            offset_items,
            votes: 99,
        }
    }

    fn secs(n: usize) -> f64 {
        n as f64 * ITEM
    }

    #[test]
    fn trimmed_copy_is_accepted_with_its_offset() {
        let mut rng = Rng(1);
        let long = items_for(&mut rng, 90.0);
        let (from, to) = (97, 97 + 590);
        let short = noisy(&mut rng, &long[from..to], 3);
        let fa = fp(long.clone(), 90.0);
        let fb = fp(short, secs(to - from));
        // Candidate offset is the lower edge of the bin: -98 for a true -97.
        let info = accept(&fa, &fb, 90.0, secs(to - from), &cand(1, 2, -98)).unwrap();
        assert_eq!(info.shorter, 2);
        assert!((info.offset_secs - secs(from)).abs() < 1e-9, "{info:?}");
        assert!(info.coverage > 0.95 && info.coverage <= 1.0, "{info:?}");
        assert!(info.overlap_secs <= secs(to - from), "{info:?}");
        // A probed duration shorter than the item span caps overlap_secs.
        let capped = accept(&fa, &fb, 90.0, 70.0, &cand(1, 2, -98)).unwrap();
        assert_eq!(capped.overlap_secs, 70.0);
        // The same pair with the roles swapped.
        let fb2 = fp(long, 90.0);
        let fa2 = fp(noisy(&mut rng, &fa.items[from..to], 3), secs(to - from));
        let info = accept(&fa2, &fb2, secs(to - from), 90.0, &cand(1, 2, 96)).unwrap();
        assert_eq!(info.shorter, 1);
        assert!((info.offset_secs - secs(from)).abs() < 1e-9, "{info:?}");
    }

    #[test]
    fn accept_requires_containment() {
        // a = long[0..60 s], b = long[30 s..90 s]: each is cut at the opposite end, so the
        // 30 s overlap is all of the possible overlap, but neither lies inside the other.
        let mut rng = Rng(2);
        let long = items_for(&mut rng, 90.0);
        let n60 = (60.0 / ITEM) as usize;
        let n30 = (30.0 / ITEM) as usize;
        let fa = fp(long[..n60].to_vec(), secs(n60));
        let fb = fp(long[n30..n30 + n60].to_vec(), secs(n60));
        let c = cand(1, 2, -(n30 as i32));
        assert!(matched_span(&fa.items, &fb.items, -(n30 as i64)).is_some());
        assert_eq!(accept(&fa, &fb, 60.0, 61.0, &c), None);
        // A copy with a slightly longer duration than its overlap is inside the tolerance.
        let fb = fp(long[n30..].to_vec(), secs(long.len() - n30));
        let c = cand(1, 2, -(n30 as i32));
        let fa = fp(long.clone(), 90.0);
        assert!(accept(&fa, &fb, 90.0, 60.5, &c).is_some());
        // Containment fails when the copy claims to run 5 s past the end of the long file.
        assert_eq!(accept(&fa, &fb, 90.0, 66.0, &c), None);
    }

    #[test]
    fn accept_rejects_shared_intro() {
        let mut rng = Rng(3);
        let intro = items_for(&mut rng, 20.0);
        let mut a = intro.clone();
        a.extend(items_for(&mut rng, 70.0));
        let mut b = noisy(&mut rng, &intro, 2);
        b.extend(items_for(&mut rng, 50.0));
        let fa = fp(a, 90.0);
        let fb = fp(b, 70.0);
        let span = matched_span(&fa.items, &fb.items, 0).unwrap();
        // The windows that straddle the end of the intro still match, so the span runs a
        // little past it (at most 0.65 of a window).
        let s = secs(span.len());
        assert!((19.5..24.0).contains(&s), "{span:?} = {s} s");
        assert_eq!(accept(&fa, &fb, 90.0, 70.0, &cand(1, 2, 0)), None);
    }

    #[test]
    fn accept_rejects_short_spans_and_bridges_glitches() {
        let mut rng = Rng(4);
        let long = items_for(&mut rng, 60.0);
        // A 12 s copy is too short, whatever its coverage.
        let n12 = (12.0 / ITEM) as usize;
        let fa = fp(long.clone(), 60.0);
        let fb = fp(long[100..100 + n12].to_vec(), secs(n12));
        assert_eq!(accept(&fa, &fb, 60.0, secs(n12), &cand(1, 2, -100)), None);
        // A 4.5 s glitch (36 items of noise) in the middle of a 40 s copy leaves a gap of 14
        // unmatched items (the windows with at most 11 glitch items still match): bridged.
        let n40 = (40.0 / ITEM) as usize;
        let glitch = |len: usize| {
            let mut copy = long[50..50 + n40].to_vec();
            for x in &mut copy[150..150 + len] {
                *x = !*x;
            }
            matched_span(&long, &copy, -50).unwrap()
        };
        let span = glitch(36);
        assert_eq!(span, 50..50 + n40);
        // A 6 s glitch leaves a gap of 26 items: not bridged, and the longest piece is taken.
        let span = glitch(48);
        assert!(span.start == 50 && span.len() < 180, "{span:?}");
    }

    #[test]
    fn refine_finds_the_true_offset() {
        let mut rng = Rng(5);
        let long = items_for(&mut rng, 60.0);
        let copy = noisy(&mut rng, &long[33..400], 4);
        for guess in [-36, -35, -34, -33, -32, -31] {
            let lo = guess - 2;
            let hi = guess + 3;
            let r = refine(&long, &copy, guess).unwrap();
            if (lo..=hi).contains(&-33) {
                assert_eq!(r.0, -33, "guess {guess}");
                // At most 4 of 32 bits flipped per item.
                assert!(r.1 <= 0.125, "{r:?}");
            }
        }
    }

    #[test]
    fn accept_handles_cap() {
        // A 2-hour file and a 50-min truncated copy of it: both fingerprints stop at 30 min,
        // so the possible overlap is 30 min, and the coverage comes from those windows.
        let mut rng = Rng(6);
        let cap = 1800.0;
        let long = items_for(&mut rng, cap);
        let copy = noisy(&mut rng, &long, 3);
        let fa = fp(long, cap);
        let fb = fp(copy, cap);
        let info = accept(&fa, &fb, 7200.0, 3000.0, &cand(1, 2, 0)).unwrap();
        assert_eq!(info.shorter, 2);
        assert!(info.offset_secs.abs() < 1e-9);
        assert!(info.overlap_secs > 0.95 * cap, "{info:?}");
        assert!(info.coverage > 0.95 && info.coverage <= 1.0, "{info:?}");
    }

    /// The items of a file end about 2.7 s before its PCM ends (the Chromaprint delay).
    const DELAY_SECS: f64 = 2.7;

    /// A copy of `pcm_secs` of audio from the middle of a 90 s fingerprint: its items cover
    /// `pcm_secs - DELAY_SECS`, its decoded span is `pcm_secs`.
    fn middle_copy(seed: u64, pcm_secs: f64) -> Option<CutInfo> {
        let mut rng = Rng(seed);
        let long = items_for(&mut rng, 90.0 - DELAY_SECS);
        let n = ((pcm_secs - DELAY_SECS) / ITEM) as usize;
        let from = 300;
        let copy = noisy(&mut rng, &long[from..from + n], 3);
        let fa = fp(long, 90.0);
        let fb = fp(copy, pcm_secs);
        accept(&fa, &fb, 90.0, pcm_secs, &cand(1, 2, -(from as i32)))
    }

    #[test]
    fn short_copy_coverage_counts_items() {
        // An 18 s copy has about 15.3 s of items: accepted, with the coverage in item time.
        let info = middle_copy(7, 18.0).expect("an 18 s copy is accepted");
        assert!((0.85..=1.0).contains(&info.coverage), "{info:?}");
        assert!(info.overlap_secs <= 18.0, "{info:?}");
        // The same copy with 18 s of items (a 20.7 s file) is accepted too.
        let mut rng = Rng(8);
        let long = items_for(&mut rng, 90.0 - DELAY_SECS);
        let n = (18.0 / ITEM) as usize;
        let copy = noisy(&mut rng, &long[300..300 + n], 3);
        let info = accept(
            &fp(long, 90.0),
            &fp(copy, 18.0 + DELAY_SECS),
            90.0,
            18.0 + DELAY_SECS,
            &cand(1, 2, -300),
        )
        .expect("accepted");
        assert!((0.85..=1.0).contains(&info.coverage), "{info:?}");
        // A 16 s copy has about 13.3 s of items: below the 15 s span.
        assert_eq!(middle_copy(9, 16.0), None);
    }

    #[test]
    fn overlap_cases() {
        assert_eq!(overlap(100, 60, -40), 40..100);
        assert_eq!(overlap(60, 100, 40), 0..60);
        assert_eq!(overlap(60, 60, 30), 0..30);
        assert!(overlap(60, 60, -70).is_empty());
    }
}
