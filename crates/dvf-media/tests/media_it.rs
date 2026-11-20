//! Integration tests that run the real ffmpeg. They print `SKIP: ffmpeg not found` and pass
//! when `locate(None)` finds no ffmpeg. Run the suite under the window guard.

mod support;

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use dvf_media::{probe, runner, sprite_frame_size, testclips, visual_fingerprint, write_sprite};
use dvf_model::{CancelToken, ErrorKind, MediaInfo, SAMPLE_COUNT, VisualFp};
use support::{Clips, clips, count_processes, distances, marked_ffmpeg, process_lock};

/// The clips, or None after printing SKIP.
fn get() -> Option<&'static Clips> {
    let c = clips();
    if c.is_none() {
        println!("SKIP: ffmpeg not found");
    }
    c
}

fn fp(c: &Clips, path: &Path) -> (MediaInfo, VisualFp) {
    let cancel = CancelToken::new();
    let media =
        probe(&c.tools, path, &cancel).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    let fp = visual_fingerprint(&c.tools, path, &media, &cancel)
        .unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    assert_eq!(fp.samples.len(), SAMPLE_COUNT);
    (media, fp)
}

fn assert_similar(c: &Clips, other: &Path) {
    let (m0, a) = fp(c, &c.set.original);
    let (m1, b) = fp(c, other);
    let (d, p, n) = distances(&a, &b);
    println!("{}: dHash {d:.2}, pHash {p:.2} over {n}", other.display());
    for (x, y) in a.samples.iter().zip(&b.samples) {
        if let (Some(x), Some(y)) = (x, y) {
            print!(
                "{}/{} ",
                (x.dhash ^ y.dhash).count_ones(),
                (x.phash ^ y.phash).count_ones()
            );
        }
    }
    println!();
    assert!(
        n >= 8,
        "{}: only {n} common non-flat samples",
        other.display()
    );
    assert!(
        d <= 4.0 && p <= 4.0,
        "{}: dHash {d:.2}, pHash {p:.2}",
        other.display()
    );
    // B2: the duration is the same in every container.
    assert!(
        (m0.duration - m1.duration).abs() < 0.2,
        "{}: duration {} vs {}",
        other.display(),
        m1.duration,
        m0.duration
    );
}

fn it_dir(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join("dvf-it").join(name);
    std::fs::create_dir_all(&d).unwrap();
    d
}

#[test]
fn reencode_crf30_matches() {
    let Some(c) = get() else { return };
    assert_similar(c, &c.set.reencode_crf30);
}

#[test]
fn resize_480p_matches() {
    let Some(c) = get() else { return };
    assert_similar(c, &c.set.resize_480);
    let m = probe(&c.tools, &c.set.resize_480, &CancelToken::new()).unwrap();
    assert_eq!(m.height, 480);
}

#[test]
fn remux_mkv_mov_webm_avi_match() {
    let Some(c) = get() else { return };
    for (p, container) in [
        (&c.set.remux_mkv, "mkv"),
        (&c.set.remux_mov, "mov"),
        (&c.set.remux_webm, "webm"),
        (&c.set.remux_avi, "avi"),
    ] {
        assert_similar(c, p);
        let m = probe(&c.tools, p, &CancelToken::new()).unwrap();
        assert_eq!(m.container, container);
        assert!(m.has_audio);
    }
}

#[test]
fn letterboxed_copy_matches() {
    let Some(c) = get() else { return };
    let (_, lb) = fp(c, &c.set.letterbox);
    // 120 px bars of 960 = 16 px of 128 at the top and the bottom.
    assert_eq!((lb.crop.y, lb.crop.h), (16, 96), "crop {:?}", lb.crop);
    assert_similar(c, &c.set.letterbox);
}

#[test]
fn rotation_flag_matches_physical_rotation() {
    let Some(c) = get() else { return };
    let (mf, a) = fp(c, &c.set.rotated_flag);
    let (mp, b) = fp(c, &c.set.rotated_physical);
    assert_eq!(mf.rotation.abs(), 90);
    assert_eq!(mp.rotation, 0);
    assert_eq!((mf.width, mf.height), (720, 1280));
    assert_eq!((mp.width, mp.height), (720, 1280));
    let (d, p, n) = distances(&a, &b);
    println!("rotation: dHash {d:.2}, pHash {p:.2} over {n}");
    assert!(
        n >= 8 && d <= 4.0 && p <= 4.0,
        "dHash {d:.2}, pHash {p:.2}, n {n}"
    );
}

