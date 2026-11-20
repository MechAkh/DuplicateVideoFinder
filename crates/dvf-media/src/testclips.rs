//! Synthetic test clips (cargo feature `testclips`), shared by the tests of several crates.
//!
//! Every file is written to a temporary name in its target folder and then renamed, so two
//! test processes that make the same set at the same time do not see half-written files.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use dvf_model::{CancelToken, ErrorKind, MediaError};

use crate::FfmpegTools;
use crate::runner;

/// A clip description. The same spec gives the same content.
#[derive(Clone, Debug, PartialEq)]
pub struct ClipSpec {
    pub seed: u64,
    pub secs: f64,
    pub width: u32,
    pub height: u32,
    pub audio: bool,
}

/// The time limit of one clip encode.
const ENCODE_TIMEOUT: Duration = Duration::from_secs(1800);
const FPS: u32 = 30;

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
    /// A value in [0, 1).
    fn unit(&mut self) -> f64 {
        (self.next() >> 11) as f64 / (1u64 << 53) as f64
    }
    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }
    fn color(&mut self) -> String {
        format!("0x{:06x}", self.next() & 0xff_ffff)
    }
}

/// One scene source, `w`×`h` at 30 fps, `d` seconds long. `dark` makes black and dim scenes.
/// The cellular automata and the fractal zoom step at 4–10 Hz and are blended up to 30 fps
/// (`framerate`), so that content changes about as smoothly as real footage: a copy whose
/// timestamps are shifted by a frame or two still matches (an AVI remux has no pts, so each
/// frame moves by the B-frame delay, 2 frames here).
fn scene(rng: &mut Rng, w: u32, h: u32, d: f64, dark: bool) -> String {
    let s = rng.below(1 << 30);
    let lw = (w / 8).max(16);
    let lh = (h / 8).max(16);
    let src = if dark {
        match rng.below(4) {
            0 => format!("color=c=black:s={w}x{h}:r={FPS}"),
            1 => format!("color=c=0x0a0a0a:s={w}x{h}:r={FPS}"),
            2 => format!(
                "gradients=s={w}x{h}:r={FPS}:seed={s}:speed=0.02,colorlevels=romax=0.18:gomax=0.18:bomax=0.18"
            ),
            _ => format!(
                "life=s={lw}x{lh}:r=4:seed={s}:ratio=0.05:mold=0:life_color=0x303030:death_color=black,scale={w}:{h}:flags=bicubic,framerate=fps={FPS}:scene=100"
            ),
        }
    } else {
        match rng.below(6) {
            0 => {
                let flip = ["null", "hflip", "vflip", "hflip,vflip"][rng.below(4) as usize];
                format!("testsrc2=s={w}x{h}:r={FPS},{flip},hue=h={}", rng.below(360))
            }
            1 => format!(
                "mandelbrot=s={}x{}:r=10:maxiter=200:start_x={:.4}:start_y={:.4}:start_scale={:.3}:end_scale={:.4}:end_pts={},scale={w}:{h}:flags=bicubic,framerate=fps={FPS}:scene=100",
                (w / 4).max(16),
                (h / 4).max(16),
                -1.5 + rng.unit() * 1.0,
                -0.5 + rng.unit() * 1.0,
                1.0 + rng.unit() * 2.0,
                0.05 + rng.unit() * 0.3,
                50 + rng.below(200)
            ),
            2 => format!(
                "life=s={lw}x{lh}:r=4:seed={s}:ratio={:.2}:mold=10:life_color={}:death_color={},scale={w}:{h}:flags=bicubic,framerate=fps={FPS}:scene=100",
                0.1 + rng.unit() * 0.4,
                rng.color(),
                rng.color()
            ),
            3 => format!(
                "cellauto=s={lw}x{lh}:r=6:rule={}:seed={s}:random_fill_ratio={:.2},scale={w}:{h}:flags=bicubic,framerate=fps={FPS}:scene=100",
                [18, 30, 45, 57, 73, 90, 105, 110, 150][rng.below(9) as usize],
                0.2 + rng.unit() * 0.6
            ),
            4 => format!(
                "gradients=s={w}x{h}:r={FPS}:seed={s}:n={}:speed={:.3}:type={}",
                2 + rng.below(6),
                0.005 + rng.unit() * 0.03,
                ["linear", "radial", "circular", "spiral"][rng.below(4) as usize]
            ),
            _ => format!(
                "testsrc=s={}x{}:r={FPS},scale={w}:{h}:flags=bicubic,rotate=a={:.3}:c={}",
                (w / 2).max(16),
                (h / 2).max(16),
                rng.unit() * std::f64::consts::TAU,
                rng.color()
            ),
        }
    };
    format!("{src},trim=duration={d:.3},setpts=PTS-STARTPTS,format=yuv420p,setsar=1")
}

