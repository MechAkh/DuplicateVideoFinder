# UI ↔ backend contract (Tauri 2)

This file is the single source of truth for `ui\` (built by the ui-designer)
and for `app\` (the Tauri shell, built by the coder). Change it only through
the main agent.

## Conventions

- The UI calls a command with `window.__TAURI__.core.invoke(name, args)`.
  The UI listens for an event with `window.__TAURI__.event.listen(name, cb)`.
  `withGlobalTauri` is true.
- JSON field names are camelCase. The Rust side uses
  `#[serde(rename_all = "camelCase")]`.
- Ids:
  - `videoId` is a `u32`, stable for one scan session.
  - `groupId` is a `u32` and is valid only for the `Results` value that holds
    it.
- Times:
  - `mtime` is in Unix seconds (f64).
  - Durations and offsets are in seconds (f64).
- Sizes are in bytes (u64, sent as a JSON number).
- A command error rejects the promise with a string. The UI shows it in a
  toast or a dialog.
- When `window.__TAURI__` is absent, the UI uses `ui/js/mock.js`, a mock
  backend with the same command names, the same shapes and fake data. The
  mock must cover these cases:
  - 0 groups;
  - 3 groups (exact, similar and cut);
  - 5,000 groups, for virtualisation;
  - a running scan with progress;
  - ffmpeg missing.

## Types

```ts
type Theme = "dark" | "light" | "system";
type KeepRule =
  | "largest_file" | "smallest_file" | "highest_resolution" | "lowest_resolution"
  | "longest" | "shortest" | "newest" | "oldest"
  | "highest_bitrate" | "lowest_bitrate" | "prefer_folder";
// The UI reads "Keep: <label>" with an Auto-select button. The labels, in
// this order: "Largest file", "Smallest file", "Highest resolution",
// "Lowest resolution", "Longest", "Shortest", "Newest", "Oldest",
// "Highest bit rate", "Lowest bit rate", "Prefer a folder…".
// Each group keeps exactly one member: "Best", which is also the group's
// reference (members[0]); see "Keep rule and Best". A tie goes to the lowest
// index in the star order (the star centre first, then similarity descending).
// "prefer_folder" keeps the first member (star order) inside the chosen
// folder (case-insensitive prefix on a path-separator boundary), else the
// star centre.

interface Settings {
  threshold: number;        // integer 60..100, default 90
  recursive: boolean;       // default true
  useCache: boolean;        // default true
  findCutCopies: boolean;   // default false
  keepRule: KeepRule;       // default "largest_file". "prefer_folder" is never stored:
                            // saving it keeps the previously stored rule.
                            // An old settings file's "autoselect" value is mapped:
                            // smaller_size→largest_file, larger_size→smallest_file,
                            // lower_resolution→highest_resolution, higher_resolution→lowest_resolution,
                            // shorter_duration→longest, longer_duration→shortest,
                            // older_date→newest, newer_date→oldest,
                            // lower_bitrate→highest_bitrate, higher_bitrate→lowest_bitrate.
  tileSize: number;         // integer 200..480, step 10, default 340: the largest tile width (CSS px)
  theme: Theme;             // default "dark"
  ffmpegDir: string;        // "" = auto (exe folder, then PATH)
  sort: "space" | "files" | "match" | "path";   // default "space"
}

interface FfmpegStatus {
  found: boolean;
  ffmpegPath: string | null;
  ffprobePath: string | null;
  version: string | null;   // e.g. "8.0.1-essentials_build-www.gyan.dev"
  error: string | null;     // why it is not usable, when found is false
}

interface AppState {
  appVersion: string;       // "2.1.0"
  ffmpeg: FfmpegStatus;
  settings: Settings;
  cache: CacheStats;
  scanning: boolean;
  hasResults: boolean;
}

interface CacheStats { rows: number; bytes: number; }

type Phase = "discovering" | "hashing" | "fingerprinting" | "audio" | "comparing";

interface Progress {                 // event "scan://progress", at most 10 per second
  phase: Phase;
  done: number; total: number;       // units of the current phase (files, or pairs in "comparing")
  bytesDone: number;                 // bytes read in "hashing" and "fingerprinting"
  current: string | null;            // the path being worked on
  filesPerSec: number; mbPerSec: number;
  etaSecs: number | null;            // null when it is not yet known
  errors: number;                    // the running count of unreadable files
  skipped: number;                   // online-only (cloud placeholder) files skipped so far
}

interface ScanFinished {             // event "scan://finished"
  status: "done" | "cancelled" | "failed";
  message: string | null;            // set when status is "failed"
  summary: Summary | null;           // null unless status is "done"
}

interface Summary {
  videos: number;        // videos fingerprinted, plus cache hits
  groups: number;
  duplicates: number;    // members that are not the reference, over all groups
  reclaimableBytes: number;
  errors: number;
  skippedSameFile: number;
  skippedOnline: number; // online-only (cloud placeholder) files, never read
  cacheHits: number;
  elapsedSecs: number;
}

type Relation = "reference" | "exact" | "similar" | "cut";

interface CutInfo {
  offsetSecs: number;   // time in the longer file = time in the shorter file + offsetSecs
  overlapSecs: number;  // the length of the matched span
  coverage: number;     // 0..1: the matched span divided by the overlap that could be checked
                        // (audio is checked only over the first 30 min of each file)
}
// The badge is "Cut copy". Its detail line is "covers <overlapSecs> of <longer duration>,
// starts at +<offsetSecs>", for example "covers 9:41 of 10:02, starts at +0:18".
// <longer duration> is the duration of the longer file of the pair (the member or Best):
// Best can be the shorter file.
// Times are m:ss, or h:mm:ss from one hour; a negative offset shows as "−m:ss".

interface Member {
  id: number;                 // videoId
  path: string; name: string; folder: string;
  size: number; mtime: number;
  width: number; height: number;   // display size, with the rotation applied
  duration: number;
  videoCodec: string; audioCodec: string | null;
  fps: number; bitRate: number;    // bits/s, 0 = unknown
  container: string;               // the extension in lower case, e.g. "mkv"
  relation: Relation;              // in relation to the group's reference (Best)
  similarity: number;              // 0..100, 1 decimal; 100 for "reference" and "exact"
  cut: CutInfo | null;             // set only when relation is "cut"
  bestResolution: boolean;         // true for the most pixels in the group (ties: all)
  bestBitRate: boolean;
  thumbUrl: string;                // sprite URL, see "Thumbnails"
  thumbFrames: number;             // frames in the sprite (16)
  mediaUrl: string;                // a URL for <video>, see "Media"
  playable: boolean;               // a hint only: the container and codec are ones WebView2 usually plays
  readable: boolean;               // false: ffprobe cannot read it; it is in the group only as a
                                   // byte-identical copy. Then duration, width, height, fps and bitRate
                                   // are 0, the codecs are "", playable is false and thumbUrl gives 404.
}

interface Group {
  id: number;
  referenceId: number;        // members[0] is always the reference: Best, the copy the Keep rule keeps
  reclaimableBytes: number;   // the total size minus the size of Best (members[0])
  members: Member[];
}

interface Results {
  threshold: number;
  groups: Group[];            // sorted by Settings.sort, server side
  totalReclaimableBytes: number;
  undoAvailable: boolean;     // undoDepth > 0
  undoDepth: number;          // recycle batches that Undo can restore, most recent first
  undoCount: number;          // the files in the batch the next Undo restores (0 when none)
  errorCount: number;
}

interface ScanError {
  path: string;
  kind: "unreadable" | "no_video" | "no_duration" | "too_few_frames" | "timeout" | "io" | "other";
  message: string;
}
```

