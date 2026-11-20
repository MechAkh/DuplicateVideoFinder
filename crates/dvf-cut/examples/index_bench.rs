//! The memory and time of `index::candidates` on large synthetic sets (docs/probes-cut.md,
//! fix F3), against the earlier HashMap index kept here as `old_candidates`.
//!
//! `cargo run -p dvf-cut --example index_bench --release`

use std::alloc::{GlobalAlloc, Layout, System};
use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Instant;

use dvf_cut::{Candidate, POSTING_CAP, VOTE_MIN, candidates};
use dvf_model::AudioFp;

/// Counts the live heap bytes and their peak.
struct Counting;

static LIVE: AtomicUsize = AtomicUsize::new(0);
static PEAK: AtomicUsize = AtomicUsize::new(0);

unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, l: Layout) -> *mut u8 {
        let p = unsafe { System.alloc(l) };
        if !p.is_null() {
            let now = LIVE.fetch_add(l.size(), Ordering::Relaxed) + l.size();
            PEAK.fetch_max(now, Ordering::Relaxed);
        }
        p
    }
    unsafe fn dealloc(&self, p: *mut u8, l: Layout) {
        unsafe { System.dealloc(p, l) };
        LIVE.fetch_sub(l.size(), Ordering::Relaxed);
    }
}

#[global_allocator]
static GLOBAL: Counting = Counting;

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

/// The index of the first T7 version: a HashMap of Vecs plus a count map.
fn old_candidates(fps: &[(u32, &AudioFp)]) -> Vec<Candidate> {
    let mut usable: Vec<Vec<bool>> = fps
        .iter()
        .map(|(_, fp)| {
            let it = &fp.items;
            (0..it.len())
                .map(|p| p == 0 || it[p] != it[p - 1])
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
    let mut postings: HashMap<u32, Vec<(u32, u32)>> = HashMap::new();
    for (f, ((_, fp), u)) in fps.iter().zip(&usable).enumerate() {
        for (pos, item) in fp.items.iter().enumerate() {
            if u[pos] {
                postings
                    .entry(*item)
                    .or_default()
                    .push((f as u32, pos as u32));
            }
        }
    }
    let mut out = Vec::new();
    let mut votes: HashMap<(u32, i32), u32> = HashMap::new();
    for (f, ((id_f, fp), u)) in fps.iter().zip(&usable).enumerate() {
        votes.clear();
        for (pos_f, item) in fp.items.iter().enumerate() {
            if !u[pos_f] {
                continue;
            }
            for &(g, pos_g) in &postings[item] {
                let id_g = fps[g as usize].0;
                if g as usize == f || *id_f >= id_g {
                    continue;
                }
                let bin = (pos_g as i32 - pos_f as i32).div_euclid(2);
                *votes.entry((g, bin)).or_insert(0) += 1;
            }
        }
        let mut best: HashMap<u32, (i32, u32)> = HashMap::new();
        for (&(g, bin), &v) in &votes {
            let e = best.entry(g).or_insert((bin, v));
            if (std::cmp::Reverse(v), (2 * bin).abs(), bin)
                < (std::cmp::Reverse(e.1), (2 * e.0).abs(), e.0)
            {
                *e = (bin, v);
            }
        }
        for (g, (bin, v)) in best {
            if v >= VOTE_MIN {
                out.push(Candidate {
                    a: *id_f,
                    b: fps[g as usize].0,
                    offset_items: 2 * bin,
                    votes: v,
                });
            }
        }
    }
    out.sort_by_key(|c| (c.a, c.b));
    out
}

/// `files` random fingerprints of `items` items; the first `planted` files are noisy shifted
/// copies of files `files / 2 ..`. Returns the set and the planted (a, b) id pairs.
fn make_set(files: usize, items: usize, planted: usize) -> (Vec<AudioFp>, Vec<(u32, u32)>) {
    let mut rng = Rng(files as u64 * 31 + items as u64);
    let mut set: Vec<AudioFp> = (0..files)
        .map(|_| AudioFp {
            items: (0..items).map(|_| rng.next() as u32).collect(),
            item_secs: 0.1238,
            span_secs: items as f64 * 0.1238,
        })
        .collect();
    let mut pairs = Vec::new();
    for k in 0..planted {
        let src = files / 2 + k;
        let from = 500 + 37 * k;
        let len = items / 2;
        let copy: Vec<u32> = set[src].items[from..from + len]
            .iter()
            .map(|&x| if rng.next() % 100 < 60 { x ^ 1 } else { x })
            .collect();
        set[k].items = copy;
        set[k].span_secs = len as f64 * 0.1238;
        pairs.push((k as u32, src as u32));
    }
    (set, pairs)
}

fn measure(name: &str, f: impl Fn() -> Vec<Candidate>) -> Vec<Candidate> {
    let base = LIVE.load(Ordering::SeqCst);
    PEAK.store(base, Ordering::SeqCst);
    let t0 = Instant::now();
    let out = f();
    let secs = t0.elapsed().as_secs_f64();
    let peak = PEAK.load(Ordering::SeqCst) - base;
    println!(
        "| {name} | {:.0} MB | {secs:.2} s | {} |",
        peak as f64 / 1e6,
        out.len()
    );
    out
}

fn main() {
    println!("| run | peak heap during the call | time | candidates |");
    println!("|---|---|---|---|");
    for (files, items, planted) in [(1000, 9700, 20), (200, 14500, 20)] {
        let (set, pairs) = make_set(files, items, planted);
        let fps: Vec<(u32, &AudioFp)> = (0..files as u32).zip(&set).collect();
        let tag = format!("{files} × {items}");
        let new = measure(&format!("{tag}, flat sorted index"), || candidates(&fps));
        let old = measure(&format!("{tag}, HashMap index (before)"), || {
            old_candidates(&fps)
        });
        assert_eq!(new, old, "{tag}: the two indexes differ");
        for (a, b) in &pairs {
            let c = new
                .iter()
                .find(|c| c.a == *a && c.b == *b)
                .unwrap_or_else(|| panic!("{tag}: planted pair ({a}, {b}) not found"));
            let k = *a as i32;
            assert_eq!(
                c.offset_items.div_euclid(2),
                (500 + 37 * k).div_euclid(2),
                "{c:?}"
            );
        }
        println!(
            "|  {tag}: all {} planted pairs found, offsets right |",
            pairs.len()
        );
    }
}