#[test]
fn unrelated_clip_differs() {
    let Some(c) = get() else { return };
    let (_, a) = fp(c, &c.set.original);
    let (_, b) = fp(c, &c.set.unrelated);
    let (d, p, n) = distances(&a, &b);
    println!("unrelated: dHash {d:.2}, pHash {p:.2} over {n}");
    assert!(d >= 20.0 && p >= 20.0, "dHash {d:.2}, pHash {p:.2}");
    // The dark clip still fingerprints; most of its samples are flat.
    let (_, dark) = fp(c, &c.set.black_heavy_unrelated);
    assert!(dark.samples.iter().flatten().any(|s| s.flat));
}

#[test]
fn cover_art_first_stream_is_ignored() {
    let Some(c) = get() else { return };
    let dir = it_dir("cover");
    let with_cover = dir.join("original_cover.mp4");
    let other_cover = dir.join("unrelated_cover.mp4");
    testclips::cover_art_copy(&c.tools, &c.set.original, &with_cover).unwrap();
    testclips::cover_art_copy(&c.tools, &c.set.unrelated, &other_cover).unwrap();
    // The cover really is the first video stream of the copy.
    let out = runner::run_capture(
        &c.tools.ffprobe,
        &[
            OsString::from("-v"),
            "error".into(),
            "-select_streams".into(),
            "v:0".into(),
            "-show_entries".into(),
            "stream_disposition=attached_pic".into(),
            "-of".into(),
            "csv=p=0".into(),
            with_cover.clone().into_os_string(),
        ],
        Duration::from_secs(30),
        &CancelToken::new(),
    )
    .unwrap();
    assert_eq!(
        String::from_utf8_lossy(&out).trim(),
        "1",
        "cover is not stream v:0"
    );

    let m0 = probe(&c.tools, &c.set.original, &CancelToken::new()).unwrap();
    let m1 = probe(&c.tools, &with_cover, &CancelToken::new()).unwrap();
    assert_eq!((m1.width, m1.height), (m0.width, m0.height));
    assert!(
        (m1.duration - m0.duration).abs() < 0.2,
        "{} vs {}",
        m1.duration,
        m0.duration
    );
    assert_similar(c, &with_cover);

    let (_, a) = fp(c, &with_cover);
    let (_, b) = fp(c, &other_cover);
    let (d, p, n) = distances(&a, &b);
    println!("same cover, unrelated video: dHash {d:.2}, pHash {p:.2} over {n}");
    assert!(d >= 20.0 && p >= 20.0, "dHash {d:.2}, pHash {p:.2}");
}

#[test]
fn corrupt_and_truncated_are_errors() {
    let Some(c) = get() else { return };
    let cancel = CancelToken::new();
    let original = probe(&c.tools, &c.set.original, &cancel).unwrap();
    for p in [&c.set.corrupt, &c.set.truncated] {
        let e = probe(&c.tools, p, &cancel).unwrap_err();
        assert_eq!(e.kind, ErrorKind::Unreadable, "{}: {e}", p.display());
        // Fingerprinting it anyway (with the original's media info) is an error too.
        let e = visual_fingerprint(&c.tools, p, &original, &cancel).unwrap_err();
        assert!(
            matches!(e.kind, ErrorKind::Unreadable | ErrorKind::TooFewFrames),
            "{}: {e}",
            p.display()
        );
    }
    // Junk with a video extension.
    let dir = it_dir("junk");
    let text = dir.join("text.mkv");
    std::fs::write(&text, b"this is not a video").unwrap();
    let empty = dir.join("empty.mp4");
    std::fs::write(&empty, b"").unwrap();
    for p in [&text, &empty] {
        assert!(probe(&c.tools, p, &cancel).is_err());
    }
}