## Commands

| Command | Args | Returns | Notes |
|---|---|---|---|
| `get_app_state` | — | `AppState` | Called at startup. |
| `save_settings` | `{ settings: Settings }` | `Settings` | The backend validates the values and returns the normalised settings. It also applies `theme` to the native window (the title bar). |
| `pick_folders` | — | `string[]` | A native folder dialog with multi-select. Cancel returns `[]`. |
| `pick_folder` | — | `string \| null` | A native dialog for one folder (for "Prefer a folder…"). Cancel returns `null`. |
| `normalize_dropped` | `{ paths: string[] }` | `string[]` | A dropped file maps to its folder. Only folders that exist are returned, with duplicates removed. |
| `start_scan` | `{ folders: string[], recursive: boolean, useCache: boolean, findCutCopies: boolean, threshold: number }` | `null` | Returns at once. The scan reports through the events. It rejects when a scan is already running or ffmpeg is missing. |
| `cancel_scan` | — | `null` | `scan://finished` then comes with `status: "cancelled"`. |
| `get_results` | `{ threshold: number, sort: string, rule: KeepRule, folder: string \| null }` | `Results` | A regroup from the stored fingerprints, with no decoding: fast (≤ 200 ms for 1,000 videos). Best of each group is the copy that `rule` keeps (see "Keep rule and Best"). The shell remembers `threshold`, `sort`, `rule` and `folder` for the `Results` that `recycle`, `undo_recycle` and `delete_permanently` return. |
| `autoselect` | `{ rule: KeepRule, folder: string \| null, threshold: number }` | `number[]` | The videoIds to tick: every member except Best (members[0]) of each group under that rule. `folder` is used by `prefer_folder` only (the UI gets it from `pick_folder` first). It does not change the remembered rule. |
| `select_exact` | `{ rule: KeepRule, folder: string \| null, threshold: number }` | `number[]` | The videoIds of the byte-identical copies only: in each group under that rule, every set of byte-identical members keeps one file (Best when it is in the set, else the keeper of the set by the rule) and the rest are returned. A file with no byte-identical partner in its group is never returned. `[]` when there are none. |
| `recycle` | `{ ids: number[] }` | `{ recycled: number, freedBytes: number, refused: {path: string, reason: string}[], results: Results }` | Files go only to the Recycle Bin, never a permanent delete by itself. A file that cannot be recycled is refused, never deleted: also a file the shell would delete permanently because it is too big for the volume's Recycle Bin or the bin is turned off (`NukeOnDelete`). The recycled files leave the results, and a group with fewer than 2 members is dropped. A recycle that moves at least one file pushes one undo batch. |
| `delete_permanently` | `{ ids: number[] }` | `{ deleted: number, freedBytes: number, refused: {path: string, reason: string}[], failed: {path: string, reason: string}[], results: Results }` | Deletes the files from the disk (`std::fs::remove_file`), without the Recycle Bin. No undo batch; the undo stack does not change. The same guards as `recycle`: rejects while a scan runs, only ids of the current results, and a file whose size or modified time changed since the scan is refused ("changed since the scan"). A file that the OS does not delete (locked, read-only: "Access is denied", no attribute is cleared) goes to `failed` with the OS message. The deleted files leave the results and are no longer served by `thumb://` and `media://`. |
| `undo_recycle` | — | `{ restored: number, failed: {path: string, reason: string}[], results: Results }` | Restores the most recent batch and pops it; call again for the batch before. Rejects when `undoDepth` is 0. The stack lasts until the next scan. Never restores a permanently deleted file. |
| `open_file` | `{ id: number }` | `null` | Opens the file in the default player. |
| `reveal_file` | `{ id: number }` | `null` | Opens Explorer with the file selected. |
| `copy_text` | `{ text: string }` | `null` | Copies the text to the clipboard. |
| `clear_cache` | — | `CacheStats` | |
| `get_errors` | — | `ScanError[]` | The unreadable files of the last scan. |

