//! Shared setup of the cut tests and the cut probe: the tools and the clip set, made once
//! under `%TEMP%\dvf-testclips\cut-v1\`. A file that already exists is kept.

#![allow(dead_code)]

use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use dvf_cut::audio::audio_fingerprint;
use dvf_media::testclips::{self, ClipSpec};
use dvf_media::{FfmpegTools, locate, probe, visual_fingerprint};
use dvf_model::{CancelToken, FileEntry, MediaError, VideoRecord};

pub struct Clips {
    pub tools: FfmpegTools,
    pub dir: PathBuf,
    /// 90 s, 640×360, H.264 + AAC 44.1 kHz (seed 701).
    pub a: PathBuf,
    /// Unrelated 90 s clips (seeds 702 and 703).
    pub b: PathBuf,
    pub c: PathBuf,
    /// A with 12 s cut from the start and 5 s from the end (73 s), re-encoded.
    pub trimmed: PathBuf,
    /// The first 50 s of A, stream copy (a download that stopped early).
    pub truncated: PathBuf,
    /// The video of C with the audio of A from 12 s, 60 s long.
    pub same_audio: PathBuf,
    /// 20 s of A, then 70 s of B (episode 1) or of C (episode 2).
    pub ep1: PathBuf,
    pub ep2: PathBuf,
    /// A without its audio stream.
    pub silent: PathBuf,
    /// Probe variants of A: AAC to MP3 128k, a resample to 48 kHz, a remux to MKV.
    pub mp3: PathBuf,
    pub r48: PathBuf,
    pub remux: PathBuf,
}

pub fn clip_dir() -> PathBuf {
    std::env::temp_dir().join("dvf-testclips").join("cut-v1")
}

fn make(out: &Path, f: impl FnOnce(&Path) -> Result<(), MediaError>) -> PathBuf {
    if !out.is_file() {
        f(out).unwrap_or_else(|e| panic!("making {}: {e}", out.display()));
    }
    out.to_path_buf()
}

fn s(p: &Path) -> &str {
    p.to_str().expect("a UTF-8 temp path")
}

fn episode(t: &FfmpegTools, intro: &Path, rest: &Path, out: &Path) -> Result<(), MediaError> {
    let graph = "[0:v]trim=0:20,setpts=PTS-STARTPTS[v0];[0:a]atrim=0:20,asetpts=PTS-STARTPTS[a0];\
                 [1:v]trim=20:90,setpts=PTS-STARTPTS[v1];[1:a]atrim=20:90,asetpts=PTS-STARTPTS[a1];\
                 [v0][a0][v1][a1]concat=n=2:v=1:a=1[v][a]";
    testclips::derive(
        t,
        intro,
        &[
            "-i",
            s(rest),
            "-filter_complex",
            graph,
            "-map",
            "[v]",
            "-map",
            "[a]",
            "-c:v",
            "libx264",
            "-preset",
            "veryfast",
            "-crf",
            "20",
            "-pix_fmt",
            "yuv420p",
            "-c:a",
            "aac",
            "-b:a",
            "128k",
        ],
        out,
    )
}

/// A richer soundtrack than the `testclips` melody, whose note sequence (a quadratic mod 24)
/// repeats every 12 notes = 3 s: that gave only 209 distinct items in 705 and a false best
/// offset bin at ±24 items (docs/probes-cut.md). Two voices whose notes come from a hash of
/// the note index (no period): a lead that changes every 0.25 s and a bass every 0.5 s.
pub fn rich_audio(seed: u64, secs: f64) -> String {
    let s1 = (seed % 97) as f64 * 1.37 + 0.5;
    let s2 = (seed % 89) as f64 * 2.11 + 0.25;
    let note = |rate: u32, k: f64, s: f64| {
        format!("mod(floor(abs(sin(floor({rate}*t)*{k}+{s:.3}))*43758.5453),24)")
    };
    format!(
        "aevalsrc=exprs='0.25*sin(2*PI*220*pow(2,{}/12)*t)*(1-0.6*mod(4*t,1))\
         +0.15*sin(2*PI*110*pow(2,{}/12)*t)':s=44100:d={secs:.3}",
        note(4, 12.9898, s1),
        note(2, 78.233, s2)
    )
}