/// The filter graph of a clip: scenes of 3–6 s, joined, and a melodic tone.
fn graph(spec: &ClipSpec, dark: bool) -> String {
    let mut rng = Rng(spec.seed ^ if dark { 0xda4c } else { 0 });
    let (w, h) = (spec.width & !1, spec.height & !1);
    let mut parts = Vec::new();
    let mut t = 0.0;
    while t < spec.secs - 1e-6 {
        let mut d = 3.0 + rng.unit() * 3.0;
        if spec.secs - (t + d) < 1.0 {
            d = spec.secs - t;
        }
        // Whole frames, so the joined length is exact.
        let d = (d * FPS as f64).round() / FPS as f64;
        parts.push(scene(&mut rng, w, h, d.max(1.0 / FPS as f64), dark));
        t += d;
    }
    let mut g = String::new();
    for (i, p) in parts.iter().enumerate() {
        g.push_str(&format!("{p}[v{i}];\n"));
    }
    for i in 0..parts.len() {
        g.push_str(&format!("[v{i}]"));
    }
    g.push_str(&format!("concat=n={}:v=1:a=0[vout]", parts.len()));
    if spec.audio {
        let a = 3 + rng.below(40);
        let b = 1 + rng.below(23);
        let c = rng.below(24);
        // The note changes every 0.25 s: 24 semitones from 220 Hz, picked by a quadratic in n.
        let note = format!("mod(floor(4*t)*floor(4*t)*{a}+floor(4*t)*{b}+{c},24)");
        g.push_str(&format!(
            ";\naevalsrc=exprs='0.3*sin(2*PI*220*pow(2,{note}/12)*t)*(1-0.7*mod(4*t,1))':s=44100:d={:.3}[aout]",
            spec.secs
        ));
    }
    g
}

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

/// A unique temporary name next to `out`, with the same extension (ffmpeg picks the muxer from it).
fn temp_name(out: &Path) -> PathBuf {
    let n = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let stem = out
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    let ext = out
        .extension()
        .map(|e| format!(".{}", e.to_string_lossy()))
        .unwrap_or_default();
    out.with_file_name(format!("{stem}.part{}_{n}{ext}", std::process::id()))
}

fn io_err(p: &Path, e: std::io::Error) -> MediaError {
    MediaError::new(ErrorKind::Io, format!("{}: {e}", p.display()))
}

/// Runs ffmpeg with `args` + a temp output, then renames the temp file over `out`.
fn ffmpeg_to(t: &FfmpegTools, mut args: Vec<OsString>, out: &Path) -> Result<(), MediaError> {
    if let Some(dir) = out.parent() {
        std::fs::create_dir_all(dir).map_err(|e| io_err(dir, e))?;
    }
    let tmp = temp_name(out);
    args.push(tmp.as_os_str().to_owned());
    let res = runner::run_capture(&t.ffmpeg, &args, ENCODE_TIMEOUT, &CancelToken::new())
        .and_then(|_| std::fs::rename(&tmp, out).map_err(|e| io_err(out, e)));
    if res.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    res
}

fn head() -> Vec<OsString> {
    runner::os_args(["-hide_banner", "-nostdin", "-v", "error", "-y"])
}

