//! Frame extraction through ffmpeg: accurate seeks, autorotate, scaling inside ffmpeg, raw
//! frames through the stdout pipe.
//!
//! The chosen form (measured in `docs\probes.md`): one ffmpeg process per file with one `-ss`
//! input per sample time, each trimmed to its first frame and joined with `concat` into one
//! raw stream. Each input uses the stream specifier `V:0`: the first video stream that is not
//! an attached picture (cover art). When that stream is short (a sample past the end, a broken part of the file),
//! the samples are taken again one process each, so every missing frame keeps its own index.

use std::ffi::OsString;
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use dvf_model::{ANALYSIS_SIZE, CancelToken, ErrorKind, MediaError, SAMPLE_COUNT};

use crate::FfmpegTools;
use crate::runner;

/// A grey frame, row-major, one byte per pixel.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GrayFrame {
    pub w: u32,
    pub h: u32,
    pub data: Vec<u8>,
}

/// The frame size at which the sampling timeout starts to grow (1920×1080).
const TIMEOUT_BASE_PIXELS: f64 = 2_073_600.0;
/// The largest growth factor of the sampling timeout.
const TIMEOUT_MAX_FACTOR: f64 = 8.0;

/// The sampling timeout: 20 s + 3 s per sample (spec §6.10), times the frame size in units
/// of 1920×1080, clamped to 1..8 (`pixels` = display width × height; 0 = unknown = 1).
pub fn sampling_timeout(samples: usize, pixels: u64) -> Duration {
    let base = (20 + 3 * samples as u64) as f64;
    let factor = (pixels as f64 / TIMEOUT_BASE_PIXELS).clamp(1.0, TIMEOUT_MAX_FACTOR);
    Duration::from_secs_f64(base * factor)
}

/// How the frames are taken. `Default` is the measured choice; the other forms exist for the
/// probe bench (`examples/extract_bench.rs`).
#[doc(hidden)]
#[derive(Clone, Debug, PartialEq)]
pub struct Strategy {
    /// One process with K `-ss` inputs (true), or one process per sample (false).
    pub multi_input: bool,
    /// Per-sample processes run this many at a time (per-sample form only).
    pub parallel: usize,
    /// `-skip_frame noref` on each input (the plan calls it "nonref"; ffmpeg spells the value `noref`).
    pub skip_nonref: bool,
    /// `-hwaccel <name>` on each input.
    pub hwaccel: Option<String>,
    /// `-threads <n>` for each decoder (None = ffmpeg's default, or adaptive, see below).
    pub threads: Option<u32>,
    /// With `threads: None`: when several extractions run at the same time in this process,
    /// each decoder gets `max(1, logical cores / running extractions)` threads, else
    /// ffmpeg's default. The thread count never changes the decoded frames (measured).
    pub adaptive_threads: bool,
    /// Split the K inputs over several processes (one after the other) so that the decoders
    /// that are open at the same time stay inside `MEMORY_BUDGET`, see `inputs_per_process`.
    pub memory_bound: bool,
}

impl Default for Strategy {
    fn default() -> Self {
        Strategy {
            multi_input: true,
            parallel: 1,
            skip_nonref: false,
            hwaccel: None,
            threads: None,
            adaptive_threads: true,
            memory_bound: true,
        }
    }
}

/// The output of one sample time: `frame_bytes` raw bytes, or None.
pub(crate) type RawFrames = Vec<Option<Vec<u8>>>;

/// One sample on its own: the frame, None (no frame at that time), or the error of its run.
type SampleResult = Result<Option<Vec<u8>>, MediaError>;

fn secs_arg(t: f64) -> OsString {
    OsString::from(format!("{:.6}", t.max(0.0)))
}

fn push_input(args: &mut Vec<OsString>, s: &Strategy, path: &Path, t: f64) {
    if s.skip_nonref {
        args.extend(runner::os_args(["-skip_frame", "noref"]));
    }
    if let Some(hw) = &s.hwaccel {
        args.extend(runner::os_args(["-hwaccel", hw.as_str()]));
    }
    if let Some(n) = s.threads {
        args.push("-threads".into());
        args.push(n.to_string().into());
    }
    args.push("-ss".into());
    args.push(secs_arg(t));
    args.push("-i".into());
    args.push(path.as_os_str().to_owned());
}