/// B1: a sample that cannot be decoded stays None at its own index.
#[test]
fn missing_samples_stay_at_their_index() {
    let Some(c) = get() else { return };
    let dir = it_dir("b1");
    let fast = dir.join("faststart.mp4");
    if !fast.is_file() {
        dvf_media::testclips::derive(
            &c.tools,
            &c.set.original,
            &["-c", "copy", "-movflags", "+faststart"],
            &fast,
        )
        .unwrap();
    }
    let bytes = std::fs::read(&fast).unwrap();
    let cut = dir.join("faststart_half.mp4");
    std::fs::write(&cut, &bytes[..bytes.len() / 2]).unwrap();
    let cancel = CancelToken::new();
    let media = probe(&c.tools, &cut, &cancel).unwrap();
    assert!((media.duration - 60.0).abs() < 0.2);
    let half = visual_fingerprint(&c.tools, &cut, &media, &cancel).unwrap();
    let (_, full) = fp(c, &c.set.original);
    assert_eq!(half.samples.len(), SAMPLE_COUNT);
    assert!(half.samples[0].is_some() && half.samples[SAMPLE_COUNT - 1].is_none());
    let present: Vec<usize> = (0..SAMPLE_COUNT)
        .filter(|&i| half.samples[i].is_some())
        .collect();
    println!("present: {present:?}");
    assert!(present.len() >= 4 && present.len() < SAMPLE_COUNT);
    for &i in &present {
        let (a, b) = (half.samples[i].unwrap(), full.samples[i].unwrap());
        assert_eq!(a.t_ms, b.t_ms);
        assert!((a.dhash ^ b.dhash).count_ones() <= 2, "sample {i} moved");
    }
}

fn endless_args() -> Vec<OsString> {
    [
        "-hide_banner",
        "-nostdin",
        "-v",
        "error",
        "-f",
        "lavfi",
        "-i",
        "testsrc2=s=160x120:r=30",
        "-f",
        "rawvideo",
        "pipe:1",
    ]
    .iter()
    .map(OsString::from)
    .collect()
}

#[test]
fn timeout_kills_child() {
    let Some(c) = get() else { return };
    let _lock = process_lock();
    let exe = marked_ffmpeg(&c.tools);
    let start = Instant::now();
    let e = runner::run_capture(
        &exe,
        &endless_args(),
        Duration::from_secs(2),
        &CancelToken::new(),
    )
    .unwrap_err();
    let took = start.elapsed();
    assert_eq!(e.kind, ErrorKind::Timeout, "{e}");
    assert!(took < Duration::from_secs(3), "took {took:?}");
    assert_eq!(count_processes(&exe), 0, "a child is still running");
}

#[test]
fn cancel_kills_child_fast() {
    let Some(c) = get() else { return };
    let _lock = process_lock();
    let exe = marked_ffmpeg(&c.tools);
    let cancel = CancelToken::new();
    let worker = {
        let (exe, cancel) = (exe.clone(), cancel.clone());
        std::thread::spawn(move || {
            let r = runner::run_streaming(
                &exe,
                &endless_args(),
                Duration::from_secs(60),
                &cancel,
                &mut |_| true,
            );
            (r, Instant::now())
        })
    };
    std::thread::sleep(Duration::from_millis(800));
    let at = Instant::now();
    cancel.cancel();
    let (r, done) = worker.join().unwrap();
    let took = done.duration_since(at);
    assert_eq!(r.unwrap_err().kind, ErrorKind::Cancelled);
    assert!(took < Duration::from_secs(1), "took {took:?}");
    assert_eq!(count_processes(&exe), 0, "a child is still running");
    // An already-cancelled token starts nothing.
    let e =
        runner::run_capture(&exe, &endless_args(), Duration::from_secs(5), &cancel).unwrap_err();
    assert_eq!(e.kind, ErrorKind::Cancelled);
}