fn make_base(t: &FfmpegTools, spec: &ClipSpec, dark: bool, out: &Path) -> Result<(), MediaError> {
    let script = temp_name(&out.with_extension("graph.txt"));
    std::fs::create_dir_all(out.parent().unwrap_or(Path::new("."))).map_err(|e| io_err(out, e))?;
    std::fs::write(&script, graph(spec, dark)).map_err(|e| io_err(&script, e))?;
    let mut args = head();
    args.push("-/filter_complex".into());
    args.push(script.as_os_str().to_owned());
    args.extend(runner::os_args(["-map", "[vout]"]));
    if spec.audio {
        args.extend(runner::os_args([
            "-map", "[aout]", "-c:a", "aac", "-b:a", "128k",
        ]));
    }
    args.extend(runner::os_args([
        "-c:v", "libx264", "-preset", "veryfast", "-crf", "18", "-pix_fmt", "yuv420p", "-r", "30",
    ]));
    let res = ffmpeg_to(t, args, out);
    let _ = std::fs::remove_file(&script);
    res
}

/// Scene changes every 3–6 s (seeded) from lavfi sources (testsrc2, mandelbrot, life,
/// cellauto, gradients, testsrc), H.264 + AAC MP4. The audio is melodic aevalsrc (the note
/// changes every 0.25 s, from the seed). The same spec gives the same content.
pub fn base_clip(t: &FfmpegTools, spec: &ClipSpec, out: &Path) -> Result<(), MediaError> {
    make_base(t, spec, false, out)
}

/// Like [`base_clip`], but with long black and dark scenes.
pub fn dark_clip(t: &FfmpegTools, spec: &ClipSpec, out: &Path) -> Result<(), MediaError> {
    make_base(t, spec, true, out)
}

/// `ffmpeg -y -i <src> <args...> <out>`, through the runner. Writes to a temp name, then renames.
pub fn derive(t: &FfmpegTools, src: &Path, args: &[&str], out: &Path) -> Result<(), MediaError> {
    derive_with_input(t, &[], src, args, out)
}

/// `derive` with input options before `-i` (for example `-display_rotation`).
pub fn derive_with_input(
    t: &FfmpegTools,
    input_args: &[&str],
    src: &Path,
    args: &[&str],
    out: &Path,
) -> Result<(), MediaError> {
    let mut a = head();
    a.extend(runner::os_args(input_args.iter().copied()));
    a.push("-i".into());
    a.push(src.as_os_str().to_owned());
    a.extend(runner::os_args(args.iter().copied()));
    ffmpeg_to(t, a, out)
}

/// The standard set of clips. See [`standard_set`].
#[derive(Clone, Debug, PartialEq)]
pub struct StandardSet {
    pub dir: PathBuf,
    /// 60 s, 1280×720, H.264 + AAC MP4 (seed 1).
    pub original: PathBuf,
    /// x264 CRF 30.
    pub reencode_crf30: PathBuf,
    /// Scaled to 480 lines (854×480).
    pub resize_480: PathBuf,
    /// `-c copy` into MKV.
    pub remux_mkv: PathBuf,
    /// `-c copy` into MOV.
    pub remux_mov: PathBuf,
    /// WebM does not allow H.264/AAC, so this one is re-encoded: VP9 + Opus.
    pub remux_webm: PathBuf,
    /// `-c copy` into AVI.
    pub remux_avi: PathBuf,
    /// 1280×720 padded into 1280×960 with black bars at the top and the bottom.
    pub letterbox: PathBuf,
    /// The original streams copied, with a display matrix that rotates 90° clockwise
    /// (`-display_rotation -90`, ffprobe `rotation: -90`).
    pub rotated_flag: PathBuf,
    /// The original content transposed by `transpose=1` (90° clockwise), no rotation flag.
    pub rotated_physical: PathBuf,
    /// Another 60-s clip (seed 2).
    pub unrelated: PathBuf,
    /// Another 60-s clip with long black and dark scenes (seed 3).
    pub black_heavy_unrelated: PathBuf,
    /// The original with its `moov` box overwritten (type `free`, content zeroed).
    pub corrupt: PathBuf,
    /// The first 40 % of the original's bytes.
    pub truncated: PathBuf,
}

fn ensure(
    out: &Path,
    make: impl FnOnce(&Path) -> Result<(), MediaError>,
) -> Result<PathBuf, MediaError> {
    if !out.is_file() {
        make(out)?;
    }
    Ok(out.to_path_buf())
}