/// The ffmpeg arguments for one process that takes the first frame at or after each time.
fn build_args(path: &Path, times: &[f64], vf: &str, pix_fmt: &str, s: &Strategy) -> Vec<OsString> {
    let mut args = runner::os_args(["-hide_banner", "-nostdin", "-v", "error"]);
    for &t in times {
        push_input(&mut args, s, path, t);
    }
    let mut graph = String::new();
    for i in 0..times.len() {
        graph.push_str(&format!(
            "[{i}:V:0]trim=end_frame=1,setpts=PTS-STARTPTS,{vf}[s{i}];"
        ));
    }
    for i in 0..times.len() {
        graph.push_str(&format!("[s{i}]"));
    }
    graph.push_str(&format!("concat=n={}:v=1:a=0[out]", times.len()));
    args.extend(runner::os_args([
        "-filter_complex",
        graph.as_str(),
        "-map",
        "[out]",
        "-fps_mode",
        "passthrough",
        "-f",
        "rawvideo",
        "-pix_fmt",
        pix_fmt,
        "pipe:1",
    ]));
    args
}

/// The number of extractions running in this process.
static RUNNING: AtomicUsize = AtomicUsize::new(0);

/// Counts one running extraction while it lives.
struct Running;

impl Running {
    fn start() -> Running {
        RUNNING.fetch_add(1, Ordering::SeqCst);
        Running
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        RUNNING.fetch_sub(1, Ordering::SeqCst);
    }
}

/// The decoder threads for the extractions running now (this one included).
fn adaptive_threads() -> Option<u32> {
    let running = RUNNING.load(Ordering::SeqCst).max(1);
    if running == 1 {
        return None;
    }
    let cores = std::thread::available_parallelism().map_or(4, |n| n.get());
    Some((cores / running).max(1) as u32)
}

/// The memory one extraction may use for its open decoders (measured in `docs\probes.md`:
/// every `-ss` input keeps its own decoder alive until the process ends).
const MEMORY_BUDGET: u64 = 1536 * 1024 * 1024;
/// The measured peak private bytes of one open decoder: about
/// `pixels * (DECODER_BYTES_PER_PIXEL + DECODER_BYTES_PER_PIXEL_THREAD * threads)`
/// (H.264 1080p and HEVC 2160p, threads 1 to 17).
const DECODER_BYTES_PER_PIXEL: u64 = 20;
const DECODER_BYTES_PER_PIXEL_THREAD: u64 = 4;
/// ffmpeg's automatic decoder thread count is at most this.
const AUTO_THREADS_MAX: u64 = 16;

/// How many `-ss` inputs one process may hold so that its decoders stay inside
/// `MEMORY_BUDGET`. `pixels` 0 (unknown) counts as 1920x1080; `threads` None is ffmpeg's
/// automatic count (logical cores + 1, at most 16).
pub(crate) fn inputs_per_process(pixels: u64, threads: Option<u32>, cores: usize) -> usize {
    let pixels = if pixels == 0 { 1920 * 1080 } else { pixels };
    let threads = threads.map_or((cores as u64 + 1).min(AUTO_THREADS_MAX), u64::from);
    let per_input =
        pixels * (DECODER_BYTES_PER_PIXEL + DECODER_BYTES_PER_PIXEL_THREAD * threads.max(1));
    (MEMORY_BUDGET / per_input.max(1)).clamp(1, SAMPLE_COUNT as u64) as usize
}

