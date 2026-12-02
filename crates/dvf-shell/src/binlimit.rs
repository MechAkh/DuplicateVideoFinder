//! The Recycle Bin pre-check: refuse a file the shell would delete
//! permanently although `PreDeleteItem` says "recycle". Ported from the
//! image finder (Duplicate Image Finder, `shell\src\binlimit.rs`).
//!
//! The image finder's probe (`probe\shell_recycle.rs`, case 7) showed that a
//! file larger than the bin's maximum size
//! gets `TSF_DELETE_RECYCLE_IF_POSSIBLE` and is then deleted permanently
//! without a prompt. So before anything is queued, each file is checked
//! against its volume's bin settings under
//! `HKCU\Software\Microsoft\Windows\CurrentVersion\Explorer\BitBucket\Volume\{GUID}`
//! (read only): `NukeOnDelete == 1` refuses every file, and a file of at
//! least 90 % of `MaxCapacity` is refused. When the settings cannot be read
//! (a UNC path, no key, no value) the limit is 1 GiB.

use std::collections::HashMap;
use std::path::{Component, Path, Prefix};

/// Bytes in one MB as the bin settings count them.
const MB: u64 = 1_048_576;

/// The limit when the bin's size cannot be read.
pub(crate) const FALLBACK_LIMIT: u64 = 1 << 30;

/// The bin settings of one volume, as far as they could be read.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) struct BinConfig {
    /// `MaxCapacity` in MB, if the value exists.
    pub(crate) max_capacity_mb: Option<u32>,
    /// `NukeOnDelete` is 1: the bin is turned off for this volume.
    pub(crate) nuke_on_delete: bool,
}

/// True for a UNC path (`\\server\share\…` or `\\?\UNC\…`). The bin
/// settings of a share are never looked up.
pub(crate) fn is_unc(path: &Path) -> bool {
    matches!(
        path.components().next(),
        Some(Component::Prefix(p)) if matches!(p.kind(), Prefix::UNC(..) | Prefix::VerbatimUNC(..))
    )
}

/// Decide for a file of `size` bytes with the settings `cfg` of its volume
/// (`None`: unknown). `Err` holds the refusal text.
pub(crate) fn decide(size: u64, cfg: Option<BinConfig>) -> Result<(), String> {
    if cfg.is_some_and(|c| c.nuke_on_delete) {
        return Err("the Recycle Bin is turned off for this drive".into());
    }
    let size_mb = size / MB;
    match cfg.and_then(|c| c.max_capacity_mb) {
        Some(max) => {
            let limit = u64::from(max) * MB * 9 / 10;
            if size >= limit {
                return Err(format!(
                    "too big for the Recycle Bin ({size_mb} MB, the bin holds {max} MB)"
                ));
            }
        }
        None => {
            if size >= FALLBACK_LIMIT {
                return Err(format!(
                    "too big for the Recycle Bin ({size_mb} MB; the bin size cannot be read, so the limit is {} MB)",
                    FALLBACK_LIMIT / MB
                ));
            }
        }
    }
    Ok(())
}

/// The pre-check for one file. `lookup` gives the bin settings of the
/// volume of a local path; it is never called for a UNC path.
pub(crate) fn precheck(
    path: &Path,
    size: u64,
    lookup: &mut dyn FnMut(&Path) -> Option<BinConfig>,
) -> Result<(), String> {
    let cfg = if is_unc(path) { None } else { lookup(path) };
    decide(size, cfg)
}

/// A `lookup` for [`precheck`] that reads the real settings, each volume
/// once.
pub(crate) struct SystemLookup {
    by_volume: HashMap<String, Option<BinConfig>>,
}

impl SystemLookup {
    pub(crate) fn new() -> SystemLookup {
        SystemLookup {
            by_volume: HashMap::new(),
        }
    }

    /// The bin settings of the volume that holds `path`, or `None`.
    pub(crate) fn get(&mut self, path: &Path) -> Option<BinConfig> {
        let guid = sys::volume_guid(path)?;
        *self
            .by_volume
            .entry(guid.to_lowercase())
            .or_insert_with(|| sys::read_config(&guid))
    }
}

mod sys {
    use std::path::Path;