/// Writes `bytes` to a temp name and renames it over `out`.
fn write_atomic(out: &Path, bytes: &[u8]) -> Result<(), MediaError> {
    let tmp = temp_name(out);
    std::fs::write(&tmp, bytes).map_err(|e| io_err(&tmp, e))?;
    std::fs::rename(&tmp, out).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        io_err(out, e)
    })
}

/// Overwrites the top-level `moov` box of an MP4: type `free`, content zeroed.
fn break_moov(bytes: &mut [u8]) -> bool {
    let mut pos = 0usize;
    while pos + 8 <= bytes.len() {
        let size32 = u32::from_be_bytes(bytes[pos..pos + 4].try_into().unwrap()) as u64;
        let (size, header) = match size32 {
            1 if pos + 16 <= bytes.len() => (
                u64::from_be_bytes(bytes[pos + 8..pos + 16].try_into().unwrap()),
                16,
            ),
            0 => ((bytes.len() - pos) as u64, 8),
            s => (s, 8),
        };
        if size < header as u64 {
            return false;
        }
        let end = (pos as u64 + size).min(bytes.len() as u64) as usize;
        if &bytes[pos + 4..pos + 8] == b"moov" {
            bytes[pos + 4..pos + 8].copy_from_slice(b"free");
            bytes[pos + header..end].fill(0);
            return true;
        }
        pos = end;
    }
    false
}

/// One box: (position, size, header length, type).
type BoxAt = (usize, usize, usize, [u8; 4]);

/// The child boxes in `bytes[start..end]`. None when a size does not fit.
fn boxes(bytes: &[u8], start: usize, end: usize) -> Option<Vec<BoxAt>> {
    let mut out = Vec::new();
    let mut pos = start;
    while pos + 8 <= end {
        let size32 = u32::from_be_bytes(bytes[pos..pos + 4].try_into().unwrap()) as u64;
        let (size, header) = match size32 {
            1 if pos + 16 <= end => (
                u64::from_be_bytes(bytes[pos + 8..pos + 16].try_into().unwrap()),
                16,
            ),
            0 => ((end - pos) as u64, 8),
            s => (s, 8),
        };
        if size < header as u64 || pos as u64 + size > end as u64 {
            return None;
        }
        let kind: [u8; 4] = bytes[pos + 4..pos + 8].try_into().unwrap();
        out.push((pos, size as usize, header, kind));
        pos += size as usize;
    }
    Some(out)
}

/// Moves the `udta` box of the top-level `moov` in front of its first `trak`. ffmpeg's MP4
/// demuxer creates the cover-art stream (`udta/meta/ilst/covr`) when it reads that box, so
/// the cover becomes stream 0, before the real video. The moov keeps its size and every
/// other byte keeps its file position, so the chunk offsets stay valid.
fn move_udta_first(bytes: &mut [u8]) -> bool {
    let Some(top) = boxes(bytes, 0, bytes.len()) else {
        return false;
    };
    let Some(&(pos, size, header, _)) = top.iter().find(|b| &b.3 == b"moov") else {
        return false;
    };
    let (start, end) = (pos + header, pos + size);
    let Some(kids) = boxes(bytes, start, end) else {
        return false;
    };
    let (Some(u), Some(tr)) = (
        kids.iter().position(|b| &b.3 == b"udta"),
        kids.iter().position(|b| &b.3 == b"trak"),
    ) else {
        return false;
    };
    if u < tr {
        return true;
    }
    let mut parts: Vec<&[u8]> = kids.iter().map(|b| &bytes[b.0..b.0 + b.1]).collect();
    let udta = parts.remove(u);
    parts.insert(tr, udta);
    let joined = parts.concat();
    bytes[start..end].copy_from_slice(&joined);
    true
}