The UI does these checks before it calls `recycle`:
- **Confirmation:** "Move N files (X GB) to the Recycle Bin?"
- **Whole-group warning:** when every member of a group is ticked, the UI
  warns first and names the groups.
- When a recycle has refusals because a file would not go to the Recycle Bin,
  the message adds " Use Delete permanently for these files."

The UI does these checks before it calls `delete_permanently` (the button
"Delete permanently…", Shift+Delete, or the tile menu item; a ticked tile acts
on every ticked file, another tile on itself):
- **Whole-group warning**, as for `recycle`.
- **Danger confirmation**, with the focus on Cancel: "Delete permanently?" /
  "N files (SIZE) will be deleted from the disk. They do not go to the Recycle
  Bin and Undo cannot restore them." / "Cancel", "Delete permanently".
- It stops the inline playback first, as before `recycle`.

## Keep rule and Best

- The membership of a group does not depend on the Keep rule: the star groups
  are built around the best-quality file (longest, most pixels, highest bit
  rate, largest, path), so every member is at or above Min match against that
  centre.
- Best (`members[0]`, `referenceId`, relation `"reference"`) is the member that
  the rule keeps. When that is the centre, nothing changes.
- Otherwise every other member is measured against Best again: the best stored
  edge of the pair (exact, then similar, then cut, then the higher
  similarity), whatever its similarity (the session keeps every edge from 50 %
  and every exact edge); with no edge, the visual similarity of the two frame
  fingerprints (relation `"similar"`, also when it is below Min match); when
  neither is known (no fingerprint: an unreadable file), the values against
  the centre stay.
- Member order: Best, then similarity descending, then path.
- A change of the Keep select fetches `get_results` again under the new rule;
  the ticks do not change.

## Events

- `scan://progress`: payload `Progress`.
- `scan://finished`: payload `ScanFinished`. After `done`, the UI calls
  `get_results`.

## Thumbnails

- `thumbUrl` (for example `http://thumb.localhost/<videoId>` on Windows) gives
  one JPEG sprite. It holds `thumbFrames` frames of equal size side by side, in
  one row, at the sample positions in timeline order. Each frame is ≤ 320×180,
  in the aspect of the video.
- The UI shows frame i with
  `background-size: (thumbFrames*100)% 100%` and
  `background-position: (i/(thumbFrames-1))*100% 0`.
- The request waits while the sprite is made. A failure returns 404, and the
  UI then shows a "no preview" placeholder.
- **Poster frame:** use index `floor(thumbFrames/2)`. On hover, map the x
  position of the pointer to the frame index (scrub).
- The mock backend returns generated placeholder sprites (an SVG or canvas
  data URL).

## Media

- `mediaUrl` (for example `http://media.localhost/<videoId>`) streams the
  file bytes with HTTP Range support, for an inline `<video>`.
- Only ids in the current results are served. Any other id returns 403, and so
  does a recycled id until Undo puts it back.
- When `playable` is false, or `<video>` fires `error`, the tile shows "Open
  in player", which calls `open_file`.

## Window and drag and drop

- When folders or files are dropped on the window, the shell's drag-drop
  event gives the paths. Use
  `window.__TAURI__.webviewWindow.getCurrentWebviewWindow().onDragDropEvent(...)`,
  then `normalize_dropped`.
- The folder list is not saved between launches. The window size and position
  are saved by the shell.
