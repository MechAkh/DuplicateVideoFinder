//! The probe bench for `extract_gray` (plan Task 2 Step 1; results in `docs\probes.md`).
//!
//! `cargo run --release -p dvf-media --features testclips --example extract_bench [-- <dir>]`
//! Run it through the window guard. The large files go to `%TEMP%\dvf-probe` (or `<dir>`).

use std::path::{Path, PathBuf};
use std::time::Instant;

use dvf_media::testclips::{ClipSpec, base_clip, derive};
use dvf_media::{FfmpegTools, GrayFrame, Strategy, extract_gray_with, features, locate, probe};
use dvf_model::{CancelToken, Sample, sample_times};

fn make(t: &FfmpegTools, dir: &Path) -> Vec<(String, PathBuf, PathBuf)> {
    let p = |n: &str| dir.join(n);
    let mut pairs = Vec::new();
    // 20 min 1080p30 H.264, GOP 250 (x264's default keyint), and a CRF 28 re-encode of it.
    let long = p("long1080.mp4");
    if !long.is_file() {
        let spec = ClipSpec {
            seed: 11,
            secs: 1200.0,
            width: 1920,
            height: 1080,
            audio: true,
        };
        base_clip(t, &spec, &long).expect("long clip");
    }
    let long_re = p("long1080_crf28.mp4");
    if !long_re.is_file() {
        derive(
            t,
            &long,
            &[
                "-c:v", "libx264", "-preset", "veryfast", "-crf", "28", "-g", "250", "-c:a", "copy",
            ],
            &long_re,
        )
        .expect("long re-encode");
    }
    pairs.push(("1080p30 H.264 20 min".to_string(), long, long_re));
    // 2 min 4K HEVC, and a CRF 30 re-encode of it.
    let base4k = p("base4k_src.mp4");
    if !base4k.is_file() {
        let spec = ClipSpec {
            seed: 12,
            secs: 120.0,
            width: 1280,
            height: 720,
            audio: true,
        };
        base_clip(t, &spec, &base4k).expect("4k base");
    }
    let hevc = p("hevc4k.mp4");
    if !hevc.is_file() {
        derive(
            t,
            &base4k,
            &[
                "-vf",
                "scale=3840:2160:flags=bicubic",
                "-c:v",
                "libx265",
                "-preset",
                "ultrafast",
                "-crf",
                "24",
                "-tag:v",
                "hvc1",
                "-c:a",
                "copy",
            ],
            &hevc,
        )
        .expect("4k hevc");
    }
    let hevc_re = p("hevc4k_crf30.mp4");
    if !hevc_re.is_file() {
        derive(
            t,
            &hevc,
            &[
                "-c:v",
                "libx265",
                "-preset",
                "ultrafast",
                "-crf",
                "30",
                "-tag:v",
                "hvc1",
                "-c:a",
                "copy",
            ],
            &hevc_re,
        )
        .expect("4k re-encode");
    }
    pairs.push(("2160p HEVC 2 min".to_string(), hevc, hevc_re));
    pairs
}

fn samples(frames: &[Option<GrayFrame>], times: &[f64]) -> Vec<Option<Sample>> {
    let ok: Vec<&GrayFrame> = frames.iter().flatten().collect();
    let crop = features::crop_box(&ok);
    frames
        .iter()
        .zip(times)
        .map(|(f, &t)| {
            f.as_ref()
                .map(|f| features::sample_from(f, crop, (t * 1000.0) as u32))
        })
        .collect()
}

fn distance(a: &[Option<Sample>], b: &[Option<Sample>]) -> (f64, f64, usize) {
    let mut n = 0;
    let (mut d, mut p) = (0u32, 0u32);
    for (x, y) in a.iter().zip(b) {
        if let (Some(x), Some(y)) = (x, y) {
            n += 1;
            d += (x.dhash ^ y.dhash).count_ones();
            p += (x.phash ^ y.phash).count_ones();
        }
    }
    (d as f64 / n.max(1) as f64, p as f64 / n.max(1) as f64, n)
}

fn timed(
    t: &FfmpegTools,
    path: &Path,
    times: &[f64],
    pixels: u64,
    s: &Strategy,
) -> (f64, Vec<Option<GrayFrame>>) {
    let start = Instant::now();
    let frames =
        extract_gray_with(t, path, times, pixels, s, &CancelToken::new()).unwrap_or_else(|e| {
            eprintln!("extract failed ({s:?}): {e}");
            vec![None; times.len()]
        });
    (start.elapsed().as_secs_f64(), frames)
}

