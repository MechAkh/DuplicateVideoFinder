//! Volume classes and the number of files worked on at once per volume (spec §6.10).

use std::ffi::OsString;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};

use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, FILE_SHARE_READ, FILE_SHARE_WRITE, GetDriveTypeW,
    GetVolumeNameForVolumeMountPointW, GetVolumePathNameW, OPEN_EXISTING,
};
use windows_sys::Win32::System::IO::DeviceIoControl;
use windows_sys::Win32::System::Ioctl::{
    DEVICE_SEEK_PENALTY_DESCRIPTOR, IOCTL_STORAGE_QUERY_PROPERTY, PropertyStandardQuery,
    STORAGE_PROPERTY_QUERY, StorageDeviceSeekPenaltyProperty,
};
use windows_sys::Win32::System::WindowsProgramming::DRIVE_REMOTE;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum VolumeClass {
    Ssd,
    Hdd,
    Network,
    Unknown,
}

/// The class of the volume that holds `path`: Network for a UNC path or a remote drive;
/// otherwise Hdd when the device reports a seek penalty, Ssd when it reports none, and
/// Unknown when the query fails.
pub fn classify(path: &Path) -> VolumeClass {
    if is_unc(path) {
        return VolumeClass::Network;
    }
    match volume_root(path) {
        Some(root) => classify_root(&root),
        None => VolumeClass::Unknown,
    }
}

/// How many files of one volume are worked on at the same time.
pub fn concurrency(c: VolumeClass, cores: usize) -> usize {
    match c {
        // docs\probes.md (T2), "Eight files at the same time": eight extractions at once gave
        // the best measured throughput (1080p 1.06 s/file, 4K HEVC 9.03 s/file). Each running
        // extraction already splits the cores between the running extractions
        // (`max(1, cores / running)` decoder threads), so more than eight slots add memory and
        // timeout risk on large files, and no speed.
        VolumeClass::Ssd => (cores / 2).clamp(2, 8),
        VolumeClass::Hdd | VolumeClass::Network | VolumeClass::Unknown => 2,
    }
}

fn wide(s: &std::ffi::OsStr) -> Vec<u16> {
    s.encode_wide().chain(std::iter::once(0)).collect()
}

fn from_wide(buf: &[u16]) -> OsString {
    let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    OsString::from_wide(&buf[..end])
}

