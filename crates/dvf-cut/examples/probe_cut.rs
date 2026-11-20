//! The cut probe (docs/probes-cut.md): Chromaprint item match rates and BER of copies,
//! the best-bin votes of true and false pairs, and the audio cost per minute.
//!
//! `cargo run -p dvf-cut --example probe_cut --release`

#[path = "../tests/support/mod.rs"]
mod support;

use std::collections::HashMap;
use std::path::Path;
use std::time::Instant;

use dvf_cut::POSTING_CAP;
use dvf_cut::audio::{AUDIO_TIMEOUT, audio_fingerprint, decode_args};
use dvf_media::runner::run_streaming;
use dvf_media::testclips::{self, ClipSpec};
use dvf_media::{FfmpegTools, probe};
use dvf_model::{AudioFp, CancelToken};

fn fp(t: &FfmpegTools, p: &Path) -> AudioFp {
    let c = CancelToken::new();
    let m = probe(t, p, &c).unwrap();
    audio_fingerprint(t, p, &m, &c).unwrap().expect("audio")
}

/// The share of equal items and the mean BER at item offset `off` (b[i + off] vs a[i]).
fn rates(a: &[u32], b: &[u32], off: i64) -> (f64, f64, usize) {
    let (mut eq, mut bits, mut n) = (0usize, 0u64, 0usize);
    for (i, &x) in a.iter().enumerate() {
        let j = i as i64 + off;
        if j < 0 || j >= b.len() as i64 {
            continue;
        }
        let y = b[j as usize];
        n += 1;
        eq += (x == y) as usize;
        bits += (x ^ y).count_ones() as u64;
    }
    let n1 = n.max(1) as f64;
    (eq as f64 / n1, bits as f64 / (32.0 * n1), n)
}

/// The best-bin votes of a pair, with the index skip rules (repeats; keys over the cap in
/// these two files), and no VOTE_MIN: (votes, offset of the bin's lower edge).
fn best_votes(a: &[u32], b: &[u32]) -> (u32, i32) {
    let use_of =
        |v: &[u32]| -> Vec<bool> { (0..v.len()).map(|p| p == 0 || v[p] != v[p - 1]).collect() };
    let (ua, ub) = (use_of(a), use_of(b));
    let mut count: HashMap<u32, usize> = HashMap::new();
    for (v, u) in [(a, &ua), (b, &ub)] {
        for (x, ok) in v.iter().zip(u.iter()) {
            if *ok {
                *count.entry(*x).or_insert(0) += 1;
            }
        }
    }
    let mut post: HashMap<u32, Vec<usize>> = HashMap::new();
    for (p, x) in b.iter().enumerate() {
        if ub[p] && count[x] <= POSTING_CAP {
            post.entry(*x).or_default().push(p);
        }
    }
    let mut bins: HashMap<i32, u32> = HashMap::new();
    for (p, x) in a.iter().enumerate() {
        if !ua[p] || count[x] > POSTING_CAP {
            continue;
        }
        for &q in post.get(x).map_or(&[][..], |v| &v[..]) {
            *bins.entry((q as i32 - p as i32).div_euclid(2)).or_insert(0) += 1;
        }
    }
    bins.into_iter()
        .map(|(bin, v)| (v, 2 * bin))
        .max_by_key(|&(v, off)| (v, std::cmp::Reverse(off.abs()), std::cmp::Reverse(off)))
        .unwrap_or((0, 0))
}

fn distinct(v: &[u32]) -> usize {
    let mut s = v.to_vec();
    s.sort_unstable();
    s.dedup();
    s.len()
}