/// A copy of the MP4 `src` (video and audio streams copied) with a still picture as cover
/// art (`covr`, disposition `attached_pic`) that ffmpeg reports as the FIRST video stream.
/// The picture is the first frame of `testsrc2` at 640×360, the same for every call.
pub fn cover_art_copy(t: &FfmpegTools, src: &Path, out: &Path) -> Result<(), MediaError> {
    let cover = temp_name(&out.with_extension("cover.png"));
    let mut a = head();
    a.extend(runner::os_args([
        "-f",
        "lavfi",
        "-i",
        "testsrc2=s=640x360:r=1",
        "-frames:v",
        "1",
        "-f",
        "image2",
        "-c:v",
        "png",
    ]));
    a.push(cover.as_os_str().to_owned());
    runner::run_capture(&t.ffmpeg, &a, ENCODE_TIMEOUT, &CancelToken::new())?;
    let mux = temp_name(out);
    let mut a = head();
    a.push("-i".into());
    a.push(cover.as_os_str().to_owned());
    a.push("-i".into());
    a.push(src.as_os_str().to_owned());
    a.extend(runner::os_args([
        "-map",
        "0:v",
        "-map",
        "1:v",
        "-map",
        "1:a?",
        "-c",
        "copy",
        "-disposition:v:0",
        "attached_pic",
        "-f",
        "mp4",
    ]));
    a.push(mux.as_os_str().to_owned());
    let res =
        runner::run_capture(&t.ffmpeg, &a, ENCODE_TIMEOUT, &CancelToken::new()).and_then(|_| {
            let mut bytes = std::fs::read(&mux).map_err(|e| io_err(&mux, e))?;
            if !move_udta_first(&mut bytes) {
                return Err(MediaError::new(
                    ErrorKind::Other,
                    "cover art copy: no moov/udta/trak to reorder",
                ));
            }
            write_atomic(out, &bytes)
        });
    let _ = std::fs::remove_file(&cover);
    let _ = std::fs::remove_file(&mux);
    res
}

/// Makes the set in `dir` (60 s, 1280×720 base). A file that already exists is not made again.
/// It is safe when two test processes run at the same time: write to a temp name, then rename.
pub fn standard_set(t: &FfmpegTools, dir: &Path) -> Result<StandardSet, MediaError> {
    // One maker per process; other processes are handled by the temp-and-rename writes.
    static LOCK: Mutex<()> = Mutex::new(());
    let _lock = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    std::fs::create_dir_all(dir).map_err(|e| io_err(dir, e))?;
    let p = |name: &str| dir.join(name);
    let spec = |seed| ClipSpec {
        seed,
        secs: 60.0,
        width: 1280,
        height: 720,
        audio: true,
    };

    let original = ensure(&p("original.mp4"), |o| base_clip(t, &spec(1), o))?;
    let d = |out: &str, args: &[&str]| ensure(&p(out), |o| derive(t, &original, args, o));
    let reencode_crf30 = d(
        "reencode_crf30.mp4",
        &[
            "-c:v", "libx264", "-preset", "veryfast", "-crf", "30", "-c:a", "aac", "-b:a", "96k",
        ],
    )?;
    let resize_480 = d(
        "resize_480.mp4",
        &[
            "-vf",
            "scale=-2:480",
            "-c:v",
            "libx264",
            "-preset",
            "veryfast",
            "-crf",
            "23",
            "-c:a",
            "copy",
        ],
    )?;
    let remux_mkv = d("remux.mkv", &["-c", "copy"])?;
    let remux_mov = d("remux.mov", &["-c", "copy"])?;
    let remux_webm = d(
        "remux.webm",
        &[
            "-c:v",
            "libvpx-vp9",
            "-b:v",
            "0",
            "-crf",
            "34",
            "-deadline",
            "realtime",
            "-cpu-used",
            "8",
            "-row-mt",
            "1",
            "-c:a",
            "libopus",
            "-b:a",
            "96k",
        ],
    )?;
    let remux_avi = d("remux.avi", &["-c", "copy"])?;
    let letterbox = d(
        "letterbox.mp4",
        &[
            "-vf",
            "pad=1280:960:0:120:black",
            "-c:v",
            "libx264",
            "-preset",
            "veryfast",
            "-crf",
            "20",
            "-c:a",
            "copy",
        ],
    )?;
    let rotated_flag = ensure(&p("rotated_flag.mp4"), |o| {
        derive_with_input(
            t,
            &["-display_rotation:v:0", "-90"],
            &original,
            &["-c", "copy"],
            o,
        )
    })?;
    let rotated_physical = d(
        "rotated_physical.mp4",
        &[
            "-vf",
            "transpose=1",
            "-c:v",
            "libx264",
            "-preset",
            "veryfast",
            "-crf",
            "18",
            "-c:a",
            "copy",
        ],
    )?;
    let unrelated = ensure(&p("unrelated.mp4"), |o| base_clip(t, &spec(2), o))?;
    let black_heavy_unrelated = ensure(&p("black_heavy_unrelated.mp4"), |o| {
        dark_clip(t, &spec(3), o)
    })?;

    let bytes = std::fs::read(&original).map_err(|e| io_err(&original, e))?;
    let corrupt = ensure(&p("corrupt.mp4"), |o| {
        let mut b = bytes.clone();
        if !break_moov(&mut b) {
            return Err(MediaError::new(
                ErrorKind::Other,
                "no moov box in the original",
            ));
        }
        write_atomic(o, &b)
    })?;
    let truncated = ensure(&p("truncated.mp4"), |o| {
        write_atomic(o, &bytes[..bytes.len() * 2 / 5])
    })?;

    Ok(StandardSet {
        dir: dir.to_path_buf(),
        original,
        reencode_crf30,
        resize_480,
        remux_mkv,
        remux_mov,
        remux_webm,
        remux_avi,
        letterbox,
        rotated_flag,
        rotated_physical,
        unrelated,
        black_heavy_unrelated,
        corrupt,
        truncated,
    })
}

