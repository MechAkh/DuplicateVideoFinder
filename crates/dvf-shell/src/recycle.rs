//! Recycle Bin delete and restore.
//!
//! The rule: a file goes to the Recycle Bin or it is refused. It is never
//! deleted permanently. The probe (`docs/probes-shell.md`) showed:
//!
//! - `IFileOperation` with `FOFX_RECYCLEONDELETE` deletes a file permanently,
//!   with no prompt, when its volume has no Recycle Bin (a `subst` drive). The
//!   only sign is that `PreDeleteItem` gets flags without
//!   `TSF_DELETE_RECYCLE_IF_POSSIBLE` (0x202 instead of 0x282). So the sink
//!   cancels such an item.
//! - A cancel from `PreDeleteItem` aborts the whole operation, and one item
//!   that cannot be recycled takes the recycle flag away from the other items
//!   of the same operation. So each file gets its own operation.
//! - The item that `PostDeleteItem` returns is the file in the Recycle Bin;
//!   its parsing name is the id that the Recycle Bin folder lists. Restore
//!   finds the item by that id.

use std::cell::RefCell;
use std::collections::HashMap;
use std::ffi::{OsStr, OsString};
use std::path::{Component, Path, PathBuf, Prefix};
use std::rc::Rc;
use std::time::{SystemTime, UNIX_EPOCH};

use windows::Win32::Foundation::{ERROR_CANCELLED, PROPERTYKEY};
use windows::Win32::Storage::EnhancedStorage::{PKEY_FileName, PKEY_Size};
use windows::Win32::Storage::FileSystem::{GetDriveTypeW, QueryDosDeviceW};
use windows::Win32::System::Com::{CLSCTX_ALL, CoCreateInstance, CoTaskMemFree};
use windows::Win32::UI::Shell::{
    BHID_EnumItems, FILEOPERATION_FLAGS, FOF_ALLOWUNDO, FOF_NO_UI, FOF_NOCONFIRMATION,
    FOF_NOERRORUI, FOF_SILENT, FOFX_RECYCLEONDELETE, FOLDERID_RecycleBinFolder, FileOperation,
    IEnumShellItems, IFileOperation, IFileOperationProgressSink, IFileOperationProgressSink_Impl,
    IShellItem, IShellItem2, KF_FLAG_DEFAULT, SHCreateItemFromParsingName, SHGetKnownFolderItem,
    SIGDN, SIGDN_DESKTOPABSOLUTEPARSING, TSF_DELETE_RECYCLE_IF_POSSIBLE,
};
use windows::core::{GUID, HRESULT, Interface, PCWSTR, PWSTR, Ref, implement};

use crate::binlimit::{BinConfig, SystemLookup, precheck};
use crate::{on_sta, shell_path, to_wide};

/// The reason for a file that the shell would delete permanently.
const REASON_PERMANENT: &str =
    "cannot be moved to the Recycle Bin (it would be deleted permanently)";

/// The delete flags: recycle, and no UI of any kind (no progress, no
/// confirmation, no error dialog). `FOF_NOCONFIRMATION` alone would let the
/// shell delete permanently; the sink's flag check is what prevents that.
const DELETE_FLAGS: FILEOPERATION_FLAGS = FILEOPERATION_FLAGS(
    FOF_ALLOWUNDO.0
        | FOFX_RECYCLEONDELETE.0
        | FOF_SILENT.0
        | FOF_NOERRORUI.0
        | FOF_NOCONFIRMATION.0,
);

// GetDriveTypeW results (WinBase.h).
const DRIVE_UNKNOWN: u32 = 0;
const DRIVE_NO_ROOT_DIR: u32 = 1;
const DRIVE_REMOTE: u32 = 4;
const DRIVE_CDROM: u32 = 5;

// The Recycle Bin item properties (PSGUID_DISPLACED, shlguid.h).
const PSGUID_DISPLACED: GUID = GUID::from_u128(0x9b17_4b33_40ff_11d2_a27e_00c0_4fc3_0871);
const SCID_DATE_DELETED: PROPERTYKEY = PROPERTYKEY {
    fmtid: PSGUID_DISPLACED,
    pid: 3,
};

/// A file this crate moved to the Recycle Bin.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecycledItem {
    pub original: PathBuf,
    pub size: u64,
    pub deleted_at_unix: i64,
    /// The parsing name of the item in the Recycle Bin
    /// (`C:\$Recycle.Bin\<SID>\$R…`), as `PostDeleteItem` returned it.
    bin_id: String,
}

