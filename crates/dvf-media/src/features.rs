//! The per-sample features (spec §6.4): black-bar crop, flat-frame test, dHash and pHash.
//!
//! Bit order (fixed; part of `FP_VERSION` 1):
//! - dHash: bit `r * 8 + c` (r = row 0..8 from the top, c = column 0..8 from the left) is 1
//!   when pixel `(r, c)` < pixel `(r, c + 1)` of the 9×8 image.
//! - pHash: bit `u * 8 + v` (u = vertical frequency 0..8, v = horizontal frequency 0..8, so
//!   bit 0 is the DC term) is 1 when that DCT-II coefficient > the median of the 64.

use std::sync::OnceLock;

use dvf_model::{CropBox, Sample};

use crate::GrayFrame;

/// A border row or column is a bar when its mean is ≤ this...
pub const BAR_MEAN_MAX: f32 = 24.0;
/// ...and its max is ≤ this (0–255).
pub const BAR_PEAK_MAX: u8 = 40;
/// A cropped side must remove at least this many pixels; a smaller margin is not cropped.
pub const MIN_CROP_SIDE: u32 = 2;
/// At least this share of each dimension, and of the area, must remain after the crop.
pub const MIN_CROP_KEEP: f64 = 0.5;
/// A frame whose 32×32 luma std-dev is below this is flat.
pub const FLAT_STD_MAX: f32 = 5.0;
/// The side of the hash image.
pub const HASH_SIZE: usize = 32;

fn std_dev(px: impl Iterator<Item = f32> + Clone) -> f32 {
    let (n, sum) = px
        .clone()
        .fold((0usize, 0.0f64), |(n, s), v| (n + 1, s + v as f64));
    if n == 0 {
        return 0.0;
    }
    let mean = sum / n as f64;
    let var = px.fold(0.0f64, |a, v| a + (v as f64 - mean).powi(2)) / n as f64;
    var.sqrt() as f32
}

fn is_bar<I: Iterator<Item = u8>>(line: I) -> bool {
    let (mut n, mut sum, mut peak) = (0u32, 0u32, 0u8);
    for v in line {
        n += 1;
        sum += v as u32;
        peak = peak.max(v);
    }
    n > 0 && peak <= BAR_PEAK_MAX && (sum as f32 / n as f32) <= BAR_MEAN_MAX
}

/// The content box `[x0, x1) × [y0, y1)` of one frame, or None when the frame is all bar.
fn content_box(f: &GrayFrame) -> Option<(u32, u32, u32, u32)> {
    let (w, h) = (f.w as usize, f.h as usize);
    let px = |x: usize, y: usize| f.data[y * w + x];
    let row_bar = |y: usize| is_bar((0..w).map(|x| px(x, y)));
    let mut y0 = 0;
    while y0 < h && row_bar(y0) {
        y0 += 1;
    }
    if y0 == h {
        return None;
    }
    let mut y1 = h;
    while y1 > y0 && row_bar(y1 - 1) {
        y1 -= 1;
    }
    let col_bar = |x: usize| is_bar((y0..y1).map(|y| px(x, y)));
    let mut x0 = 0;
    while x0 < w && col_bar(x0) {
        x0 += 1;
    }
    let mut x1 = w;
    while x1 > x0 && col_bar(x1 - 1) {
        x1 -= 1;
    }
    Some((x0 as u32, x1 as u32, y0 as u32, y1 as u32))
}

/// The union of the content boxes of the non-flat frames. The crop is applied only when each
/// cropped side removes ≥ 2 px (a 1-px margin is left alone) and ≥ 50 % of each dimension and
/// of the area remains; otherwise `CropBox::FULL` (or the whole frame, for other frame sizes).
pub fn crop_box(frames: &[&GrayFrame]) -> CropBox {
    let Some(first) = frames.first() else {
        return CropBox::FULL;
    };
    let (w, h) = (first.w, first.h);
    let full = CropBox {
        x: 0,
        y: 0,
        w: w as u16,
        h: h as u16,
    };
    if frames
        .iter()
        .any(|f| f.w != w || f.h != h || f.data.len() != (w * h) as usize)
    {
        return full;
    }
    let mut union: Option<(u32, u32, u32, u32)> = None;
    for f in frames {
        if std_dev(f.data.iter().map(|&v| v as f32)) < FLAT_STD_MAX {
            continue;
        }
        if let Some((x0, x1, y0, y1)) = content_box(f) {
            union = Some(match union {
                None => (x0, x1, y0, y1),
                Some((a0, a1, b0, b1)) => (a0.min(x0), a1.max(x1), b0.min(y0), b1.max(y1)),
            });
        }
    }
    let Some((x0, x1, y0, y1)) = union else {
        return full;
    };
    let side = |removed: u32| if removed >= MIN_CROP_SIDE { removed } else { 0 };
    let (left, right, top, bottom) = (side(x0), side(w - x1), side(y0), side(h - y1));
    if left + right + top + bottom == 0 {
        return full;
    }
    let (cw, ch) = (w - left - right, h - top - bottom);
    let keep_w = cw as f64 / w as f64;
    let keep_h = ch as f64 / h as f64;
    if keep_w < MIN_CROP_KEEP || keep_h < MIN_CROP_KEEP || keep_w * keep_h < MIN_CROP_KEEP {
        return full;
    }
    CropBox {
        x: left as u16,
        y: top as u16,
        w: cw as u16,
        h: ch as u16,
    }
}