/// The shared clip folder: `%TEMP%\dvf-testclips\v1`.
pub fn default_dir() -> PathBuf {
    std::env::temp_dir().join("dvf-testclips").join("v1")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn graph_is_deterministic_and_seeded() {
        let spec = ClipSpec {
            seed: 1,
            secs: 60.0,
            width: 1280,
            height: 720,
            audio: true,
        };
        assert_eq!(graph(&spec, false), graph(&spec, false));
        assert_ne!(
            graph(&spec, false),
            graph(
                &ClipSpec {
                    seed: 2,
                    ..spec.clone()
                },
                false
            )
        );
        assert_ne!(graph(&spec, false), graph(&spec, true));
        let g = graph(&spec, false);
        let scenes = g.matches("trim=duration=").count();
        assert!((10..=20).contains(&scenes), "{scenes} scenes");
        assert!(g.contains("aevalsrc"));
    }

    #[test]
    fn move_udta_first_reorders_moov_children() {
        let bx = |kind: &[u8; 4], body: &[u8]| {
            let mut v = ((8 + body.len()) as u32).to_be_bytes().to_vec();
            v.extend_from_slice(kind);
            v.extend_from_slice(body);
            v
        };
        let inner = [
            bx(b"mvhd", b"m"),
            bx(b"trak", b"t1"),
            bx(b"trak", b"t2"),
            bx(b"udta", b"cov"),
        ]
        .concat();
        let mut file = [
            bx(b"ftyp", b"isom"),
            bx(b"mdat", b"data"),
            bx(b"moov", &inner),
        ]
        .concat();
        let len = file.len();
        assert!(move_udta_first(&mut file));
        assert_eq!(file.len(), len);
        let moov = boxes(&file, 0, len).unwrap()[2];
        let kids = boxes(&file, moov.0 + 8, moov.0 + moov.1).unwrap();
        let kinds: Vec<&[u8; 4]> = kids.iter().map(|k| &k.3).collect();
        assert_eq!(kinds, [b"mvhd", b"udta", b"trak", b"trak"]);
        assert_eq!(&file[8..12], b"isom");
        assert_eq!(&file[20..24], b"data");
    }

    #[test]
    fn break_moov_finds_the_box() {
        let mut b = Vec::new();
        b.extend_from_slice(&16u32.to_be_bytes());
        b.extend_from_slice(b"ftypisom\0\0\0\0");
        b.extend_from_slice(&12u32.to_be_bytes());
        b.extend_from_slice(b"moov\x01\x02\x03\x04");
        assert!(break_moov(&mut b));
        assert_eq!(&b[20..24], b"free");
        assert_eq!(&b[24..28], &[0, 0, 0, 0]);
        assert!(!break_moov(&mut b));
    }
}