fn main() {
    let Some(cl) = support::clips() else { return };
    let t = &cl.tools;
    let a = fp(t, &cl.a);
    println!(
        "A: {} items, {} distinct, item_secs {:.4}, span {:.2} s, items cover {:.2} s",
        a.items.len(),
        distinct(&a.items),
        a.item_secs,
        a.span_secs,
        a.items.len() as f64 * a.item_secs
    );
    println!(
        "\n| copy of A | offset | exact items | mean BER | best ±2 exact | best-bin votes (offset) |"
    );
    println!("|---|---|---|---|---|---|");
    let variants = [
        ("re-encode AAC → MP3 128k", &cl.mp3, 0i64),
        ("resample 44.1 → 48 kHz", &cl.r48, 0),
        ("remux MKV", &cl.remux, 0),
        ("trimmed 12 s / 5 s, re-encoded", &cl.trimmed, -97),
        ("truncated first 50 s", &cl.truncated, 0),
        ("same audio (from 12 s), other video", &cl.same_audio, -97),
        ("unrelated B", &cl.b, 0),
        ("unrelated C", &cl.c, 0),
        ("episode 1 (shared 20 s intro)", &cl.ep1, 0),
    ];
    for (name, path, guess) in variants {
        let b = fp(t, path);
        // The true offset: the best mean BER near the expected one.
        let (off, (eq, ber, _)) = (guess - 3..=guess + 3)
            .map(|o| (o, rates(&a.items, &b.items, o)))
            .min_by(|x, y| x.1.1.total_cmp(&y.1.1))
            .unwrap();
        let best_eq = (off - 2..=off + 2)
            .map(|o| rates(&a.items, &b.items, o).0)
            .fold(0.0, f64::max);
        let (v, voff) = best_votes(&a.items, &b.items);
        println!(
            "| {name} | {off} | {:.1} % | {ber:.3} | {:.1} % | {v} ({voff}) |",
            eq * 100.0,
            best_eq * 100.0
        );
    }
    println!("\n| other false pair | best-bin votes (offset) |");
    println!("|---|---|");
    let (b, c) = (fp(t, &cl.b), fp(t, &cl.c));
    let (e1, e2) = (fp(t, &cl.ep1), fp(t, &cl.ep2));
    let tr = fp(t, &cl.trimmed);
    for (name, x, y) in [
        ("B vs C", &b, &c),
        ("trimmed vs B", &tr, &b),
        ("trimmed vs C", &tr, &c),
        ("episode 1 vs episode 2", &e1, &e2),
        ("episode 1 vs C", &e1, &c),
    ] {
        let (v, off) = best_votes(&x.items, &y.items);
        println!("| {name} | {v} ({off}) |");
    }

    // The cost: a 5-min clip, decoded alone and decoded + fingerprinted.
    let long = cl.dir.join("long300.mp4");
    if !long.is_file() {
        let spec = ClipSpec {
            seed: 704,
            secs: 300.0,
            width: 320,
            height: 180,
            audio: true,
        };
        testclips::base_clip(t, &spec, &long).unwrap();
    }
    let cancel = CancelToken::new();
    let m = probe(t, &long, &cancel).unwrap();
    let mut best_dec = f64::MAX;
    let mut best_all = f64::MAX;
    for _ in 0..3 {
        let t0 = Instant::now();
        let mut bytes = 0usize;
        run_streaming(
            &t.ffmpeg,
            &decode_args(&long),
            AUDIO_TIMEOUT,
            &cancel,
            &mut |c| {
                bytes += c.len();
                true
            },
        )
        .unwrap();
        best_dec = best_dec.min(t0.elapsed().as_secs_f64());
        let t0 = Instant::now();
        let f = audio_fingerprint(t, &long, &m, &cancel).unwrap().unwrap();
        best_all = best_all.min(t0.elapsed().as_secs_f64());
        assert!(f.items.len() > 2000 && bytes > 0);
    }
    let mins = m.duration / 60.0;
    println!(
        "\ncost ({:.1} min clip, best of 3): decode {:.3} s/min, decode + fingerprint {:.3} s/min",
        mins,
        best_dec / mins,
        best_all / mins
    );
}