/// The source spans of an area (box) resize from `n_src` to `n_dst` pixels: for each output
/// pixel, the (source index, weight) pairs; the weights sum to `n_src / n_dst`.
fn spans(n_src: usize, n_dst: usize) -> Vec<Vec<(usize, f32)>> {
    let scale = n_src as f64 / n_dst as f64;
    (0..n_dst)
        .map(|o| {
            let a = o as f64 * scale;
            let b = (o + 1) as f64 * scale;
            let mut out = Vec::new();
            let mut i = a.floor() as usize;
            while (i as f64) < b && i < n_src {
                let lo = a.max(i as f64);
                let hi = b.min((i + 1) as f64);
                if hi > lo {
                    out.push((i, (hi - lo) as f32));
                }
                i += 1;
            }
            out
        })
        .collect()
}

/// An area-average resize of the `cw × ch` region at `(cx, cy)` of a `stride`-wide image.
pub(crate) fn area_resize(
    src: &[f32],
    stride: usize,
    (cx, cy, cw, ch): (usize, usize, usize, usize),
    dw: usize,
    dh: usize,
) -> Vec<f32> {
    let hs = spans(cw, dw);
    let vs = spans(ch, dh);
    let norm = (dw * dh) as f32 / (cw * ch) as f32;
    // Horizontal pass: ch rows × dw columns.
    let mut tmp = vec![0.0f32; ch * dw];
    for y in 0..ch {
        let row = &src[(cy + y) * stride + cx..(cy + y) * stride + cx + cw];
        for (ox, span) in hs.iter().enumerate() {
            tmp[y * dw + ox] = span.iter().map(|&(i, wt)| row[i] * wt).sum();
        }
    }
    let mut out = vec![0.0f32; dw * dh];
    for (oy, span) in vs.iter().enumerate() {
        for ox in 0..dw {
            let s: f32 = span.iter().map(|&(i, wt)| tmp[i * dw + ox] * wt).sum();
            out[oy * dw + ox] = s * norm;
        }
    }
    out
}

/// Crops `frame`, resizes it to 32×32 (area average) and computes the flat flag and both hashes.
pub fn sample_from(frame: &GrayFrame, crop: CropBox, t_ms: u32) -> Sample {
    let (fw, fh) = (frame.w as usize, frame.h as usize);
    let mut c = (
        crop.x as usize,
        crop.y as usize,
        crop.w as usize,
        crop.h as usize,
    );
    if c.2 == 0 || c.3 == 0 || c.0 + c.2 > fw || c.1 + c.3 > fh {
        c = (0, 0, fw, fh);
    }
    let src: Vec<f32> = frame.data.iter().map(|&v| v as f32).collect();
    let px32 = area_resize(&src, fw, c, HASH_SIZE, HASH_SIZE);
    let flat = std_dev(px32.iter().copied()) < FLAT_STD_MAX;
    let px9x8 = area_resize(&px32, HASH_SIZE, (0, 0, HASH_SIZE, HASH_SIZE), 9, 8);
    let mut d = [0u8; 72];
    for (o, v) in d.iter_mut().zip(px9x8) {
        *o = v.round().clamp(0.0, 255.0) as u8;
    }
    let mut p = [0.0f32; 1024];
    p.copy_from_slice(&px32);
    Sample {
        t_ms,
        dhash: dhash(&d),
        phash: phash(&p),
        flat,
    }
}

/// dHash of a 9×8 image (row-major, 9 pixels per row): bit `r * 8 + c` = left < right.
pub fn dhash(px9x8: &[u8; 72]) -> u64 {
    let mut h = 0u64;
    for r in 0..8 {
        for c in 0..8 {
            if px9x8[r * 9 + c] < px9x8[r * 9 + c + 1] {
                h |= 1 << (r * 8 + c);
            }
        }
    }
    h
}

