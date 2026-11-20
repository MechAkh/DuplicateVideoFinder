# Probes: Recycle Bin delete and restore (dvf-shell, T4)

Date: 2026-11-20. Windows 11 Home 10.0.26300, Rust 1.100, `windows` 0.62.2,
`trash` 5.4.0 (probe only). All files were temp files in a new folder under
`%TEMP%`. The `subst` drive (`Y:`, free before the probe) pointed at a temp
folder and was removed afterwards. No system setting was changed, and the
Recycle Bin was not emptied. No dialog appeared in any run (all runs went
through `window_guard.py`, exit 0).

## 1. IFileOperation on C:

Flags: `FOF_ALLOWUNDO | FOFX_RECYCLEONDELETE | FOF_SILENT | FOF_NOERRORUI |
FOF_NOCONFIRMATION` = `0x80454`. These are enough for no UI. `FOFX_EARLYFAILURE`
is not needed (one file per operation, see 2).

| File | `PreDeleteItem` dwFlags | `PostDeleteItem` hr | Result |
|---|---|---|---|
| `c1.bin` | `0x282` | `0x00270008` (success) | in the Recycle Bin |
| `ünï cödé 日本 'x,%#[]&.mp4` | `0x282` | `0x00270008` | in the Recycle Bin |
| a 341-character path | `0x282` | `0x00270008` | in the Recycle Bin |

- `0x282` = `TSF_DELETE_RECYCLE_IF_POSSIBLE` (0x80) | `TSF_COPY_LOCALIZED_NAME`
  (0x200) | `TSF_OVERWRITE_EXIST` (0x2).
- The plain long path worked with `SHCreateItemFromParsingName`; the shell
  used the 8.3 short names internally. The Bin stores it as `\\?\C:\…`.
- `PostDeleteItem`'s `psiNewlyCreated` is the file in the Bin. Its
  `SIGDN_DESKTOPABSOLUTEPARSING` name (`C:\$Recycle.Bin\<SID>\$R8SOWIK.bin`) is
  exactly the id that the Recycle Bin folder enumeration (and
  `trash::os_limited::list`) gives for the item. This is the identity that
  dvf-shell stores.
- One file per operation took about 30 ms (10 files: 292 ms).

## 2. IFileOperation on a subst drive (no Recycle Bin)