fn is_unc(path: &Path) -> bool {
    let s = path.as_os_str().to_string_lossy();
    if let Some(rest) = s.strip_prefix(r"\\?\") {
        return rest.len() >= 4 && rest[..4].eq_ignore_ascii_case(r"UNC\");
    }
    s.starts_with(r"\\") && !s.starts_with(r"\\.\")
}

/// The root of the volume that holds `path` (for example `C:\` or a mount-point folder).
/// The path need not exist; its existing prefix decides.
pub(crate) fn volume_root(path: &Path) -> Option<PathBuf> {
    let abs = std::path::absolute(path).ok()?;
    let w = wide(abs.as_os_str());
    let mut buf = vec![0u16; w.len().max(300) + 1];
    // SAFETY: both buffers are valid, NUL-terminated and sized as passed.
    let ok = unsafe { GetVolumePathNameW(w.as_ptr(), buf.as_mut_ptr(), buf.len() as u32) };
    if ok == 0 {
        return None;
    }
    Some(PathBuf::from(from_wide(&buf)))
}

/// Classifies a volume root as returned by `volume_root`.
pub(crate) fn classify_root(root: &Path) -> VolumeClass {
    if is_unc(root) {
        return VolumeClass::Network;
    }
    let mut root_w = wide(root.as_os_str());
    // GetDriveTypeW and GetVolumeNameForVolumeMountPointW need the trailing backslash.
    if root_w.len() >= 2 && root_w[root_w.len() - 2] != u16::from(b'\\') {
        root_w.insert(root_w.len() - 1, u16::from(b'\\'));
    }
    // SAFETY: root_w is NUL-terminated.
    if unsafe { GetDriveTypeW(root_w.as_ptr()) } == DRIVE_REMOTE {
        return VolumeClass::Network;
    }
    let device = volume_device(&root_w).unwrap_or_else(|| {
        // The `\\.\X:` form for a drive letter.
        let s = root.as_os_str().to_string_lossy();
        let letter = s.trim_start_matches(r"\\?\").chars().next().unwrap_or('C');
        OsString::from(format!(r"\\.\{letter}:"))
    });
    match seek_penalty(&device) {
        Some(true) => VolumeClass::Hdd,
        Some(false) => VolumeClass::Ssd,
        None => VolumeClass::Unknown,
    }
}

/// `\\?\Volume{GUID}` (without the trailing backslash) for a mount point.
fn volume_device(root_w: &[u16]) -> Option<OsString> {
    let mut buf = [0u16; 64];
    // SAFETY: root_w is NUL-terminated; buf is 64 wide characters (the documented need is 50).
    let ok = unsafe {
        GetVolumeNameForVolumeMountPointW(root_w.as_ptr(), buf.as_mut_ptr(), buf.len() as u32)
    };
    if ok == 0 {
        return None;
    }
    let name = from_wide(&buf).to_string_lossy().into_owned();
    Some(OsString::from(name.trim_end_matches('\\')))
}

/// The seek-penalty flag of a volume device, opened with no access rights.
fn seek_penalty(device: &std::ffi::OsStr) -> Option<bool> {
    let w = wide(device);
    // SAFETY: w is NUL-terminated; 0 access rights only allow the property query.
    let h = unsafe {
        CreateFileW(
            w.as_ptr(),
            0,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            std::ptr::null(),
            OPEN_EXISTING,
            0,
            std::ptr::null_mut(),
        )
    };
    if h == INVALID_HANDLE_VALUE || h.is_null() {
        return None;
    }
    let query = STORAGE_PROPERTY_QUERY {
        PropertyId: StorageDeviceSeekPenaltyProperty,
        QueryType: PropertyStandardQuery,
        AdditionalParameters: [0],
    };
    // SAFETY: the descriptor is plain data; zero is a valid value.
    let mut out: DEVICE_SEEK_PENALTY_DESCRIPTOR = unsafe { std::mem::zeroed() };
    let mut returned = 0u32;
    // SAFETY: the buffers are valid for the sizes passed; h is a valid handle.
    let ok = unsafe {
        DeviceIoControl(
            h,
            IOCTL_STORAGE_QUERY_PROPERTY,
            (&query as *const STORAGE_PROPERTY_QUERY).cast(),
            std::mem::size_of::<STORAGE_PROPERTY_QUERY>() as u32,
            (&mut out as *mut DEVICE_SEEK_PENALTY_DESCRIPTOR).cast(),
            std::mem::size_of::<DEVICE_SEEK_PENALTY_DESCRIPTOR>() as u32,
            &mut returned,
            std::ptr::null_mut(),
        )
    };
    // SAFETY: h was opened above and is closed once.
    unsafe { CloseHandle(h) };
    if ok == 0 || (returned as usize) < std::mem::size_of::<DEVICE_SEEK_PENALTY_DESCRIPTOR>() {
        return None;
    }
    Some(out.IncursSeekPenalty)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn concurrency_rules() {
        assert_eq!(concurrency(VolumeClass::Ssd, 1), 2);
        assert_eq!(concurrency(VolumeClass::Ssd, 8), 4);
        assert_eq!(concurrency(VolumeClass::Ssd, 32), 8);
        assert_eq!(concurrency(VolumeClass::Hdd, 32), 2);
        assert_eq!(concurrency(VolumeClass::Network, 32), 2);
        assert_eq!(concurrency(VolumeClass::Unknown, 32), 2);
    }

    #[test]
    fn unc_is_network() {
        assert!(is_unc(Path::new(r"\\server\share\a.mp4")));
        assert!(is_unc(Path::new(r"\\?\UNC\server\share\a.mp4")));
        assert!(!is_unc(Path::new(r"\\?\C:\a.mp4")));
        assert!(!is_unc(Path::new(r"C:\a.mp4")));
        assert_eq!(
            classify(Path::new(r"\\no-such-server-x\share\a.mp4")),
            VolumeClass::Network
        );
    }

    #[test]
    #[ignore = "prints the class of each drive letter of this PC"]
    fn print_volume_classes() {
        for c in 'A'..='Z' {
            let root = PathBuf::from(format!("{c}:\\"));
            if root.exists() {
                println!("{c}: {:?}", classify(&root));
            }
        }
    }

    #[test]
    fn temp_volume_is_classified_without_panic() {
        let tmp = std::env::temp_dir();
        assert!(volume_root(&tmp).is_some());
        let c = classify(&tmp);
        println!("temp volume {:?}: {c:?}", volume_root(&tmp));
    }
}
