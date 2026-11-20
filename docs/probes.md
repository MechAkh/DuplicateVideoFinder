# Probes

## Task 2: frame extraction for the visual fingerprint (2026-11-20)

Bench: `crates\dvf-media\examples\extract_bench.rs`, run through the window guard.
Machine: 16 logical cores, ffmpeg 8.0.1 essentials (static). Each file is sampled at
`sample_times(duration)` (16 times) and each sample is scaled to 128×128 grey.

Test files (made by the bench under `%TEMP%\dvf-probe`, synthetic `testclips` content):

- `long1080.mp4`: 20 min 1080p30 H.264 (x264 veryfast, CRF 18, GOP 250), and a CRF 28
  re-encode of it.
- `hevc4k.mp4`: 2 min 3840×2160 HEVC (x265 ultrafast, CRF 24), and a CRF 30 re-encode.

### One file at a time

"Identical bytes" compares two runs of the same strategy. "Frames equal" compares the 16
frames with the default strategy. The distances are the mean dHash and pHash bits between
the original and its re-encode (16 samples).

| Strategy | 1080p 20 min (s) | 2160p HEVC (s) | identical | frames equal | dHash / pHash 1080p | dHash / pHash 2160p |
|---|---|---|---|---|---|---|
| multi-input, threads auto (default) | 1.60 / 1.62 | 8.51 / 8.07 | yes | 16/16 | 0.19 / 0.50 | 1.56 / 2.25 |
| multi-input, `-skip_frame noref` | 1.28 | 5.3 / 5.8 | yes | 7/16, 8/16 | 0.50 / 1.12 | 1.44 / 2.00 |
| multi-input, `-hwaccel d3d11va` | 2.66 / 3.04 | 11.3 / 11.0 | yes | 16/16 | same | same |
| multi-input, threads 1 | 4.1 / 4.3 | 31.8 / 35.1 | yes | 16/16 | same | same |
| multi-input, threads 2 | 2.7 / 4.2 | 17.8 / 17.6 | yes | 16/16 | same | same |
| multi-input, threads 1, noref | 2.7 / 3.1 | 17.7 / 18.8 | yes | 8/16 | as noref | as noref |
| per-sample, sequential | 2.6 / 2.7 | 9.5 / 8.8 | yes | 16/16 | same | same |
| per-sample, 4 parallel | 1.39 / 1.42 | 7.45 / 7.55 | yes | 16/16 | same | same |
| per-sample, 4 parallel, noref | 1.09 / 1.17 | 4.91 / 4.91 | yes | 8/16 | as noref | as noref |

### Eight files at the same time (default multi-input strategy)

Throughput = wall time / 8.

| Decoder threads | 1080p 20 min (s/file) | 2160p HEVC (s/file) | 2160p timeouts (68 s) |
|---|---|---|---|
| auto (ffmpeg default) | 1.23 – 1.53 | 9.4 – 10.4 | most runs |
| adaptive (chosen) | 1.06 | 9.03 | 8 |
| 1 | 0.96 – 1.04 | 8.55 | some |
| 2 | 0.93 – 1.03 | 8.56 | some |

### Choice

```
ffmpeg -hide_banner -nostdin -v error
       [-threads N] -ss T1 -i <path>  ...  [-threads N] -ss T16 -i <path>
       -filter_complex "[0:V:0]trim=end_frame=1,setpts=PTS-STARTPTS,scale=128:128:flags=area,format=gray[s0];
                        ... [s0][s1]...concat=n=16:v=1:a=0[out]"
       -map [out] -fps_mode passthrough -f rawvideo -pix_fmt gray pipe:1
```

- One process, one input per sample time (`-ss` before `-i` is an accurate seek in
  ffmpeg 8), the first frame of each input, concatenated into one raw grey stream. When
  the decoders of 16 inputs would not fit the memory budget, the 16 inputs are split into
  equal batches, one process after the other (see "Memory" below).
- `V:0`, not `v:0`, in the filter graph, in the ffprobe packet scan and in the SAR query:
  capital `V` skips attached pictures. A file whose first video stream is cover art
  (`covr`) otherwise samples the cover 16 times (with `v:0` the concat stream even comes
  back empty: `TooFewFrames`). ffmpeg 8.0.1 accepts `[0:V:0]` in `-filter_complex` and
  `-select_streams V:0` in ffprobe (checked; test `cover_art_first_stream_is_ignored`).
- When the stream holds fewer than 16 frames (a sample past the real end, a broken
  region), the extraction falls back to one process per sample (`-frames:v 1`), so a
  missing sample stays at its own index.
- Software decode. `d3d11va` was slower at both sizes (the frames go back to system
  memory, and the upload/download costs more than the decode of one frame per GOP).