/// The orthonormal DCT-II basis: `m[k][n] = a(k) cos(pi (2n + 1) k / 2N)`.
fn dct_matrix() -> &'static [[f64; HASH_SIZE]; HASH_SIZE] {
    static M: OnceLock<[[f64; HASH_SIZE]; HASH_SIZE]> = OnceLock::new();
    M.get_or_init(|| {
        let n = HASH_SIZE as f64;
        let mut m = [[0.0; HASH_SIZE]; HASH_SIZE];
        for (k, row) in m.iter_mut().enumerate() {
            let a = if k == 0 {
                (1.0 / n).sqrt()
            } else {
                (2.0 / n).sqrt()
            };
            for (i, v) in row.iter_mut().enumerate() {
                *v = a * (std::f64::consts::PI * (2 * i + 1) as f64 * k as f64 / (2.0 * n)).cos();
            }
        }
        m
    })
}

/// pHash of a 32×32 image (row-major): orthonormal 2-D DCT-II, the top-left 8×8 block
/// (DC included); bit `u * 8 + v` = coefficient > the median of the 64.
pub fn phash(px32: &[f32; 1024]) -> u64 {
    let m = dct_matrix();
    // rows[u][x] = sum_y m[u][y] * px[y][x], for u < 8.
    let mut rows = [[0.0f64; HASH_SIZE]; 8];
    for (u, out) in rows.iter_mut().enumerate() {
        for (y, &basis) in m[u].iter().enumerate() {
            let line = &px32[y * HASH_SIZE..(y + 1) * HASH_SIZE];
            for (o, &p) in out.iter_mut().zip(line) {
                *o += basis * p as f64;
            }
        }
    }
    let mut coef = [0.0f64; 64];
    for u in 0..8 {
        for v in 0..8 {
            coef[u * 8 + v] = rows[u].iter().zip(&m[v]).map(|(a, b)| a * b).sum();
        }
    }
    let mut sorted = coef;
    sorted.sort_by(f64::total_cmp);
    let median = (sorted[31] + sorted[32]) / 2.0;
    coef.iter()
        .enumerate()
        .filter(|(_, c)| **c > median)
        .fold(0u64, |h, (i, _)| h | (1 << i))
}

#[cfg(test)]
mod tests {
    use super::*;
    use dvf_model::ANALYSIS_SIZE;

    const N: u32 = ANALYSIS_SIZE;

    /// A deterministic textured frame (a hash of x and y), values in lo..=hi.
    fn textured(w: u32, h: u32, lo: u8, hi: u8, seed: u32) -> GrayFrame {
        let span = (hi - lo) as u32 + 1;
        let data = (0..h)
            .flat_map(|y| {
                (0..w).map(move |x| {
                    let mut v = x.wrapping_mul(73_856_093) ^ y.wrapping_mul(19_349_663) ^ seed;
                    v ^= v >> 13;
                    v = v.wrapping_mul(0x5bd1_e995);
                    v ^= v >> 15;
                    lo + (v % span) as u8
                })
            })
            .collect();
        GrayFrame { w, h, data }
    }

    fn put_bars(f: &mut GrayFrame, top: u32, bottom: u32, left: u32, right: u32) {
        for y in 0..f.h {
            for x in 0..f.w {
                if y < top || y >= f.h - bottom || x < left || x >= f.w - right {
                    f.data[(y * f.w + x) as usize] = 3;
                }
            }
        }
    }

    #[test]
    fn dhash_known_gradient() {
        let mut ramp = [0u8; 72];
        for r in 0..8 {
            for c in 0..9 {
                ramp[r * 9 + c] = (c * 25) as u8;
            }
        }
        assert_eq!(dhash(&ramp), u64::MAX);
        let mut mirror = [0u8; 72];
        for r in 0..8 {
            for c in 0..9 {
                mirror[r * 9 + c] = ramp[r * 9 + (8 - c)];
            }
        }
        assert_eq!(dhash(&mirror), 0);

        // The same holds through the full pipeline (128×128 → 32×32 → 9×8).
        let data = (0..N).flat_map(|_| (0..N).map(|x| (x * 2) as u8)).collect();
        let f = GrayFrame { w: N, h: N, data };
        assert_eq!(sample_from(&f, CropBox::FULL, 0).dhash, u64::MAX);
    }

