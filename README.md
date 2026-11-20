# Duplicate Video Finder

Find duplicate and near-duplicate **videos** across any number of folders.
The app finds re-encoded, resized, letterboxed, re-compressed and
re-containered copies of the same footage, and byte-identical copies. As an
option, it also finds **cut copies**: a copy with the start or the end cut
off. Review each group side by side, let the app pick which copies to remove,
and send them to the **Recycle Bin**. Nothing is ever deleted permanently, and
Undo brings the last batch back.

Version 2.0.0. A Windows 10/11 x64 desktop app in one file, with no installer.

### New in v2

- Rewritten in Rust, with a Tauri 2 shell and a plain HTML/CSS/JS UI in
  WebView2. v1 was Python and tkinter.
- A more robust matcher: 16 frames for each video, a bad frame no longer
  breaks a match, flat frames are ignored, and black bars are cropped.
- Optional cut-copy search, based on the soundtrack and then checked by eye.
- Groups are built around the best file, so every member really matches it.
- Changing Min match rebuilds the groups at once, with no rescan.
- Thumbnails that scrub on hover, and playback in the app for common formats.
- Cancel stops a scan within about 0.2 s.
- Delete refuses a file that cannot go to the Recycle Bin, instead of
  deleting it.
- A command line tool, `dvf-cli`, for scripted scans.

---

## Download and requirements