/// Takes one raw frame per time. `vf` must end in a fixed size and `pix_fmt`, so that each
/// frame is exactly `frame_bytes` long. `pixels` (display width × height) scales the timeout.
#[allow(clippy::too_many_arguments)]
pub(crate) fn extract_raw(
    t: &FfmpegTools,
    path: &Path,
    times: &[f64],
    vf: &str,
    pix_fmt: &str,
    frame_bytes: usize,
    pixels: u64,
    strategy: &Strategy,
    cancel: &CancelToken,
) -> Result<RawFrames, MediaError> {
    if times.is_empty() {
        return Ok(Vec::new());
    }
    let _running = Running::start();
    let mut adapted;
    let strategy = if strategy.threads.is_none() && strategy.adaptive_threads {
        adapted = strategy.clone();
        adapted.threads = adaptive_threads();
        &adapted
    } else {
        strategy
    };
    let deadline = Instant::now() + sampling_timeout(times.len(), pixels);
    let left = || deadline.saturating_duration_since(Instant::now());
    let mut results: Vec<SampleResult> = Vec::with_capacity(times.len());
    if strategy.multi_input {
        let per = if strategy.memory_bound {
            let cores = std::thread::available_parallelism().map_or(4, |n| n.get());
            inputs_per_process(pixels, strategy.threads, cores)
        } else {
            times.len()
        };
        // Equal batches, one process each, one after the other.
        let batches = times.len().div_ceil(per);
        let size = times.len().div_ceil(batches);
        for batch in times.chunks(size) {
            let args = build_args(path, batch, vf, pix_fmt, strategy);
            match runner::run_capture(&t.ffmpeg, &args, left(), cancel) {
                Ok(out) if out.len() == frame_bytes * batch.len() => {
                    results.extend(out.chunks_exact(frame_bytes).map(|c| Ok(Some(c.to_vec()))));
                }
                Err(e) if matches!(e.kind, ErrorKind::Cancelled | ErrorKind::Timeout) => {
                    return Err(e);
                }
                // A short stream or a failed run: find the missing samples one by one.
                _ => results.extend(per_sample(
                    t,
                    path,
                    batch,
                    vf,
                    pix_fmt,
                    frame_bytes,
                    strategy,
                    deadline,
                    cancel,
                )?),
            }
        }
    } else {
        results = per_sample(
            t,
            path,
            times,
            vf,
            pix_fmt,
            frame_bytes,
            strategy,
            deadline,
            cancel,
        )?;
    }
    // Every sample failed to run: the file itself cannot be read.
    if results.iter().all(Result::is_err) {
        if let Some(Err(e)) = results.into_iter().next() {
            return Err(e);
        }
        unreachable!("times is not empty");
    }
    Ok(results.into_iter().map(|r| r.ok().flatten()).collect())
}

/// The result of each sample on its own (one process per sample). Err only for a cancel or a
/// timeout; a sample that fails to run is an `Unreadable` entry.
#[allow(clippy::too_many_arguments)]
fn per_sample(
    t: &FfmpegTools,
    path: &Path,
    times: &[f64],
    vf: &str,
    pix_fmt: &str,
    frame_bytes: usize,
    strategy: &Strategy,
    deadline: Instant,
    cancel: &CancelToken,
) -> Result<Vec<SampleResult>, MediaError> {
    let one = |time: f64| -> SampleResult {
        let mut args = build_args(path, &[time], vf, pix_fmt, strategy);
        // "-frames:v 1" before the output name, so ffmpeg stops at the first frame.
        let at = args.len() - 1;
        args.splice(at..at, runner::os_args(["-frames:v", "1"]));
        let left = deadline.saturating_duration_since(Instant::now());
        match runner::run_capture(&t.ffmpeg, &args, left, cancel) {
            Ok(out) if out.len() >= frame_bytes => Ok(Some(out[..frame_bytes].to_vec())),
            Ok(_) => Ok(None),
            Err(e) if matches!(e.kind, ErrorKind::Cancelled | ErrorKind::Timeout) => Err(e),
            Err(e) => Err(MediaError::new(ErrorKind::Unreadable, e.message)),
        }
    };
    let parallel = strategy.parallel.max(1);
    let mut results: Vec<SampleResult> = Vec::with_capacity(times.len());
    for chunk in times.chunks(parallel) {
        if parallel == 1 {
            results.push(one(chunk[0]));
        } else {
            let part: Vec<_> = std::thread::scope(|s| {
                let handles: Vec<_> = chunk.iter().map(|&tm| s.spawn(move || one(tm))).collect();
                handles
                    .into_iter()
                    .map(|h| {
                        h.join().unwrap_or_else(|_| {
                            Err(MediaError::new(ErrorKind::Other, "extract thread panicked"))
                        })
                    })
                    .collect()
            });
            results.extend(part);
        }
        if let Some(Err(e)) = results.iter().find(
            |r| matches!(r, Err(e) if matches!(e.kind, ErrorKind::Cancelled | ErrorKind::Timeout)),
        ) {
            return Err(e.clone());
        }
    }
    Ok(results)
}