    use windows::Win32::Storage::FileSystem::{
        GetVolumeNameForVolumeMountPointW, GetVolumePathNameW,
    };
    use windows::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_DWORD, RegGetValueW};
    use windows::core::HSTRING;

    use super::BinConfig;

    fn until_nul(buf: &[u16]) -> String {
        let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        String::from_utf16_lossy(&buf[..end])
    }

    /// `{GUID}` of the volume that holds `path`.
    pub(super) fn volume_guid(path: &Path) -> Option<String> {
        let mut root = vec![0u16; 1024];
        let mut name = [0u16; 64];
        // SAFETY: the buffers are sized as passed; the strings live across
        // the calls.
        unsafe {
            GetVolumePathNameW(&HSTRING::from(path.as_os_str()), &mut root).ok()?;
            let root = HSTRING::from(until_nul(&root));
            GetVolumeNameForVolumeMountPointW(&root, &mut name).ok()?;
        }
        // `\\?\Volume{GUID}\`
        let vol = until_nul(&name);
        let start = vol.find('{')?;
        let end = vol.find('}')?;
        (start < end).then(|| vol[start..=end].to_owned())
    }

    fn read_dword(key: &str, value: &str) -> Option<u32> {
        let mut data = 0u32;
        let mut size = 4u32;
        // SAFETY: `data` is a DWORD and `size` says so; read only.
        let r = unsafe {
            RegGetValueW(
                HKEY_CURRENT_USER,
                &HSTRING::from(key),
                &HSTRING::from(value),
                RRF_RT_REG_DWORD,
                None,
                Some(&mut data as *mut u32 as *mut _),
                Some(&mut size),
            )
        };
        r.is_ok().then_some(data)
    }

    /// Read (never write) the bin settings of the volume `{GUID}`.
    pub(super) fn read_config(guid: &str) -> Option<BinConfig> {
        let key =
            format!(r"Software\Microsoft\Windows\CurrentVersion\Explorer\BitBucket\Volume\{guid}");
        let max_capacity_mb = read_dword(&key, "MaxCapacity");
        let nuke = read_dword(&key, "NukeOnDelete");
        if max_capacity_mb.is_none() && nuke.is_none() {
            return None;
        }
        Some(BinConfig {
            max_capacity_mb,
            nuke_on_delete: nuke == Some(1),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::{BinConfig, FALLBACK_LIMIT, MB, decide, is_unc, precheck};
    use std::path::Path;

    fn cfg(max: u32) -> Option<BinConfig> {
        Some(BinConfig {
            max_capacity_mb: Some(max),
            nuke_on_delete: false,
        })
    }

    #[test]
    fn no_config_means_one_gib() {
        assert!(decide(FALLBACK_LIMIT - 1, None).is_ok());
        assert!(decide(FALLBACK_LIMIT, None).is_err());
        let no_value = Some(BinConfig {
            max_capacity_mb: None,
            nuke_on_delete: false,
        });
        assert!(decide(FALLBACK_LIMIT - 1, no_value).is_ok());
        assert!(decide(FALLBACK_LIMIT, no_value).is_err());
    }

    #[test]
    fn ninety_percent_edge() {
        // 1000 MB bin: the limit is 900 MB exactly.
        let limit = 1000 * MB * 9 / 10;
        assert!(decide(limit - 1, cfg(1000)).is_ok());
        let e = decide(limit, cfg(1000)).unwrap_err();
        assert_eq!(
            e,
            "too big for the Recycle Bin (900 MB, the bin holds 1000 MB)"
        );
        // A bin larger than the fallback allows more than 1 GiB.
        assert!(decide(40_000 * MB, cfg(50_772)).is_ok());
        assert!(decide(50_772 * MB, cfg(50_772)).is_err());
    }

    #[test]
    fn nuke_on_delete_refuses_everything() {
        let off = Some(BinConfig {
            max_capacity_mb: Some(50_000),
            nuke_on_delete: true,
        });
        assert_eq!(
            decide(1, off).unwrap_err(),
            "the Recycle Bin is turned off for this drive"
        );
        let no_max = Some(BinConfig {
            max_capacity_mb: None,
            nuke_on_delete: true,
        });
        assert!(decide(0, no_max).is_err());
    }

    #[test]
    fn unc_paths_use_the_fallback_without_a_lookup() {
        assert!(is_unc(Path::new(r"\\localhost\C$\a.jpg")));
        assert!(is_unc(Path::new(r"\\?\UNC\server\share\a.jpg")));
        assert!(!is_unc(Path::new(r"C:\a.jpg")));
        assert!(!is_unc(Path::new(r"\\?\C:\a.jpg")));
        let mut lookup = |_: &Path| -> Option<BinConfig> { panic!("no lookup for a UNC path") };
        let unc = Path::new(r"\\localhost\C$\pics\a.jpg");
        assert!(precheck(unc, 100 * MB, &mut lookup).is_ok());
        assert!(precheck(unc, FALLBACK_LIMIT, &mut lookup).is_err());
    }

    #[test]
    fn a_local_path_uses_its_volume_config() {
        let mut calls = 0;
        let mut lookup = |_: &Path| {
            calls += 1;
            cfg(1000)
        };
        let p = Path::new(r"C:\pics\a.jpg");
        assert!(precheck(p, 899 * MB, &mut lookup).is_ok());
        assert!(precheck(p, 900 * MB, &mut lookup).is_err());
        assert_eq!(calls, 2);
    }

    #[test]
    fn refuses_at_exactly_90_percent() {
        // A 2000 MB bin: the limit is exactly 1800 MB.
        let limit = 2000 * MB * 9 / 10;
        assert_eq!(limit, 1800 * MB);
        assert!(decide(limit - 1, cfg(2000)).is_ok());
        assert_eq!(
            decide(limit, cfg(2000)).unwrap_err(),
            "too big for the Recycle Bin (1800 MB, the bin holds 2000 MB)"
        );
        // The size in the text is in whole MB, rounded down.
        assert_eq!(
            decide(limit + MB - 1, cfg(2000)).unwrap_err(),
            "too big for the Recycle Bin (1800 MB, the bin holds 2000 MB)"
        );
    }

    #[test]
    fn missing_volume_key_uses_1_gib_fallback() {
        // A removable drive with no `{GUID}` key: the lookup finds nothing.
        let mut lookup = |_: &Path| -> Option<BinConfig> { None };
        let p = Path::new(r"E:\videos\big.mp4");
        assert!(precheck(p, FALLBACK_LIMIT - 1, &mut lookup).is_ok());
        assert_eq!(
            precheck(p, FALLBACK_LIMIT, &mut lookup).unwrap_err(),
            "too big for the Recycle Bin (1024 MB; the bin size cannot be read, so the limit is 1024 MB)"
        );
        assert_eq!(
            precheck(p, 3 * FALLBACK_LIMIT + 5, &mut lookup).unwrap_err(),
            "too big for the Recycle Bin (3072 MB; the bin size cannot be read, so the limit is 1024 MB)"
        );
    }
}