- `GetDriveTypeW("Y:\")` = 3 (`DRIVE_FIXED`, the same as C:), so the drive
  type does not tell. `QueryDosDeviceW("Y:")` = `\??\C:\…\substroot`: the `\??\`
  prefix marks a subst drive. `SHQueryRecycleBinW("Y:\")` fails with
  `0x80070003`.
- `PreDeleteItem` dwFlags = `0x202`: **no `TSF_DELETE_RECYCLE_IF_POSSIBLE`.**
- Without a cancel, the sink saw `0x202`, `PostDeleteItem` hr was success, and
  the file was **deleted permanently** with no prompt (not in the Bin).
- With the sink returning `HRESULT_FROM_WIN32(ERROR_CANCELLED)` from
  `PreDeleteItem`: the file stayed in place with its bytes;
  `PostDeleteItem` got `0x800704C7`; `PerformOperations` returned
  `0x800704C7`.
- **The cancel aborts the whole operation.** In one operation of
  `[C:\c2, Y:\s1, C:\c3]`, nothing was deleted.
- **One such item takes the recycle flag from the others.** In that mixed
  operation, `C:\c2` (a normal C: file) also got `0x202`.
- Consequence for the code: each file gets its own `IFileOperation`.

## 3. B5: the v1 flags — PROVEN

`SHFileOperationW(FO_DELETE, FOF_ALLOWUNDO | FOF_NOCONFIRMATION | FOF_SILENT)`
on a temp file on the subst drive returned 0, `fAnyOperationsAborted` = false,
and the file was gone and **not** in the Recycle Bin: it was deleted
permanently, with no prompt. This is the v1 (Send2Trash) behaviour of bug B5.

`trash::delete` (5.4.0) uses `FOF_NO_UI | FOF_ALLOWUNDO | FOF_WANTNUKEWARNING`
with no flag check. On the subst drive it recycled the file only because it
canonicalises the path to `C:\…` first. Nothing in it prevents a permanent
delete (`FOF_NO_UI` includes `FOF_NOCONFIRMATION`), so dvf-shell does not use
it for deleting.

## 4. Restore

- Method used: enumerate the Recycle Bin folder
  (`SHGetKnownFolderItem(FOLDERID_RecycleBinFolder)`, `BHID_EnumItems`), find
  the item whose `SIGDN_DESKTOPABSOLUTEPARSING` name equals the stored id, and
  `IFileOperation::MoveItem` it to the original folder under the original
  name, flags `FOF_NO_UI`. Works for the plain, the Unicode/awkward and the
  long-path files; the bytes were the same.
- Match: the id that the delete returned (above), checked against the Bin
  item's `PKEY_FileName`, `PKEY_Size` and deletion date
  (`PSGUID_DISPLACED`, pid 3). Not by name and time alone, so another item
  with the same name is never restored.
- Collision: `PreMoveItem` dwFlags = `0x232` (includes `TSF_OVERWRITE_EXIST`),
  and `FOF_NO_UI` includes `FOF_NOCONFIRMATION`, so the shell would overwrite.
  The sink checks the destination in `PreMoveItem` and returns
  `ERROR_CANCELLED`: the new file kept its bytes, and the item stayed in the
  Bin. The code also checks before the operation.
- `trash::os_limited::list` lists the same ids; `trash::os_limited::restore_all`
  does the same `MoveItem` (after a collision pre-check). Not needed.
- Re-parsing the id as a file system path (`SHCreateItemFromParsingName` on
  `C:\$Recycle.Bin\…\$R…`) and moving it also restores the file, but has no Bin
  properties to check, so dvf-shell uses the enumerated item.
- After every restore (both methods, and also Explorer's own "undelete" verb)
  the `$I…` metadata file stays in `C:\$Recycle.Bin\<SID>\`. The Bin does not
  list it. The user's Bin already held many such orphans from earlier
  restores, so this is normal Windows behaviour; they go when the Bin is
  emptied. dvf-shell does not touch them.

## 5. A file too big for the Recycle Bin

This repo did not re-run this probe. The finding comes from the image
finder's probe (`..\DuplicateImageFinderV2`, `probe\shell_recycle.rs`,
case 7): a file larger than the bin's maximum size gets
`TSF_DELETE_RECYCLE_IF_POSSIBLE` in `PreDeleteItem`, so it passes the flag
test, and is then deleted permanently, with no prompt.

So dvf-shell checks each file before anything is queued
(`crates\dvf-shell\src\binlimit.rs`). It reads the volume's bin settings
under `HKCU\Software\Microsoft\Windows\CurrentVersion\Explorer\BitBucket\Volume\{GUID}`
(read only). The `PreDeleteItem` flag test stays as well; both are needed.

| Case | Refusal text |
|---|---|
| `NukeOnDelete = 1` (the bin is turned off): every file | "the Recycle Bin is turned off for this drive" |
| The file is 90 % or more of `MaxCapacity` | "too big for the Recycle Bin (<size> MB, the bin holds <max> MB)" |
| The bin size cannot be read (a UNC path, no key, no value): the limit is 1 GiB | "too big for the Recycle Bin (<size> MB; the bin size cannot be read, so the limit is 1024 MB)" |

- The check was not tested with a real too-big file on this PC.
- Unit tests in `binlimit.rs` pin the decision: `ninety_percent_edge`,
  `refuses_at_exactly_90_percent`, `no_config_means_one_gib`,
  `missing_volume_key_uses_1_gib_fallback`,
  `nuke_on_delete_refuses_everything`,
  `unc_paths_use_the_fallback_without_a_lookup` and
  `a_local_path_uses_its_volume_config`.
- In `recycle.rs`, `bin_precheck_refuses_before_the_shell` checks that a
  refused file never reaches the shell.