/// The grey analysis filter: area scaling to `ANALYSIS_SIZE`², full-range grey.
pub(crate) fn gray_filter() -> String {
    format!("scale={n}:{n}:flags=area,format=gray", n = ANALYSIS_SIZE)
}

/// Takes the frame at or right after each time, scaled to `ANALYSIS_SIZE`² full-range grey.
/// A frame that cannot be decoded is None at its own index. `pixels` (display width × height,
/// 0 when unknown) scales the timeout, see `sampling_timeout`.
pub fn extract_gray(
    t: &FfmpegTools,
    path: &Path,
    times: &[f64],
    pixels: u64,
    cancel: &CancelToken,
) -> Result<Vec<Option<GrayFrame>>, MediaError> {
    extract_gray_with(t, path, times, pixels, &Strategy::default(), cancel)
}

/// `extract_gray` with an explicit strategy (for the probe bench).
#[doc(hidden)]
pub fn extract_gray_with(
    t: &FfmpegTools,
    path: &Path,
    times: &[f64],
    pixels: u64,
    strategy: &Strategy,
    cancel: &CancelToken,
) -> Result<Vec<Option<GrayFrame>>, MediaError> {
    let n = ANALYSIS_SIZE;
    let raw = extract_raw(
        t,
        path,
        times,
        &gray_filter(),
        "gray",
        (n * n) as usize,
        pixels,
        strategy,
        cancel,
    )?;
    Ok(raw
        .into_iter()
        .map(|f| f.map(|data| GrayFrame { w: n, h: n, data }))
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sampling_timeout_scales_with_pixels() {
        let secs = |n, p| sampling_timeout(n, p).as_secs_f64();
        assert_eq!(secs(16, 0), 68.0);
        assert_eq!(secs(16, 2_073_600), 68.0);
        assert_eq!(secs(16, 8_294_400), 272.0);
        assert_eq!(secs(16, 100_000_000), 544.0);
    }

    #[test]
    fn inputs_per_process_follows_the_memory_budget() {
        // ffmpeg's automatic threads on 16 cores (17, capped at 16).
        assert_eq!(inputs_per_process(3840 * 2160, None, 16), 2);
        assert_eq!(inputs_per_process(1920 * 1080, None, 16), 9);
        assert_eq!(inputs_per_process(0, None, 16), 9);
        assert_eq!(inputs_per_process(1280 * 720, None, 16), 16);
        // Eight extractions at once on 16 cores: 2 threads each.
        assert_eq!(inputs_per_process(3840 * 2160, Some(2), 16), 6);
        assert_eq!(inputs_per_process(1920 * 1080, Some(2), 16), 16);
        // Never 0, never more than the sample count.
        assert_eq!(inputs_per_process(100_000_000, None, 64), 1);
        assert_eq!(inputs_per_process(1, Some(1), 1), SAMPLE_COUNT);
    }

    #[test]
    fn graph_skips_attached_pictures() {
        let args = build_args(
            Path::new("a.mp4"),
            &[1.0, 2.0],
            "null",
            "gray",
            &Strategy::default(),
        );
        let graph = args
            .iter()
            .find(|a| a.to_string_lossy().contains("concat"))
            .unwrap();
        let graph = graph.to_string_lossy();
        assert!(
            graph.contains("[0:V:0]") && graph.contains("[1:V:0]"),
            "{graph}"
        );
        assert!(!graph.contains(":v:0]"), "{graph}");
    }
}