fn main() {
    let dir = std::env::args()
        .nth(1)
        .map(PathBuf::from)
        .unwrap_or_else(|| std::env::temp_dir().join("dvf-probe"));
    let t = locate(None).expect("ffmpeg");
    // `--time <file>`: the default strategy on one file, five runs.
    if dir.as_os_str() == "--time" {
        let file = PathBuf::from(std::env::args().nth(2).expect("a file"));
        let media = probe(&t, &file, &CancelToken::new()).expect("probe");
        let times = sample_times(media.duration);
        let px = media.width as u64 * media.height as u64;
        for _ in 0..5 {
            let (secs, frames) = timed(&t, &file, &times, px, &Strategy::default());
            let ok = frames.iter().flatten().count();
            println!("{}: {secs:.2} s, {ok}/16 frames", file.display());
        }
        return;
    }
    // `--concurrency`: only the 8-at-once runs, on the files in %TEMP%\dvf-probe.
    let only_concurrency = dir.as_os_str() == "--concurrency";
    let dir = if only_concurrency {
        std::env::temp_dir().join("dvf-probe")
    } else {
        dir
    };
    std::fs::create_dir_all(&dir).unwrap();
    println!("ffmpeg: {}", t.version);
    let t0 = Instant::now();
    let pairs = make(&t, &dir);
    println!("files ready in {:.1} s", t0.elapsed().as_secs_f64());

    let strategies: Vec<(&str, Strategy)> = vec![
        ("multi-input, sw, threads auto", Strategy::default()),
        (
            "multi-input, skip_frame noref",
            Strategy {
                skip_nonref: true,
                ..Strategy::default()
            },
        ),
        (
            "multi-input, hwaccel d3d11va",
            Strategy {
                hwaccel: Some("d3d11va".into()),
                ..Strategy::default()
            },
        ),
        (
            "multi-input, threads 1",
            Strategy {
                threads: Some(1),
                ..Strategy::default()
            },
        ),
        (
            "multi-input, threads 2",
            Strategy {
                threads: Some(2),
                ..Strategy::default()
            },
        ),
        (
            "multi-input, threads 1, skip_frame noref",
            Strategy {
                threads: Some(1),
                skip_nonref: true,
                ..Strategy::default()
            },
        ),
        (
            "per-sample, sequential",
            Strategy {
                multi_input: false,
                ..Strategy::default()
            },
        ),
        (
            "per-sample, 4 parallel",
            Strategy {
                multi_input: false,
                parallel: 4,
                ..Strategy::default()
            },
        ),
        (
            "per-sample, 4 parallel, noref",
            Strategy {
                multi_input: false,
                parallel: 4,
                skip_nonref: true,
                ..Strategy::default()
            },
        ),
    ];
    let reference = Strategy::default();
    println!(
        "| file | strategy | time run 1 (s) | time run 2 (s) | identical bytes | vs default: frames equal | re-encode mean dHash | re-encode mean pHash |"
    );
    println!("|---|---|---|---|---|---|---|---|");
    let table_pairs = if only_concurrency {
        &pairs[..0]
    } else {
        &pairs[..]
    };
    for (name, a, b) in table_pairs {
        let media = probe(&t, a, &CancelToken::new()).expect("probe");
        let times = sample_times(media.duration);
        let px = media.width as u64 * media.height as u64;
        let (_, ref_frames) = timed(&t, a, &times, px, &reference);
        for (sname, s) in &strategies {
            let (t1, f1) = timed(&t, a, &times, px, s);
            let (t2, f2) = timed(&t, a, &times, px, s);
            let (_, fb) = timed(&t, b, &times, px, s);
            let same = f1 == f2;
            let eq_ref = f1.iter().zip(&ref_frames).filter(|(x, y)| x == y).count();
            let (dd, dp, n) = distance(&samples(&f1, &times), &samples(&fb, &times));
            println!(
                "| {name} | {sname} | {t1:.2} | {t2:.2} | {} | {eq_ref}/16 | {dd:.2} ({n}) | {dp:.2} |",
                if same { "yes" } else { "NO" }
            );
        }
    }

    // 8 files at the same time, default strategy.
    for (name, a, b) in &pairs {
        let media = probe(&t, a, &CancelToken::new()).unwrap();
        let times = sample_times(media.duration);
        let px = media.width as u64 * media.height as u64;
        for (threads, adaptive) in [
            (None, false),
            (None, true),
            (Some(1u32), false),
            (Some(2), false),
        ] {
            let s = Strategy {
                threads,
                adaptive_threads: adaptive,
                ..Strategy::default()
            };
            let start = Instant::now();
            let per: Vec<f64> = std::thread::scope(|sc| {
                let hs: Vec<_> = (0..8)
                    .map(|i| {
                        let path = if i % 2 == 0 { a } else { b };
                        let (t, times, s) = (&t, &times, &s);
                        sc.spawn(move || timed(t, path, times, px, s).0)
                    })
                    .collect();
                hs.into_iter().map(|h| h.join().unwrap()).collect()
            });
            let wall = start.elapsed().as_secs_f64();
            let mean = per.iter().sum::<f64>() / per.len() as f64;
            println!(
                "8 at once | {name} | threads {threads:?}, adaptive {adaptive} | wall {wall:.2} s | per file {mean:.2} s | throughput {:.2} s/file",
                wall / 8.0
            );
        }
    }
}