No prebuilt release is published yet: [build](#build-from-source)
`DuplicateVideoFinderV2.exe` (about 14 MB) yourself. Put it anywhere and
double-click it.

The app needs two things that it does not bring with it:

- **The WebView2 Runtime.** It is part of Windows 11. Windows 10 may need it
  installed.
- **`ffmpeg.exe` and `ffprobe.exe`** (tested with 8.0.1). The app looks for
  them in this order:
  1. the folder set in Settings;
  2. the folder of the exe;
  3. PATH.

  Without them the app still starts and shows how to fix the problem, but it
  refuses to scan. One way to install them: `winget install Gyan.FFmpeg`.

---

## How to use it

1. **Add folders.** Drop folders or files on the window, or click
   **Add folders**. A dropped file adds its folder. Duplicates are found
   inside each folder and across all of them. The folder list is not saved
   between launches, so every session starts empty.
2. **Set the options** in the sidebar:
   - **Include subfolders** scans the folders recursively.
   - **Use cache** skips files that did not change since the last scan. The
     sidebar shows the cache size, and **Clear** empties it.
   - **Find cut copies (slower)** adds the cut-copy search (see below). It is
     off by default.
   - **Min match** is how similar two videos must be, from 60 to 100. The
     default is 90.
3. **Scan.** The progress shows the phase, the speed and the time left.
   Cancel stops the scan at once. When some files could not be read, a link
   "N unreadable files" opens the list.
4. **Review the groups.** Each group is a card in a contact sheet that wraps
   onto more rows; it never scrolls sideways. Sort the groups by most space,
   most files, best match or path, and filter them by path. Move the pointer
   over a thumbnail to scrub through the sampled frames. Click to play the
   file in the app when WebView2 can play it (mp4, m4v, mov and webm with
   H.264, VP8, VP9 or AV1). Right-click for **Open**, **Show in Explorer**
   and **Copy path**.
5. **Select the files to delete.** Choose a rule in
   **Delete files with <criterion>** and click **Apply**. Each group always
   keeps one file. You can also tick files yourself, or use **Select all**
   and **Clear**.
6. **Delete.** The ticked files go to the Recycle Bin.
7. **Undo** restores the last delete.

### Cut copies

Turn on **Find cut copies (slower)** to find a copy that has its start, its
end, or both cut off, for example a copy without the intro or an unfinished
download. The app compares the soundtracks first and then checks the picture
at 8 points. The badge shows how much of the longer video the copy covers
and where it starts, for example "covers 9:41 of 10:02, starts at +0:18".

### Delete and Undo

- Files go only to the Recycle Bin. The app never deletes a file
  permanently.
- Delete refuses a file in these cases, and says why:
  - the file changed since the scan;
  - the file is missing;
  - the volume has no Recycle Bin (a network share, a `subst` drive, some
    USB sticks).
- When every file of a group is ticked, the app warns you first.
- **Undo** restores the last delete. It stays available until the next
  scan. A file that cannot be restored is reported.

---

## How it decides two videos are copies

- **Byte-identical files** are found first with a BLAKE3 hash. They show as
  an exact copy at 100 %.
- **The visual fingerprint.** The app takes 16 frames at fixed positions
  along each video. Each frame gets two 64-bit hashes: a dHash and a pHash.
  Black bars are cropped first, so a letterboxed copy matches its original.
  Flat (single-colour) frames are left out.
- **The score.** For two videos, the app compares the frames at the same
  positions. It drops the worst eighth of the positions, so a few bad frames
  do not spoil a match. The score is
  `100 x (1 - max(mean dHash distance, mean pHash distance) / 64)`. Both
  hashes must agree, because the worse of the two counts.
- **Why Min match starts at 60.** Two unrelated videos score about 50. A
  visual score of 100 is shown as "Similar 100%", so it is never confused
  with a byte-identical copy.
- **Cut copies** use an audio fingerprint (Chromaprint-style, 11,025 Hz mono,
  over the first 30 minutes of audio). A copy needs about 17.7 s of audio to
  be found. A visual check at 8 points then confirms the match.
- **Groups** are a "star" around the best file. Every member matches that
  file at or above Min match. (v1 chained members through each other.)
- The app handles other containers (remux), resized copies, lower bit
  rates, and a rotation flag that matches a physically rotated copy.

---

## Command line

`dvf-cli` scans from a console. It never deletes anything. Build it with
`cargo build --release -p dvf-cli`.

```
dvf-cli scan [--threshold N] [--no-cache] [--cache-dir DIR] [--json FILE] [--sort KEY]
             [--no-recursive] [--ffmpeg-dir DIR] [--cut] <folders...>
  --threshold N      the minimum match, 60..100 (default 90)
  --no-cache         neither read nor write the cache
  --cache-dir DIR    the cache folder (default %TEMP%\dvf-cli-cache)
  --json FILE        write the groups and the errors as JSON
  --sort KEY         space | files | match | path (default space)
  --no-recursive     only the files directly in each folder
  --ffmpeg-dir DIR   the folder of ffmpeg.exe and ffprobe.exe (default: search)
  --cut              find cut copies (audio fingerprints and a visual check)
dvf-cli fingerprint [--ffmpeg-dir DIR] <file>
```

---

## Build from source

You need:

- Rust stable with the MSVC toolchain (built with Rust 1.100, edition 2024);
- the Visual Studio C++ build tools.

No Node and no npm are needed.

Double-click `build.bat`, or run it from a console. It runs
`cargo build --release -p dvf-app` and copies the result to:

```
dist\DuplicateVideoFinderV2.exe
```

To run the tests: `cargo test --workspace`. The tests need `ffmpeg.exe` and
`ffprobe.exe`, because the integration tests make their own test clips.

---

## Data and privacy

The app keeps its data in `%LOCALAPPDATA%\DuplicateVideoFinderV2`:

| File | What it holds |
|---|---|
| `settings.json` | the options and the theme |
| `cache.sqlite` | the fingerprints, so a rescan is fast |
| `thumbs\` | JPEG thumbnail sprites, pruned to 500 MB (oldest first) |
| `window-state.json` | the window size and position |

- The folder list is not saved.
- The environment variable `DVF_DATA_DIR` replaces the data folder.
- The app does not use the network. It loads no remote resources, and it
  uploads nothing. Your videos are only read on your PC.

---

## Bugs fixed from v1

- **B1:** a failed frame sample shifted every later hash, so one bad frame
  broke a match.
- **B2:** the duration came from frame count / fps, which is wrong for
  variable-frame-rate files.
- **B3:** flat (single-colour) frames matched between unrelated videos.
- **B4:** groups chained members, so a group could show members below Min
  match.
- **B5:** Send2Trash with `FOF_NOCONFIRMATION` deleted files permanently on a
  volume without a Recycle Bin (proven with a probe). v2 refuses such files.
- **B6:** Cancel waited for the running threads.
- **B7:** the v1 README said 100 % means byte-identical; it did not. In v2, a
  100 % from BLAKE3 is byte-identical and is labelled so, and a visual 100 %
  is labelled "Similar 100%".

---

## Limitations

1. FFmpeg is not bundled. `ffmpeg.exe` and `ffprobe.exe` must be on PATH,
   beside the exe, or in the folder set in Settings.
2. Cut copies: only the first 30 minutes of audio are compared.
3. Cut copies are missed when a file has no audio, silent audio, a replaced
   soundtrack, or a speed or pitch change.
4. The shortest cut copy that can be found has about 17.7 s of audio.
5. A clip taken from the middle of a long video, and two copies trimmed at
   opposite ends, are not found.
6. A pair with the same audio but a different picture gives a cut match of
   about 53. The Min match minimum of 60 filters it out.
7. Unrelated videos score about 50; that is why Min match starts at 60.
   Static scenes (slides, a still camera) can still group together at high
   settings.
8. These copies are not matched: crops other than black bars, mirrored
   copies, overlays or watermarks, colour grading, and a copy whose displayed
   rotation differs from the original's.
9. Dark footage can give too few informative frames. A score needs at least
   4 non-flat positions in common.
10. AVI copies may be 2 frames late in the samples. The distance stays small,
    and the copy is still found.
11. Delete is refused on network shares, `subst` drives, CD/DVD and other
    volumes without a Recycle Bin. Each file takes about 30 ms to recycle.
12. Undo restores only the last delete. When another file appears at a
    file's path at the same moment, the restore does not overwrite it; Undo
    reports it.
13. Playback in the app is limited to what WebView2 plays (mp4, m4v, mov and
    webm with H.264, VP8, VP9 or AV1). HEVC, MKV and AVI open in the default
    player.
14. The memory model was measured on one 16-core PC with H.264 and HEVC
    files. AV1 or VP9 at 4K may use more memory.
15. A single 4K file fingerprints about 20 % slower than an unbounded
    extraction. In exchange, it uses about 1.15 GB instead of up to 9 GB.
16. While the decode budget is full, a 4K file can wait behind smaller files.
    It runs later, not never.
17. A "file too large for the Recycle Bin" case could not be tested on the
    build PC. The code refuses such a file; it does not delete it.
18. The UI was not measured at real scroll frame rates with thousands of
    groups.

## License

[MIT](LICENSE)