#[test]
fn streaming_stop_early_kills_child() {
    let Some(c) = get() else { return };
    let _lock = process_lock();
    let exe = marked_ffmpeg(&c.tools);
    let mut chunks = 0;
    let start = Instant::now();
    runner::run_streaming(
        &exe,
        &endless_args(),
        Duration::from_secs(30),
        &CancelToken::new(),
        &mut |_| {
            chunks += 1;
            chunks < 3
        },
    )
    .unwrap();
    assert_eq!(chunks, 3);
    assert!(start.elapsed() < Duration::from_secs(5));
    assert_eq!(count_processes(&exe), 0, "a child is still running");
    // A failing child gives its stderr tail.
    let bad: Vec<OsString> = ["-hide_banner", "-v", "error", "-i", "no_such_file_here.mp4"]
        .iter()
        .map(OsString::from)
        .collect();
    let e =
        runner::run_capture(&exe, &bad, Duration::from_secs(10), &CancelToken::new()).unwrap_err();
    assert_eq!(e.kind, ErrorKind::Other);
    assert!(e.message.contains("no_such_file_here"), "{}", e.message);
}

#[test]
fn awkward_paths_probe_and_fingerprint() {
    let Some(c) = get() else { return };
    let (m0, f0) = fp(c, &c.set.original);
    let base = it_dir("awkward");
    let odd = base.join("dir ü ' , % # [ ] & x");
    let mut long = base.join("long");
    while long.as_os_str().len() < 230 {
        long = long.join("a deeply nested folder name ü [x] & y");
    }
    std::fs::create_dir_all(&odd).unwrap();
    std::fs::create_dir_all(&long).unwrap();
    let names = [
        odd.join("clip ü ' , % # [ ] & copy.mp4"),
        long.join("clip ü ' , % # [ ] & a long path.mp4"),
    ];
    assert!(names[1].as_os_str().len() > 260);
    for p in &names {
        if std::fs::metadata(p).map(|m| m.len()).ok()
            != Some(std::fs::metadata(&c.set.original).unwrap().len())
        {
            std::fs::copy(&c.set.original, p).unwrap();
        }
        let (m, f) = fp(c, p);
        assert_eq!(m.duration, m0.duration);
        assert_eq!(f, f0, "{}", p.display());
        let sprite = p.with_extension("sprite ü #%.jpg");
        write_sprite(&c.tools, p, &m, &sprite, &CancelToken::new()).unwrap();
        assert!(jpeg_size(&sprite).is_some());
    }
}

/// The (width, height) of a baseline or progressive JPEG.
fn jpeg_size(p: &Path) -> Option<(u32, u32)> {
    let b = std::fs::read(p).ok()?;
    if b.get(..2)? != [0xFF, 0xD8] {
        return None;
    }
    let mut i = 2;
    while i + 9 < b.len() {
        if b[i] != 0xFF {
            i += 1;
            continue;
        }
        let marker = b[i + 1];
        let len = u16::from_be_bytes([b[i + 2], b[i + 3]]) as usize;
        if matches!(marker, 0xC0..=0xC3) {
            let h = u16::from_be_bytes([b[i + 5], b[i + 6]]) as u32;
            let w = u16::from_be_bytes([b[i + 7], b[i + 8]]) as u32;
            return Some((w, h));
        }
        i += 2 + len;
    }
    None
}

#[test]
fn sprite_has_k_frames() {
    let Some(c) = get() else { return };
    let dir = it_dir("sprite");
    let cancel = CancelToken::new();
    for (src, expect) in [
        (&c.set.original, sprite_frame_size(1280.0, 720.0)),
        (&c.set.rotated_flag, sprite_frame_size(720.0, 1280.0)),
        (&c.set.letterbox, sprite_frame_size(1280.0, 960.0)),
    ] {
        let m = probe(&c.tools, src, &cancel).unwrap();
        let out = dir.join(format!(
            "{}.jpg",
            src.file_stem().unwrap().to_string_lossy()
        ));
        let _ = std::fs::remove_file(&out);
        write_sprite(&c.tools, src, &m, &out, &cancel).unwrap();
        let (w, h) = jpeg_size(&out).expect("a JPEG");
        println!("{}: {w}x{h}", out.display());
        assert_eq!((w, h), (expect.0 * SAMPLE_COUNT as u32, expect.1));
        assert!(h <= 180 && expect.0 <= 320 && expect.0 % 2 == 0 && h % 2 == 0);
        assert!(!dvf_media_tmp(&out).exists());
    }
}

fn dvf_media_tmp(out: &Path) -> PathBuf {
    let mut s = out.as_os_str().to_owned();
    s.push(".tmp");
    PathBuf::from(s)
}