    #[test]
    fn phash_is_brightness_invariant() {
        let f = textured(32, 32, 0, 200, 7);
        let mut a = [0.0f32; 1024];
        let mut b = [0.0f32; 1024];
        // Smooth the noise a little, so the image has low-frequency structure.
        for y in 0..32 {
            for x in 0..32 {
                let v = f.data[y * 32 + x] as f32 * 0.5 + (x as f32 * 3.0) + (y as f32 * 1.5);
                a[y * 32 + x] = v;
                b[y * 32 + x] = v * 0.8 + 20.0;
            }
        }
        let d = (phash(&a) ^ phash(&b)).count_ones();
        assert!(d <= 2, "distance {d}");
        // A different image is far away.
        let g = textured(32, 32, 0, 255, 99);
        let c: Vec<f32> = g.data.iter().map(|&v| v as f32).collect();
        let c: [f32; 1024] = c.try_into().unwrap();
        assert!((phash(&a) ^ phash(&c)).count_ones() > 10);
    }

    #[test]
    fn crop_detects_letterbox_and_pillarbox() {
        let mut letter = textured(N, N, 30, 230, 1);
        put_bars(&mut letter, 16, 16, 0, 0);
        assert_eq!(
            crop_box(&[&letter]),
            CropBox {
                x: 0,
                y: 16,
                w: 128,
                h: 96
            }
        );
        let mut pillar = textured(N, N, 30, 230, 2);
        put_bars(&mut pillar, 0, 0, 16, 16);
        assert_eq!(
            crop_box(&[&pillar]),
            CropBox {
                x: 16,
                y: 0,
                w: 96,
                h: 128
            }
        );
        // The union over frames: a letterbox and a pillarbox frame together keep everything.
        assert_eq!(crop_box(&[&letter, &pillar]), CropBox::FULL);
        // A flat (black) frame does not count.
        let black = GrayFrame {
            w: N,
            h: N,
            data: vec![0; (N * N) as usize],
        };
        assert_eq!(crop_box(&[&black, &letter]).h, 96);
        // A 1-px margin is not cropped; too large a crop is refused.
        let mut thin = textured(N, N, 30, 230, 3);
        put_bars(&mut thin, 1, 16, 0, 0);
        assert_eq!(
            crop_box(&[&thin]),
            CropBox {
                x: 0,
                y: 0,
                w: 128,
                h: 112
            }
        );
        let mut huge = textured(N, N, 30, 230, 4);
        put_bars(&mut huge, 40, 40, 0, 0);
        assert_eq!(crop_box(&[&huge]), CropBox::FULL);
        // The crop changes the hash input: the letterboxed frame cropped matches its content.
        let inner = textured(N, 96, 30, 230, 5);
        let mut boxed = GrayFrame {
            w: N,
            h: N,
            data: vec![3; (N * N) as usize],
        };
        boxed.data[(16 * N) as usize..(112 * N) as usize].copy_from_slice(&inner.data);
        let crop = crop_box(&[&boxed]);
        let s_box = sample_from(&boxed, crop, 0);
        let s_inner = sample_from(
            &inner,
            CropBox {
                x: 0,
                y: 0,
                w: 128,
                h: 96,
            },
            0,
        );
        assert_eq!((s_box.dhash, s_box.phash), (s_inner.dhash, s_inner.phash));
    }

    #[test]
    fn crop_ignores_dark_scene_without_bars() {
        // Dark everywhere (mean ~25) but with bright specks in every row and column.
        let dark = textured(N, N, 5, 60, 11);
        assert_eq!(crop_box(&[&dark]), CropBox::FULL);
        assert_eq!(crop_box(&[]), CropBox::FULL);
    }

    #[test]
    fn flat_frame_detected() {
        let uniform = GrayFrame {
            w: N,
            h: N,
            data: vec![128; (N * N) as usize],
        };
        assert!(sample_from(&uniform, CropBox::FULL, 0).flat);
        // A near-black fade: values 0..=8 with noise.
        let fade = textured(N, N, 0, 8, 21);
        assert!(sample_from(&fade, CropBox::FULL, 0).flat);
        let busy = textured(N, N, 0, 255, 22);
        assert!(!sample_from(&busy, CropBox::FULL, 5).flat);
        assert_eq!(sample_from(&busy, CropBox::FULL, 5).t_ms, 5);
    }

    #[test]
    fn area_resize_preserves_mean_and_handles_fractions() {
        let src: Vec<f32> = (0..96 * 40).map(|i| (i % 97) as f32).collect();
        let mean = src.iter().sum::<f32>() / src.len() as f32;
        let out = area_resize(&src, 96, (0, 0, 96, 40), 32, 32);
        let out_mean = out.iter().sum::<f32>() / out.len() as f32;
        assert!((mean - out_mean).abs() < 0.01, "{mean} vs {out_mean}");
        let ones = vec![1.0f32; 128 * 128];
        let r = area_resize(&ones, 128, (5, 7, 101, 77), 9, 8);
        assert!(r.iter().all(|v| (v - 1.0).abs() < 1e-4));
    }
}
