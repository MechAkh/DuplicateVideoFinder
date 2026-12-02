# Duplicate Video Finder

Find duplicate and near-duplicate videos across any number of folders, review
them side by side, and send the extra copies to the Recycle Bin.

Windows 10/11 x64 · version 2.1.0 · MIT licence

## What it does

- Finds re-encoded, resized, letterboxed, re-compressed and re-containered
  copies of the same footage, and byte-identical copies.
- Optionally finds **cut copies**: a copy with the start, the end, or both
  cut off, for example a copy without the intro or an unfinished download.
- Shows each group as a card in a contact sheet. Thumbnails scrub through the
  sampled frames on hover, and common formats play inside the app.
- **Best follows the Keep rule**: the file that the rule keeps comes first in
  each group, and the other files show their match against it.
- **Auto-select** ticks every file except the one that each group keeps.
  **Select exact copies** ticks only byte-identical copies.
- **Delete** sends the ticked files to the Recycle Bin, and **Undo** brings
  each batch back, newest first.
- **Delete permanently…** (Shift+Delete) removes files from the disk, behind
  a confirm dialog, with no undo.
- Changing **Min match** rebuilds the groups at once, with no rescan. Cancel
  stops a scan within about 0.2 s.

## Download and run

Download `DuplicateVideoFinder.exe` (about 14 MB) from the
[latest release](https://github.com/MechAkh/DuplicateVideoFinder/releases/latest),
or [build](#build-from-source) it yourself. It is one file with no
installer: put it anywhere and double-click it. The exe is unsigned, so
SmartScreen may warn about an unknown publisher.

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

## How to use it

1. **Add folders.** Drop folders or files on the window, or click
   **Add folders**. Duplicates are found inside each folder and across all of
   them. The folder list is not saved between launches.
2. **Set the options** in the sidebar: **Include subfolders**, **Use cache**,
   **Find cut copies (slower)** (off by default) and **Min match** (60 to
   100, default 90).
3. **Scan.** The progress shows the phase, the speed and the time left. Files
   that could not be read are listed behind a link in the results summary.
4. **Review the groups.** Sort them by **Most space**, **Most files**,
   **Lowest match** or **Path**, and filter them by path. Right-click a tile
   for **Open**, **Show in Explorer**, **Copy path**, **Keep this one** and
   **Tick**/**Untick**.
5. **Pick a Keep rule** in **Keep: <rule>**, for example Largest file (the
   default), Highest resolution, Longest, Newest or Prefer a folder…, and
   click **Auto-select**. Each group header also has **Keep best only** and
   **Clear**. You can tick files yourself too.
6. **Delete.** The ticked files go to the Recycle Bin. When every file of a
   group is ticked, the app warns you first.
7. **Undo** restores the most recent delete, then the one before it, until
   the next scan.

Keys: arrow keys move between tiles, Space ticks, Enter plays, Ctrl+F jumps
to the path filter, Ctrl+Z undoes, Delete recycles and Shift+Delete deletes
permanently (both after a confirm).

## Safety

- **Delete uses the Recycle Bin only.** It never deletes a file permanently
  by itself.
- **Files that Windows would delete permanently are refused**, with the
  reason: a volume with no Recycle Bin (a network share, a `subst` drive,
  some USB sticks), a drive whose Recycle Bin is turned off, and a file too
  big for the bin (90 % or more of the bin's maximum size; 1 GiB when the
  bin's size cannot be read).
- A file that changed since the scan, or that is missing, is refused too.
- **Undo restores the exact item** that went to the Recycle Bin, never
  another file with the same path, and it never overwrites a file that
  appeared at that path.
- **Delete permanently…** is a separate command. A confirm dialog comes
  first, with the focus on Cancel. Undo cannot restore these files. A
  read-only or locked file is left in place and reported.
- The app does not use the network. It loads no remote resources and uploads
  nothing. Online-only cloud files (OneDrive and similar) are skipped and
  counted, never downloaded. The folders `$Recycle.Bin` and
  `System Volume Information` are not scanned.

## How matching works

Byte-identical files are found first with a BLAKE3 hash and show as an exact
copy at 100 %. For the rest, the app takes 16 frames along each video, crops
black bars, leaves out flat frames, and gives each frame a dHash and a pHash.
Two videos are compared frame by frame; the worst eighth of the positions is
dropped, and the worse of the two hashes sets the score. A visual 100 % is
labelled "Similar 100%", so it is never confused with a byte-identical copy.
Groups are a star around the best file: every member matches that file at or
above Min match. Cut copies are found by the soundtrack first and then
checked by eye at 8 points.

Copies with crops other than black bars, mirrored copies, overlays or
watermarks, and colour grading are not matched. A cut copy needs audio and
about 17.7 s of it, and only the first 30 minutes of audio are compared.

The measurements behind these choices are in [docs/probes.md](docs/probes.md)
(frame extraction), [docs/probes-cut.md](docs/probes-cut.md) (cut copies) and
[docs/probes-shell.md](docs/probes-shell.md) (Recycle Bin delete and restore).

## Settings and data

The app keeps its data in `%LOCALAPPDATA%\DuplicateVideoFinder`:

| File | What it holds |
|---|---|
| `settings.json` | the options and the theme |
| `cache.sqlite` | the fingerprints, so a rescan is fast |
| `thumbs\` | JPEG thumbnail sprites, pruned to 500 MB (oldest first) |
| `window-state.json` | the window size and position |
| `crash.log` | the text of a crash, if the app crashes; it stops growing at 1 MiB |

The cache is safe to delete: **Clear** in the sidebar empties it, and a
broken cache is renamed and replaced by a new, empty one. Without the cache
the next scan only takes longer. The environment variable `DVF_DATA_DIR`
replaces the data folder.

Only one copy of the app runs. A second start brings the open window to the
front.

## Build from source

You need:

- Rust stable with the MSVC toolchain (built with Rust 1.100, edition 2024);
- the Visual Studio C++ build tools.

No Node and no npm are needed.

Double-click `build.bat`, or run it from a console. It runs
`cargo build --release -p dvf-app` and copies the result to:

```
dist\DuplicateVideoFinder.exe
```

To run the tests: `cargo test --workspace`. The tests need `ffmpeg.exe` and
`ffprobe.exe`, because the integration tests make their own test clips.

A command line tool, `dvf-cli`, scans from a console and never deletes
anything. Build it with `cargo build --release -p dvf-cli`, then run
`dvf-cli scan <folders...>` (`--threshold N`, `--cut`, `--json FILE` and more)
or `dvf-cli fingerprint <file>`.

## Project layout

| Path | What it holds |
|---|---|
| `app\` | The Tauri 2 shell: commands, the `thumb://` and `media://` protocols, the undo stack |
| `ui\` | The plain HTML/CSS/JS UI that runs in WebView2 (no framework) |
| `crates\dvf-model` | Shared types |
| `crates\dvf-media` | ffmpeg and ffprobe, frame extraction, the visual fingerprint |
| `crates\dvf-logic` | Similarity, grouping, auto-select, settings |
| `crates\dvf-cut` | Cut copies: audio fingerprint and alignment |
| `crates\dvf-core` | The scan pipeline and the SQLite cache |
| `crates\dvf-shell` | Recycle Bin delete and restore, Show in Explorer |
| `crates\dvf-cli` | The command line tool |
| `tools\icongen` | Renders the app icon |
| `docs\` | The UI contract ([docs/api.md](docs/api.md)) and the probe reports |

## Sibling app

[Duplicate Image Finder](https://github.com/MechAkh/DuplicateImageFinder)
does the same for photos and images. The two apps share one UI; the image
finder uses a teal accent, this one indigo.

History: an earlier version of this app was written in Python.

## Licence

[MIT](LICENSE)