- No `-skip_frame noref` (the plan's "nonref" is spelled `noref`). It is 20–40 % faster,
  but it picks a different frame for about half of the samples, and which frame it picks
  depends on the encoder's reference structure: a re-encode doubled the 1080p distance
  (0.19 → 0.50 dHash). The frame choice must depend on the time only.
- Adaptive decoder threads: with one extraction running, ffmpeg chooses (fastest for one
  file); with N running, each gets `-threads max(1, cores / N)`. On 1080p it matches the
  fixed 1–2 threads under load (1.06 vs 1.03 s/file) without the 2.6× slowdown of
  threads 1 for a single file.
- Scaling: `flags=area` to 128×128 in ffmpeg, full range grey; the crop, the 9×8 dHash and
  the 32×32 DCT pHash are computed in Rust from the 128×128 frame.

### Decode cost per file (default strategy, 5 runs, other agents busy on the PC)

| File | Time (s) |
|---|---|
| 60 s 720p30 H.264 (`testclips` original) | 1.36, 1.38, 1.43, 1.45, 1.74 |
| 20 min 1080p30 H.264 | 1.72, 1.76, 1.92, 2.50, 3.09 |

### Notes

- AVI has no pts: a `-c copy` remux into AVI shows every frame 2 frames late (the
  B-frame delay). With smooth content the distance stays small (2.69 / 3.12 bits on the
  test clips); with content that changes each frame it was 4.4 / 4.9.
- 4K HEVC, eight at once: the spec's sampling timeout (20 + 3 × 16 = 68 s) was too short
  (about 70 s each, many timeouts). Fix round 1: the timeout scales with the frame size,
  `(20 + 3 × samples) s × clamp(pixels / (1920×1080), 1, 8)` (272 s for 2160p), and the
  memory bound below removed the paging. Eight 4K files at once now finish with no
  timeout.

## Task 2, fix round 1: memory of one extraction (2026-11-20)

Measured with `memprobe.py` (scratchpad, not in the repo): the same ffmpeg command line as
`extract.rs`, `GetProcessMemoryInfo` of each ffmpeg after it exits. Peak private bytes
(peak working set within 5 %). PC: 16 logical cores, 23.7 GB RAM. "Batch" = `-ss` inputs
per process; a batched extraction runs its processes one after the other.

| File | Threads | Batch | Time (s) | Peak private, one process (MB) | 8 at once: sum (MB) |
|---|---|---|---|---|---|
| 1080p 20 min | auto | 16 (old) | 1.59 | 2 591 | |
| 1080p 20 min | 1 / 2 / 4 / 8 | 16 | 3.95 / 2.66 / 1.83 / 1.51 | 867 / 1 022 / 1 239 / 1 689 | |
| 1080p 20 min | auto | 8 (new) | 1.64 | 1 314 | |
| 1080p 20 min | auto | 4 / 2 | 1.80 / 1.98 | 674 / 355 | |
| 1080p 20 min | 2 (adaptive, 8 at once) | 16 (new) | 7.1–7.6 wall | 1 079 – 1 100 | 8 301 – 8 338 |
| 2160p HEVC | auto | 16 (old) | 7.72 | 9 106 | |
| 2160p HEVC | 1 / 2 / 4 / 8 | 16 | 33.2 / 21.9 / 13.8 / 9.0 | 2 918 / 3 440 / 4 388 / 5 842 | |
| 2160p HEVC | auto | 4 / 2 (new) | 7.88 / 8.13–8.57 | 2 307 / 1 145–1 178 | |
| 2160p HEVC | 2 (adaptive, 8 at once) | 16 (old) | 53.5 wall | 3 488 | 27 260 |
| 2160p HEVC | 2 (adaptive, 8 at once) | 6 (new) | 57.4 wall | 1 320 | 10 489 |

Every open `-ss` input keeps its decoder (and its frame-thread contexts) alive until the
process ends, so the memory grows with the number of inputs, the frame size and the
threads: about `pixels × (20 + 4 × threads)` bytes per input (auto threads = cores + 1,
at most 16). One 4K extraction peaked at 9.1 GB, above the 1.5 GB limit, so it is bounded:

- `inputs_per_process(pixels, threads, cores)` = `1.5 GiB / (pixels × (20 + 4 × threads))`,
  clamped to 1..16; the 16 inputs go into equal batches of at most that size. On this PC:
  2160p auto threads → 2 per process (8 processes), 1080p → 8 (2 processes), 720p and
  smaller → 16 (1 process); with 8 extractions at once (2 threads each) 2160p → 6
  (3 processes), 1080p → 16.
- Cost, default strategy through the real code (`extract_bench --time`, 5 runs):
  2160p HEVC 9.4–11.1 s (was 7.7–8.5 s), 1080p 20 min 1.64–1.75 s (was 1.6–1.9 s),
  60 s 720p 1.11–1.15 s (unchanged, one process).
- Eight at once (`extract_bench --concurrency`), throughput: 1080p 1.08 s/file (adaptive),
  2160p 8.79 s/file adaptive, 7.67–7.78 s/file with auto or 2 threads, and no timeout
  (before: 9.0–10.4 s/file and 8–18 timeouts).