impl RecycledItem {
    /// An item with no Recycle Bin entry, for the bookkeeping tests of the app. A restore
    /// of it fails (there is no bin item to find); it never touches a file.
    #[doc(hidden)]
    pub fn for_tests(original: PathBuf, size: u64) -> RecycledItem {
        RecycledItem {
            original,
            size,
            deleted_at_unix: 0,
            bin_id: String::new(),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RecycleReport {
    pub recycled: Vec<RecycledItem>,
    pub refused: Vec<(PathBuf, String)>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RestoreReport {
    pub restored: Vec<PathBuf>,
    pub failed: Vec<(PathBuf, String)>,
}

/// A pre-check: the path is an existing file, not on a network (UNC path or
/// mapped drive), and its volume has a Recycle Bin, where that can be told
/// (a `subst` drive and a CD/DVD drive have none). The sink in [`recycle`]
/// is the final guard for every other case.
pub fn recycle_allowed(path: &Path) -> Result<(), String> {
    allowed_size(path).map(|_| ())
}

/// [`recycle_allowed`], with the file's size now.
fn allowed_size(path: &Path) -> Result<u64, String> {
    // The location first: a metadata call on a UNC path would go to the network.
    check_location(path)?;
    match std::fs::metadata(path) {
        Ok(m) if m.is_file() => Ok(m.len()),
        Ok(_) => Err("not a file".to_string()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            Err("the file does not exist".to_string())
        }
        Err(e) => Err(format!("cannot read the file: {e}")),
    }
}

fn check_location(path: &Path) -> Result<(), String> {
    let absolute = std::path::absolute(path).map_err(|e| format!("not a valid path: {e}"))?;
    let letter = match absolute.components().next() {
        Some(Component::Prefix(p)) => match p.kind() {
            Prefix::Disk(l) | Prefix::VerbatimDisk(l) => l,
            Prefix::UNC(..) | Prefix::VerbatimUNC(..) => {
                return Err("a network path: it cannot be moved to the Recycle Bin".to_string());
            }
            Prefix::Verbatim(_) | Prefix::DeviceNS(_) => {
                return Err("a device path: it cannot be moved to the Recycle Bin".to_string());
            }
        },
        _ => return Err("not an absolute path with a drive letter".to_string()),
    };
    let letter = char::from(letter).to_ascii_uppercase();
    let root = to_wide(OsStr::new(&format!("{letter}:\\")));
    // SAFETY: `root` is NUL-terminated.
    let kind = unsafe { GetDriveTypeW(PCWSTR(root.as_ptr())) };
    match kind {
        DRIVE_REMOTE => {
            return Err("a network drive: it cannot be moved to the Recycle Bin".to_string());
        }
        DRIVE_CDROM => return Err("a CD/DVD drive has no Recycle Bin".to_string()),
        DRIVE_UNKNOWN | DRIVE_NO_ROOT_DIR => {
            return Err(format!("drive {letter}: is not available"));
        }
        _ => {}
    }
    if is_subst_drive(letter) {
        return Err(format!(
            "drive {letter}: is a SUBST drive, which has no Recycle Bin"
        ));
    }
    Ok(())
}

/// True when `X:` is a `subst` drive: its DOS device target is `\??\<path>`.
fn is_subst_drive(letter: char) -> bool {
    let device = to_wide(OsStr::new(&format!("{letter}:")));
    let mut buf = vec![0u16; 1024];
    // SAFETY: `device` is NUL-terminated; the buffer length is passed.
    let n = unsafe { QueryDosDeviceW(PCWSTR(device.as_ptr()), Some(&mut buf)) } as usize;
    let target: Vec<u16> = buf[..n.min(buf.len())]
        .iter()
        .copied()
        .take_while(|c| *c != 0)
        .collect();
    let subst_prefix: Vec<u16> = r"\??\".encode_utf16().collect();
    target.starts_with(&subst_prefix)
}

/// The sink's decision for one item: delete it only when the shell will
/// recycle it.
pub(crate) fn recycle_flag_allows(flags: u32) -> bool {
    flags & TSF_DELETE_RECYCLE_IF_POSSIBLE.0 as u32 != 0
}

/// Moves `paths` to the Recycle Bin, with no UI. A file that fails
/// [`recycle_allowed`], that is too big for its volume's Recycle Bin or whose
/// bin is turned off ([`binlimit`](crate::binlimit)), that the shell would
/// delete permanently, or that is still there after the operation, goes to
/// `refused` with the reason. Only the files that are gone go to `recycled`.
pub fn recycle(paths: &[PathBuf]) -> RecycleReport {
    // One lookup cache per call: each volume's bin settings are read once.
    let mut bins = SystemLookup::new();
    recycle_with(paths, &mut |p| bins.get(p), recycle_checked_paths)
}

/// [`recycle`] with the bin settings `lookup` and the shell step injected (for the tests).
/// Every pre-check, the bin check included, runs before any `IFileOperation` is queued; the
/// size checked is the size now.
fn recycle_with(
    paths: &[PathBuf],
    lookup: &mut dyn FnMut(&Path) -> Option<BinConfig>,
    shell_step: impl FnOnce(Vec<PathBuf>) -> Result<RecycleReport, String>,
) -> RecycleReport {
    let mut report = RecycleReport::default();
    let mut allowed = Vec::new();
    for p in paths {
        let checked = allowed_size(p).and_then(|size| precheck(p, size, lookup));
        match checked {
            Ok(()) => allowed.push(p.clone()),
            Err(reason) => report.refused.push((p.clone(), reason)),
        }
    }
    let shell = shell_step(allowed.clone());
    match shell {
        Ok(r) => {
            report.recycled.extend(r.recycled);
            report.refused.extend(r.refused);
        }
        Err(e) => report
            .refused
            .extend(allowed.into_iter().map(|p| (p, e.clone()))),
    }
    report
}

/// The shell part of [`recycle`], with no pre-check (the tests call it to
/// prove the sink).
fn recycle_checked_paths(paths: Vec<PathBuf>) -> Result<RecycleReport, String> {
    if paths.is_empty() {
        return Ok(RecycleReport::default());
    }
    on_sta(move || {
        let mut report = RecycleReport::default();
        for p in paths {
            match recycle_one(&p) {
                Ok(item) => report.recycled.push(item),
                Err(reason) => report.refused.push((p, reason)),
            }
        }
        report
    })
}

#[derive(Default)]
struct DeleteOutcome {
    refused_permanent: bool,
    hr: Option<HRESULT>,
    bin_id: Option<String>,
}

/// Logs the outcome of one delete, and cancels an item that would not be
/// recycled.
#[implement(IFileOperationProgressSink)]
struct DeleteSink {
    out: Rc<RefCell<DeleteOutcome>>,
}

#[allow(non_snake_case)] // the method names are COM's
impl IFileOperationProgressSink_Impl for DeleteSink_Impl {
    fn PreDeleteItem(&self, flags: u32, _item: Ref<'_, IShellItem>) -> windows::core::Result<()> {
        if !recycle_flag_allows(flags) {
            self.out.borrow_mut().refused_permanent = true;
            return Err(ERROR_CANCELLED.to_hresult().into());
        }
        Ok(())
    }
    fn PostDeleteItem(
        &self,
        _flags: u32,
        _item: Ref<'_, IShellItem>,
        hr: HRESULT,
        new_item: Ref<'_, IShellItem>,
    ) -> windows::core::Result<()> {
        let mut out = self.out.borrow_mut();
        out.hr = Some(hr);
        out.bin_id = new_item
            .as_ref()
            .and_then(|i| display_name(i, SIGDN_DESKTOPABSOLUTEPARSING));
        Ok(())
    }
    fn StartOperations(&self) -> windows::core::Result<()> {
        Ok(())
    }
    fn FinishOperations(&self, _hr: HRESULT) -> windows::core::Result<()> {
        Ok(())
    }
    fn PreRenameItem(
        &self,
        _: u32,
        _: Ref<'_, IShellItem>,
        _: &PCWSTR,
    ) -> windows::core::Result<()> {
        Ok(())
    }
    fn PostRenameItem(
        &self,
        _: u32,
        _: Ref<'_, IShellItem>,
        _: &PCWSTR,
        _: HRESULT,
        _: Ref<'_, IShellItem>,
    ) -> windows::core::Result<()> {
        Ok(())
    }
    fn PreMoveItem(
        &self,
        _: u32,
        _: Ref<'_, IShellItem>,
        _: Ref<'_, IShellItem>,
        _: &PCWSTR,
    ) -> windows::core::Result<()> {
        // A delete moves nothing; refuse anything unexpected.
        Err(ERROR_CANCELLED.to_hresult().into())
    }
    fn PostMoveItem(
        &self,
        _: u32,
        _: Ref<'_, IShellItem>,
        _: Ref<'_, IShellItem>,
        _: &PCWSTR,
        _: HRESULT,
        _: Ref<'_, IShellItem>,
    ) -> windows::core::Result<()> {
        Ok(())
    }
    fn PreCopyItem(
        &self,
        _: u32,
        _: Ref<'_, IShellItem>,
        _: Ref<'_, IShellItem>,
        _: &PCWSTR,
    ) -> windows::core::Result<()> {
        Err(ERROR_CANCELLED.to_hresult().into())
    }
    fn PostCopyItem(
        &self,
        _: u32,
        _: Ref<'_, IShellItem>,
        _: Ref<'_, IShellItem>,
        _: &PCWSTR,
        _: HRESULT,
        _: Ref<'_, IShellItem>,
    ) -> windows::core::Result<()> {
        Ok(())
    }
    fn PreNewItem(&self, _: u32, _: Ref<'_, IShellItem>, _: &PCWSTR) -> windows::core::Result<()> {
        Ok(())
    }
    fn PostNewItem(
        &self,
        _: u32,
        _: Ref<'_, IShellItem>,
        _: &PCWSTR,
        _: &PCWSTR,
        _: u32,
        _: HRESULT,
        _: Ref<'_, IShellItem>,
    ) -> windows::core::Result<()> {
        Ok(())
    }
    fn UpdateProgress(&self, _: u32, _: u32) -> windows::core::Result<()> {
        Ok(())
    }
    fn ResetTimer(&self) -> windows::core::Result<()> {
        Ok(())
    }
    fn PauseTimer(&self) -> windows::core::Result<()> {
        Ok(())
    }
    fn ResumeTimer(&self) -> windows::core::Result<()> {
        Ok(())
    }
}

/// Recycles one file in its own `IFileOperation`. Runs on the STA thread.
fn recycle_one(path: &Path) -> Result<RecycledItem, String> {
    let size = std::fs::metadata(path)
        .map_err(|e| format!("cannot read the file: {e}"))?
        .len();
    let wide = to_wide(&shell_path(path));
    let out = Rc::new(RefCell::new(DeleteOutcome::default()));
    let performed = (|| -> windows::core::Result<()> {
        // SAFETY: `wide` is NUL-terminated and outlives the call; the COM
        // objects live on this STA thread and are dropped before it ends.
        unsafe {
            let item: IShellItem = SHCreateItemFromParsingName(PCWSTR(wide.as_ptr()), None)?;
            let op: IFileOperation = CoCreateInstance(&FileOperation, None, CLSCTX_ALL)?;
            op.SetOperationFlags(DELETE_FLAGS)?;
            let sink: IFileOperationProgressSink = DeleteSink { out: out.clone() }.into();
            let cookie = op.Advise(&sink)?;
            let result = op
                .DeleteItem(&item, None)
                .and_then(|()| op.PerformOperations());
            let _ = op.Unadvise(cookie);
            result
        }
    })();
    let out = out.borrow();
    let still_there = std::fs::symlink_metadata(path).is_ok();
    if out.refused_permanent {
        return Err(REASON_PERMANENT.to_string());
    }
    if still_there {
        let reason = match (out.hr, &performed) {
            (Some(hr), _) if hr.is_err() => describe(hr),
            (_, Err(e)) => describe(e.code()),
            _ => "the shell did not remove it".to_string(),
        };
        return Err(format!("not moved to the Recycle Bin: {reason}"));
    }
    match &out.bin_id {
        Some(id) => Ok(RecycledItem {
            original: path.to_path_buf(),
            size,
            deleted_at_unix: unix_now(),
            bin_id: id.clone(),
        }),
        None => {
            Err("the file is gone, but the shell reported no Recycle Bin item for it".to_string())
        }
    }
}

/// Restores exactly `items` to their original paths. An item whose original
/// path is taken is not restored (nothing is overwritten), and an item that
/// is no longer in the Recycle Bin fails; both go to `failed` with the reason.
pub fn restore(items: &[RecycledItem]) -> RestoreReport {
    if items.is_empty() {
        return RestoreReport::default();
    }
    let owned = items.to_vec();
    match on_sta(move || restore_on_sta(&owned)) {
        Ok(report) => report,
        Err(e) => RestoreReport {
            restored: Vec::new(),
            failed: items
                .iter()
                .map(|i| (i.original.clone(), e.clone()))
                .collect(),
        },
    }
}

fn restore_on_sta(items: &[RecycledItem]) -> RestoreReport {
    let mut report = RestoreReport::default();
    let bin = match list_bin() {
        Ok(bin) => bin,
        Err(e) => {
            report.failed = items
                .iter()
                .map(|i| {
                    (
                        i.original.clone(),
                        format!("cannot read the Recycle Bin: {e}"),
                    )
                })
                .collect();
            return report;
        }
    };
    for item in items {
        match restore_one(item, &bin) {
            Ok(()) => report.restored.push(item.original.clone()),
            Err(reason) => report.failed.push((item.original.clone(), reason)),
        }
    }
    report
}

/// The Recycle Bin folder's items, by lower-case parsing name.
fn list_bin() -> windows::core::Result<HashMap<String, IShellItem>> {
    let mut map = HashMap::new();
    // SAFETY: COM calls on this STA thread; the objects are dropped on it.
    unsafe {
        let bin: IShellItem =
            SHGetKnownFolderItem(&FOLDERID_RecycleBinFolder, KF_FLAG_DEFAULT, None)?;
        let items: IEnumShellItems = bin.BindToHandler(None, &BHID_EnumItems)?;
        loop {
            let mut next = [None];
            let mut fetched = 0u32;
            if items.Next(&mut next, Some(&mut fetched)).is_err() || fetched == 0 {
                break;
            }
            let Some(item) = next[0].take() else { break };
            if let Some(id) = display_name(&item, SIGDN_DESKTOPABSOLUTEPARSING) {
                map.insert(id.to_lowercase(), item);
            }
        }
    }
    Ok(map)
}

/// The largest gap allowed between the time this crate recorded and the
/// Recycle Bin's deletion time for the same item.
const DELETED_TIME_SLACK_S: i64 = 300;

fn restore_one(item: &RecycledItem, bin: &HashMap<String, IShellItem>) -> Result<(), String> {
    const TAKEN: &str = "the original path is taken by another file; it was not overwritten";
    if std::fs::symlink_metadata(&item.original).is_ok() {
        return Err(TAKEN.to_string());
    }
    let entry = bin
        .get(&item.bin_id.to_lowercase())
        .ok_or("the file is no longer in the Recycle Bin")?;
    let (Some(parent), Some(name)) = (item.original.parent(), item.original.file_name()) else {
        return Err("the original path has no folder".to_string());
    };
    check_identity(entry, item, name)?;
    std::fs::create_dir_all(parent)
        .map_err(|e| format!("cannot create the original folder: {e}"))?;
    let parent_wide = to_wide(&shell_path(parent));
    let name_wide = to_wide(name);
    let out = Rc::new(RefCell::new(RestoreOutcome::default()));
    let performed = (|| -> windows::core::Result<()> {
        // SAFETY: the wide strings are NUL-terminated and outlive the calls;
        // COM objects live on this STA thread.
        unsafe {
            let folder: IShellItem =
                SHCreateItemFromParsingName(PCWSTR(parent_wide.as_ptr()), None)?;
            let op: IFileOperation = CoCreateInstance(&FileOperation, None, CLSCTX_ALL)?;
            op.SetOperationFlags(FOF_NO_UI)?;
            let sink: IFileOperationProgressSink = RestoreSink {
                destination: item.original.clone(),
                out: out.clone(),
            }
            .into();
            let cookie = op.Advise(&sink)?;
            let result = op
                .MoveItem(entry, &folder, PCWSTR(name_wide.as_ptr()), None)
                .and_then(|()| op.PerformOperations());
            let _ = op.Unadvise(cookie);
            result
        }
    })();
    let out = out.borrow();
    if out.destination_taken {
        return Err(TAKEN.to_string());
    }
    if std::fs::symlink_metadata(&item.original).is_ok() {
        return Ok(());
    }
    let reason = match (out.hr, &performed) {
        (Some(hr), _) if hr.is_err() => describe(hr),
        (_, Err(e)) => describe(e.code()),
        _ => "the shell did not move it back".to_string(),
    };
    Err(format!("not restored: {reason}"))
}

/// Checks that the Recycle Bin item is the file this crate recycled: the same
/// name, size and (roughly) deletion time. A `$R…` name could, in theory, be
/// reused after the Bin was emptied.
fn check_identity(entry: &IShellItem, item: &RecycledItem, name: &OsStr) -> Result<(), String> {
    const MISMATCH: &str = "the Recycle Bin item does not match the recycled file";
    let entry: IShellItem2 = entry.cast().map_err(|_| MISMATCH.to_string())?;
    // SAFETY: property reads on this STA thread; the strings are freed by `take_pwstr`.
    unsafe {
        if let Ok(p) = entry.GetString(&PKEY_FileName) {
            let bin_name = take_pwstr(p);
            if bin_name.to_string_lossy().to_lowercase() != name.to_string_lossy().to_lowercase() {
                return Err(MISMATCH.to_string());
            }
        }
        if let Ok(size) = entry.GetUInt64(&PKEY_Size)
            && size != item.size
        {
            return Err(MISMATCH.to_string());
        }
        if let Ok(t) = entry.GetFileTime(&SCID_DATE_DELETED) {
            let deleted =
                filetime_to_unix((u64::from(t.dwHighDateTime) << 32) | u64::from(t.dwLowDateTime));
            if (deleted - item.deleted_at_unix).abs() > DELETED_TIME_SLACK_S {
                return Err(MISMATCH.to_string());
            }
        }
    }
    Ok(())
}

#[derive(Default)]
struct RestoreOutcome {
    destination_taken: bool,
    hr: Option<HRESULT>,
}

/// Cancels the move when the destination exists (nothing is overwritten),
/// and logs its result.
#[implement(IFileOperationProgressSink)]
struct RestoreSink {
    destination: PathBuf,
    out: Rc<RefCell<RestoreOutcome>>,
}

#[allow(non_snake_case)] // the method names are COM's
impl IFileOperationProgressSink_Impl for RestoreSink_Impl {
    fn PreMoveItem(
        &self,
        _: u32,
        _: Ref<'_, IShellItem>,
        _: Ref<'_, IShellItem>,
        _: &PCWSTR,
    ) -> windows::core::Result<()> {
        if std::fs::symlink_metadata(&self.destination).is_ok() {
            self.out.borrow_mut().destination_taken = true;
            return Err(ERROR_CANCELLED.to_hresult().into());
        }
        Ok(())
    }
    fn PostMoveItem(
        &self,
        _: u32,
        _: Ref<'_, IShellItem>,
        _: Ref<'_, IShellItem>,
        _: &PCWSTR,
        hr: HRESULT,
        _: Ref<'_, IShellItem>,
    ) -> windows::core::Result<()> {
        self.out.borrow_mut().hr = Some(hr);
        Ok(())
    }
    fn PreDeleteItem(&self, _: u32, _: Ref<'_, IShellItem>) -> windows::core::Result<()> {
        // A restore deletes nothing; refuse anything unexpected.
        Err(ERROR_CANCELLED.to_hresult().into())
    }
    fn PreCopyItem(
        &self,
        _: u32,
        _: Ref<'_, IShellItem>,
        _: Ref<'_, IShellItem>,
        _: &PCWSTR,
    ) -> windows::core::Result<()> {
        // A cross-volume move is a copy and a delete; allow the copy.
        Ok(())
    }
    fn PostDeleteItem(
        &self,
        _: u32,
        _: Ref<'_, IShellItem>,
        _: HRESULT,
        _: Ref<'_, IShellItem>,
    ) -> windows::core::Result<()> {
        Ok(())
    }
    fn StartOperations(&self) -> windows::core::Result<()> {
        Ok(())
    }
    fn FinishOperations(&self, _hr: HRESULT) -> windows::core::Result<()> {
        Ok(())
    }
    fn PreRenameItem(
        &self,
        _: u32,
        _: Ref<'_, IShellItem>,
        _: &PCWSTR,
    ) -> windows::core::Result<()> {
        Ok(())
    }
    fn PostRenameItem(
        &self,
        _: u32,
        _: Ref<'_, IShellItem>,
        _: &PCWSTR,
        _: HRESULT,
        _: Ref<'_, IShellItem>,
    ) -> windows::core::Result<()> {
        Ok(())
    }
    fn PostCopyItem(
        &self,
        _: u32,
        _: Ref<'_, IShellItem>,
        _: Ref<'_, IShellItem>,
        _: &PCWSTR,
        _: HRESULT,
        _: Ref<'_, IShellItem>,
    ) -> windows::core::Result<()> {
        Ok(())
    }
    fn PreNewItem(&self, _: u32, _: Ref<'_, IShellItem>, _: &PCWSTR) -> windows::core::Result<()> {
        Ok(())
    }
    fn PostNewItem(
        &self,
        _: u32,
        _: Ref<'_, IShellItem>,
        _: &PCWSTR,
        _: &PCWSTR,
        _: u32,
        _: HRESULT,
        _: Ref<'_, IShellItem>,
    ) -> windows::core::Result<()> {
        Ok(())
    }
    fn UpdateProgress(&self, _: u32, _: u32) -> windows::core::Result<()> {
        Ok(())
    }
    fn ResetTimer(&self) -> windows::core::Result<()> {
        Ok(())
    }
    fn PauseTimer(&self) -> windows::core::Result<()> {
        Ok(())
    }
    fn ResumeTimer(&self) -> windows::core::Result<()> {
        Ok(())
    }
}

fn display_name(item: &IShellItem, sigdn: SIGDN) -> Option<String> {
    // SAFETY: the returned string is freed by `take_pwstr`.
    unsafe {
        item.GetDisplayName(sigdn)
            .ok()
            .map(|p| take_pwstr(p).to_string_lossy().into_owned())
    }
}

/// Copies and frees a shell-allocated string.
unsafe fn take_pwstr(p: PWSTR) -> OsString {
    use std::os::windows::ffi::OsStringExt;
    // SAFETY: `p` is a NUL-terminated string from the shell (CoTaskMemAlloc).
    unsafe {
        let s = OsString::from_wide(p.as_wide());
        CoTaskMemFree(Some(p.0 as *const _));
        s
    }
}

fn describe(hr: HRESULT) -> String {
    format!(
        "{} ({:#010x})",
        windows::core::Error::from(hr).message(),
        hr.0 as u32
    )
}

fn filetime_to_unix(ft: u64) -> i64 {
    const EPOCH_AS_FILETIME: i64 = 116_444_736_000_000_000;
    (ft as i64 - EPOCH_AS_FILETIME) / 10_000_000
}

fn unix_now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::windows::process::CommandExt;
    use std::process::Command;

    const CREATE_NO_WINDOW: u32 = 0x0800_0000;

    /// A temp folder that is removed when the test ends, also on a panic.
    struct TempDir(PathBuf);
    impl TempDir {
        fn new(tag: &str) -> Self {
            let p =
                std::env::temp_dir().join(format!("dvf-shell-test-{tag}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&p);
            std::fs::create_dir_all(&p).unwrap();
            // The real path, so that it compares with what the shell reports.
            let p = PathBuf::from(shell_path(&std::fs::canonicalize(&p).unwrap()));
            TempDir(p)
        }
    }
    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// A `subst` drive on a free letter, removed on drop (also on a panic).
    struct SubstDrive(char);
    impl SubstDrive {
        fn new(target: &Path) -> Self {
            // SAFETY: no arguments.
            let used = unsafe { windows::Win32::Storage::FileSystem::GetLogicalDrives() };
            let letter = (b'P'..=b'Y')
                .rev()
                .find(|c| used & (1 << (c - b'A')) == 0)
                .expect("a free drive letter");
            let letter = char::from(letter);
            let ok = Command::new("subst")
                .arg(format!("{letter}:"))
                .arg(target)
                .creation_flags(CREATE_NO_WINDOW)
                .status()
                .unwrap()
                .success();
            assert!(ok, "subst {letter}: failed");
            SubstDrive(letter)
        }
        fn root(&self) -> PathBuf {
            PathBuf::from(format!("{}:\\", self.0))
        }
    }
    impl Drop for SubstDrive {
        fn drop(&mut self) {
            let _ = Command::new("subst")
                .arg(format!("{}:", self.0))
                .arg("/d")
                .creation_flags(CREATE_NO_WINDOW)
                .status();
        }
    }

    #[test]
    fn sink_refuses_permanent_delete_flags() {
        // Seen in the probe: 0x282 on C: (recycled), 0x202 on a subst drive (would be deleted).
        assert!(recycle_flag_allows(0x282));
        assert!(recycle_flag_allows(0x80));
        assert!(!recycle_flag_allows(0x202));
        assert!(!recycle_flag_allows(0));
        assert!(!recycle_flag_allows(0x7f));
        assert!(!recycle_flag_allows(0xffff_ff7f));
    }

    #[test]
    fn recycle_missing_file_is_refused() {
        let dir = TempDir::new("missing");
        let gone = dir.0.join("vanished after the scan.mp4");
        let report = recycle(std::slice::from_ref(&gone));
        assert!(report.recycled.is_empty());
        assert_eq!(report.refused.len(), 1);
        assert_eq!(report.refused[0].0, gone);
        assert!(
            report.refused[0].1.contains("does not exist"),
            "{}",
            report.refused[0].1
        );
    }

    #[test]
    fn network_path_is_refused() {
        assert!(recycle_allowed(Path::new(r"\\server\share\x.mp4")).is_err());
        assert!(recycle_allowed(Path::new(r"\\?\UNC\server\share\x.mp4")).is_err());
        assert!(recycle_allowed(Path::new(r"\\.\PhysicalDrive0")).is_err());
        let report = recycle(&[PathBuf::from(r"\\server\share\x.mp4")]);
        assert!(report.recycled.is_empty());
        assert!(
            report.refused[0].1.contains("network"),
            "{}",
            report.refused[0].1
        );
    }

    #[test]
    fn recycle_allowed_rejects_dir_and_missing() {
        let dir = TempDir::new("allowed");
        assert_eq!(recycle_allowed(&dir.0), Err("not a file".to_string()));
        assert_eq!(
            recycle_allowed(&dir.0.join("nope.mp4")),
            Err("the file does not exist".to_string())
        );
        let f = dir.0.join("ok.mp4");
        std::fs::write(&f, b"x").unwrap();
        assert_eq!(recycle_allowed(&f), Ok(()));
    }

    #[test]
    fn bin_precheck_refuses_before_the_shell() {
        let dir = TempDir::new("binlimit");
        let small = dir.0.join("small.mp4");
        let big = dir.0.join("big.mp4");
        let off = dir.0.join("off.mp4");
        std::fs::write(&small, vec![1u8; 10]).unwrap();
        std::fs::write(&off, vec![3u8; 10]).unwrap();
        // A 2 MB file against a 2 MB bin: at least 90 % of it.
        std::fs::write(&big, vec![2u8; 2 * 1_048_576]).unwrap();

        let mut lookups = Vec::new();
        let mut lookup = |p: &Path| {
            lookups.push(p.to_path_buf());
            Some(if p.ends_with("off.mp4") {
                BinConfig {
                    max_capacity_mb: Some(50_000),
                    nuke_on_delete: true,
                }
            } else {
                BinConfig {
                    max_capacity_mb: Some(2),
                    nuke_on_delete: false,
                }
            })
        };
        let mut queued = Vec::new();
        let report = recycle_with(
            &[small.clone(), big.clone(), off.clone()],
            &mut lookup,
            |paths| {
                // Stands in for the shell: nothing is deleted.
                queued = paths;
                Ok(RecycleReport::default())
            },
        );
        assert_eq!(queued, vec![small.clone()]);
        assert_eq!(lookups.len(), 3);
        assert!(report.recycled.is_empty());
        assert_eq!(
            report.refused,
            vec![
                (
                    big.clone(),
                    "too big for the Recycle Bin (2 MB, the bin holds 2 MB)".to_string()
                ),
                (
                    off.clone(),
                    "the Recycle Bin is turned off for this drive".to_string()
                ),
            ]
        );
        // The refused files are untouched.
        assert_eq!(std::fs::read(&big).unwrap().len(), 2 * 1_048_576);
        assert_eq!(std::fs::read(&off).unwrap(), vec![3u8; 10]);
    }

    #[test]
    fn restore_of_nothing_is_empty() {
        assert_eq!(restore(&[]), RestoreReport::default());
        assert_eq!(recycle(&[]), RecycleReport::default());
    }

    /// A long (more than 260 characters) and an awkward Unicode path.
    fn awkward_files(dir: &Path) -> Vec<(PathBuf, Vec<u8>)> {
        let long = dir
            .join("L".repeat(120))
            .join("M".repeat(100))
            .join("long name, more than 260 characters.mp4");
        assert!(long.as_os_str().len() > 260);
        let uni = dir.join("ünï cödé 日本 it's 100% #1 [cut] & more, ok.mp4");
        let files = vec![
            (long, b"long path bytes".to_vec()),
            (uni, b"unicode bytes".to_vec()),
        ];
        for (p, b) in &files {
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, b).unwrap();
        }
        files
    }

    #[test]
    #[ignore = "touches the real Recycle Bin"]
    fn recycle_and_restore_roundtrip() {
        let dir = TempDir::new("roundtrip");
        let files = awkward_files(&dir.0);
        let paths: Vec<PathBuf> = files.iter().map(|(p, _)| p.clone()).collect();
        let report = recycle(&paths);
        assert!(report.refused.is_empty(), "{:?}", report.refused);
        assert_eq!(report.recycled.len(), 2);
        for (item, (p, b)) in report.recycled.iter().zip(&files) {
            assert_eq!(&item.original, p);
            assert_eq!(item.size, b.len() as u64);
            assert!(!p.exists(), "still there: {}", p.display());
        }
        let restored = restore(&report.recycled);
        assert!(restored.failed.is_empty(), "{:?}", restored.failed);
        assert_eq!(restored.restored, paths);
        for (p, b) in &files {
            assert_eq!(&std::fs::read(p).unwrap(), b);
        }
        // A second restore finds nothing in the Bin.
        std::fs::remove_file(&paths[1]).unwrap();
        let again = restore(&report.recycled[1..]);
        assert_eq!(again.failed.len(), 1);
        assert!(
            again.failed[0].1.contains("no longer in the Recycle Bin"),
            "{}",
            again.failed[0].1
        );
    }

    #[test]
    #[ignore = "touches the real Recycle Bin"]
    fn restore_does_not_overwrite() {
        let dir = TempDir::new("overwrite");
        let p = dir.0.join("taken.mp4");
        std::fs::write(&p, b"original").unwrap();
        let report = recycle(std::slice::from_ref(&p));
        assert_eq!(report.recycled.len(), 1, "{:?}", report.refused);
        std::fs::write(&p, b"a new file").unwrap();
        let r = restore(&report.recycled);
        assert!(r.restored.is_empty());
        assert_eq!(r.failed.len(), 1);
        assert!(r.failed[0].1.contains("taken"), "{}", r.failed[0].1);
        assert_eq!(std::fs::read(&p).unwrap(), b"a new file");
        // Clean the Bin of our item: free the path and restore it.
        std::fs::remove_file(&p).unwrap();
        let r = restore(&report.recycled);
        assert!(r.failed.is_empty(), "{:?}", r.failed);
        assert_eq!(std::fs::read(&p).unwrap(), b"original");
    }

    #[test]
    #[ignore = "touches the real Recycle Bin"]
    fn restore_unknown_item_fails() {
        let dir = TempDir::new("unknown");
        let item = RecycledItem {
            original: dir.0.join("never recycled.mp4"),
            size: 1,
            deleted_at_unix: unix_now(),
            bin_id: r"C:\$Recycle.Bin\S-0-0\$RDVFNONE.mp4".to_string(),
        };
        let r = restore(&[item]);
        assert_eq!(r.failed.len(), 1);
        assert!(
            r.failed[0].1.contains("no longer in the Recycle Bin"),
            "{}",
            r.failed[0].1
        );
    }

    #[test]
    #[ignore = "makes a subst drive"]
    fn recycle_refuses_on_subst_drive() {
        let dir = TempDir::new("subst");
        let drive = SubstDrive::new(&dir.0);
        let p = drive.root().join("on subst.mp4");
        std::fs::write(&p, b"keep me").unwrap();
        let err = recycle_allowed(&p).unwrap_err();
        assert!(err.contains("SUBST"), "{err}");
        let report = recycle(std::slice::from_ref(&p));
        assert!(report.recycled.is_empty());
        assert_eq!(report.refused.len(), 1);
        assert_eq!(std::fs::read(&p).unwrap(), b"keep me");
        drop(drive);
    }

    #[test]
    #[ignore = "makes a subst drive"]
    fn sink_refuses_on_subst_drive() {
        // Skip the pre-check, so that only the sink stands between the file
        // and a permanent delete.
        let dir = TempDir::new("sink");
        let drive = SubstDrive::new(&dir.0);
        let p = drive.root().join("sink test.mp4");
        std::fs::write(&p, b"keep me too").unwrap();
        let report = recycle_checked_paths(vec![p.clone()]).unwrap();
        assert!(report.recycled.is_empty());
        assert_eq!(
            report.refused,
            vec![(p.clone(), REASON_PERMANENT.to_string())]
        );
        assert_eq!(std::fs::read(&p).unwrap(), b"keep me too");
        drop(drive);
    }
}