fn build(tools: FfmpegTools) -> Clips {
    let dir = clip_dir();
    let base = |seed: u64, name: &str| {
        let spec = ClipSpec {
            seed,
            secs: 90.0,
            width: 640,
            height: 360,
            audio: false,
        };
        let video = make(&dir.join(format!("video_{name}")), |o| {
            testclips::base_clip(&tools, &spec, o)
        });
        let audio = rich_audio(seed, 90.0);
        make(&dir.join(name), |o| {
            testclips::derive(
                &tools,
                &video,
                &[
                    "-f", "lavfi", "-i", &audio, "-map", "0:v:0", "-map", "1:a:0", "-c:v", "copy",
                    "-c:a", "aac", "-b:a", "128k", "-t", "90",
                ],
                o,
            )
        })
    };
    let a = base(701, "a.mp4");
    let b = base(702, "b.mp4");
    let c = base(703, "c.mp4");
    let derive = |name: &str, src: &Path, args: &[&str]| {
        make(&dir.join(name), |o| testclips::derive(&tools, src, args, o))
    };
    let trimmed = derive(
        "trimmed.mp4",
        &a,
        &[
            "-ss", "12", "-t", "73", "-c:v", "libx264", "-preset", "veryfast", "-crf", "23",
            "-pix_fmt", "yuv420p", "-c:a", "aac", "-b:a", "128k",
        ],
    );
    let truncated = derive("truncated.mp4", &a, &["-t", "50", "-c", "copy"]);
    let same_audio = derive(
        "same_audio.mp4",
        &c,
        &[
            "-ss",
            "12",
            "-i",
            s(&a),
            "-map",
            "0:v:0",
            "-map",
            "1:a:0",
            "-t",
            "60",
            "-c:v",
            "libx264",
            "-preset",
            "veryfast",
            "-crf",
            "23",
            "-pix_fmt",
            "yuv420p",
            "-c:a",
            "aac",
            "-b:a",
            "128k",
        ],
    );
    let ep1 = make(&dir.join("ep1.mp4"), |o| episode(&tools, &a, &b, o));
    let ep2 = make(&dir.join("ep2.mp4"), |o| episode(&tools, &a, &c, o));
    let silent = derive("silent.mp4", &a, &["-an", "-c:v", "copy"]);
    let mp3 = derive(
        "mp3.mkv",
        &a,
        &["-c:v", "copy", "-c:a", "libmp3lame", "-b:a", "128k"],
    );
    let r48 = derive(
        "r48.mp4",
        &a,
        &[
            "-c:v", "copy", "-c:a", "aac", "-b:a", "128k", "-ar", "48000",
        ],
    );
    let remux = derive("remux.mkv", &a, &["-c", "copy"]);
    Clips {
        tools,
        dir,
        a,
        b,
        c,
        trimmed,
        truncated,
        same_audio,
        ep1,
        ep2,
        silent,
        mp3,
        r48,
        remux,
    }
}

/// The tools and the clips, or None (with a printed SKIP) when ffmpeg is not found.
pub fn clips() -> Option<&'static Clips> {
    static CLIPS: OnceLock<Option<Clips>> = OnceLock::new();
    CLIPS
        .get_or_init(|| match locate(None) {
            Ok(t) => Some(build(t)),
            Err(e) => {
                eprintln!("SKIP: ffmpeg not found ({e})");
                None
            }
        })
        .as_ref()
}

/// The full record of a clip: probe, visual fingerprint and audio fingerprint.
pub fn record(tools: &FfmpegTools, id: u32, path: &Path) -> VideoRecord {
    let cancel = CancelToken::new();
    let media = probe(tools, path, &cancel).expect("probe");
    let visual = visual_fingerprint(tools, path, &media, &cancel).expect("visual fingerprint");
    let audio = audio_fingerprint(tools, path, &media, &cancel).expect("audio fingerprint");
    VideoRecord {
        id,
        file: FileEntry {
            path: path.to_path_buf(),
            size: std::fs::metadata(path).map_or(0, |m| m.len()),
            mtime_ns: 0,
        },
        media,
        visual,
        content_hash: None,
        audio,
    }
}
