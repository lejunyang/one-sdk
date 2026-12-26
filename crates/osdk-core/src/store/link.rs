//! Link-mode selection: how a file from the content-addressed store is
//! materialized into an install directory.
//!
//! Priority: an explicit mode is honored (with graceful fallback on error);
//! otherwise `Auto` picks the fastest same-filesystem option (hardlink, then
//! reflink), and falls back to copy across filesystems. We never auto-select
//! symlink: it breaks on Windows without privilege and confuses tools that
//! `realpath` their own executable.

use std::fmt;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::error::{Error, Result};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum LinkMode {
    /// Same-fs hardlink first, else reflink, else copy.
    #[default]
    Auto,
    /// `std::fs::hard_link` (fastest, zero extra space, same-fs only).
    Hardlink,
    /// Copy-on-write clone via `reflink-copy` (falls back to copy).
    Reflink,
    /// Plain byte copy (always works, uses full space).
    Copy,
    /// Symlink into the store (space-free but fragile; opt-in only).
    Symlink,
}

impl fmt::Display for LinkMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let s = match self {
            LinkMode::Auto => "auto",
            LinkMode::Hardlink => "hardlink",
            LinkMode::Reflink => "reflink",
            LinkMode::Copy => "copy",
            LinkMode::Symlink => "symlink",
        };
        f.write_str(s)
    }
}

impl std::str::FromStr for LinkMode {
    type Err = Error;
    fn from_str(s: &str) -> Result<Self> {
        Ok(match s.to_ascii_lowercase().as_str() {
            "auto" => LinkMode::Auto,
            "hardlink" | "hard" => LinkMode::Hardlink,
            "reflink" | "clone" | "cow" => LinkMode::Reflink,
            "copy" => LinkMode::Copy,
            "symlink" | "sym" => LinkMode::Symlink,
            other => return Err(Error::config(format!("unknown link mode `{other}`"))),
        })
    }
}

/// Whether two paths live on the same filesystem (device id compare on Unix).
/// On Windows we compare the volume prefix as a best-effort heuristic.
pub fn same_filesystem(a: &Path, b: &Path) -> bool {
    // Compare the nearest existing ancestors so this works before the target
    // file is created.
    let ea = nearest_existing(a);
    let eb = nearest_existing(b);
    match (ea, eb) {
        (Some(pa), Some(pb)) => same_device(&pa, &pb),
        _ => false,
    }
}

fn nearest_existing(p: &Path) -> Option<std::path::PathBuf> {
    let mut cur = Some(p);
    while let Some(c) = cur {
        if c.exists() {
            return Some(c.to_path_buf());
        }
        cur = c.parent();
    }
    None
}

#[cfg(unix)]
fn same_device(a: &Path, b: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    match (std::fs::metadata(a), std::fs::metadata(b)) {
        (Ok(ma), Ok(mb)) => ma.dev() == mb.dev(),
        _ => false,
    }
}

#[cfg(windows)]
fn same_device(a: &Path, b: &Path) -> bool {
    fn volume(p: &Path) -> Option<Vec<u16>> {
        use std::os::windows::ffi::OsStrExt;
        use windows_sys::Win32::Storage::FileSystem::GetVolumePathNameW;

        let path = p
            .canonicalize()
            .unwrap_or_else(|_| p.to_path_buf())
            .as_os_str()
            .encode_wide()
            .chain(std::iter::once(0))
            .collect::<Vec<_>>();
        let mut volume = vec![0u16; 32_768];
        let ok = unsafe {
            GetVolumePathNameW(
                path.as_ptr(),
                volume.as_mut_ptr(),
                u32::try_from(volume.len()).ok()?,
            )
        };
        if ok == 0 {
            return None;
        }
        let length = volume.iter().position(|character| *character == 0)?;
        volume.truncate(length);
        Some(volume)
    }
    match (volume(a), volume(b)) {
        (Some(x), Some(y)) => x == y,
        _ => false,
    }
}

/// Materialize `src` (a store blob) at `dst` using the requested mode.
///
/// `Auto` resolves to hardlink/reflink/copy based on same-fs detection, with
/// automatic fallback if a chosen primitive is unsupported by the filesystem.
/// Returns the mode actually used.
pub fn materialize(src: &Path, dst: &Path, mode: LinkMode) -> Result<LinkMode> {
    if let Some(parent) = dst.parent() {
        std::fs::create_dir_all(parent).map_err(|e| Error::io(parent, e))?;
    }
    // Overwrite any stale target.
    if dst.exists() || dst.symlink_metadata().is_ok() {
        let _ = std::fs::remove_file(dst);
    }

    materialize_new(src, dst, mode)
}

/// The caller has prepared the parent and cleared any previous entry.
pub(super) fn materialize_new(src: &Path, dst: &Path, mode: LinkMode) -> Result<LinkMode> {
    match mode {
        LinkMode::Auto => {
            let same_fs = same_filesystem(src, dst);
            if same_fs {
                if try_hardlink(src, dst).is_ok() {
                    return Ok(LinkMode::Hardlink);
                }
                if try_reflink(src, dst)? {
                    return Ok(LinkMode::Reflink);
                }
            } else if try_reflink(src, dst)? {
                // Some filesystems support reflink across subvolumes.
                return Ok(LinkMode::Reflink);
            }
            copy(src, dst)?;
            Ok(LinkMode::Copy)
        }
        LinkMode::Hardlink => {
            if try_hardlink(src, dst).is_ok() {
                Ok(LinkMode::Hardlink)
            } else {
                // graceful fallback
                copy(src, dst)?;
                Ok(LinkMode::Copy)
            }
        }
        LinkMode::Reflink => {
            if try_reflink(src, dst)? {
                Ok(LinkMode::Reflink)
            } else {
                copy(src, dst)?;
                Ok(LinkMode::Copy)
            }
        }
        LinkMode::Copy => {
            copy(src, dst)?;
            Ok(LinkMode::Copy)
        }
        LinkMode::Symlink => {
            symlink_file(src, dst)?;
            Ok(LinkMode::Symlink)
        }
    }
}

fn try_hardlink(src: &Path, dst: &Path) -> std::io::Result<()> {
    std::fs::hard_link(src, dst)
}

/// Returns Ok(true) if reflink succeeded, Ok(false) if unsupported (caller
/// should fall back). Propagates only unexpected IO errors.
fn try_reflink(src: &Path, dst: &Path) -> Result<bool> {
    match reflink_copy::reflink(src, dst) {
        Ok(()) => Ok(true),
        Err(e) if is_unsupported(&e) => Ok(false),
        Err(e) => Err(Error::io(dst, e)),
    }
}

fn is_unsupported(e: &std::io::Error) -> bool {
    use std::io::ErrorKind::*;
    if matches!(e.kind(), Unsupported | InvalidInput) {
        return true;
    }
    #[cfg(windows)]
    {
        use windows_sys::Win32::Foundation::{ERROR_INVALID_FUNCTION, ERROR_NOT_SUPPORTED};
        // A volume without block cloning can reject a reflink-copy control
        // request with either code, as a Win32 error or HRESULT_FROM_WIN32.
        const HRESULT_INVALID_FUNCTION: u32 = 0x8007_0000 | ERROR_INVALID_FUNCTION;
        const HRESULT_NOT_SUPPORTED: u32 = 0x8007_0000 | ERROR_NOT_SUPPORTED;
        matches!(
            e.raw_os_error().map(|code| code as u32),
            Some(
                ERROR_INVALID_FUNCTION
                    | HRESULT_INVALID_FUNCTION
                    | ERROR_NOT_SUPPORTED
                    | HRESULT_NOT_SUPPORTED
            )
        )
    }
    #[cfg(not(windows))]
    {
        // EXDEV, EOPNOTSUPP and ENOSYS can surface as Other.
        matches!(e.raw_os_error(), Some(18 | 95 | 38))
    }
}

fn copy(src: &Path, dst: &Path) -> Result<()> {
    std::fs::copy(src, dst).map_err(|e| Error::io(dst, e))?;
    Ok(())
}

#[cfg(unix)]
fn symlink_file(src: &Path, dst: &Path) -> Result<()> {
    std::os::unix::fs::symlink(src, dst).map_err(|e| Error::io(dst, e))
}

#[cfg(windows)]
fn symlink_file(src: &Path, dst: &Path) -> Result<()> {
    let target = windows_symlink_target(src).map_err(|e| Error::io(src, e))?;
    std::os::windows::fs::symlink_file(target, dst).map_err(|e| Error::io(dst, e))
}

// Rust passes the target to CreateSymbolicLinkW verbatim. Normalize separators
// before adding an extended prefix, without resolving any links in the store.
#[cfg(windows)]
fn windows_symlink_target(src: &Path) -> std::io::Result<std::path::PathBuf> {
    use std::ffi::OsString;
    use std::os::windows::ffi::{OsStrExt, OsStringExt};
    use std::path::{Component, Prefix};
    use windows_sys::Win32::Foundation::MAX_PATH;

    // A relative target is interpreted from the link's parent.
    if !src.is_absolute() {
        return Ok(src.to_owned());
    }
    let target = std::path::absolute(src)?;
    let Some(Component::Prefix(prefix)) = target.components().next() else {
        return Ok(target);
    };
    let (start, skip) = match prefix.kind() {
        Prefix::Disk(_) => (r"\\?\", 0),
        Prefix::UNC(..) => (r"\\?\UNC\", 2),
        _ => return Ok(target),
    };
    let wide: Vec<_> = target.as_os_str().encode_wide().collect();
    if wide.len() < MAX_PATH as usize {
        return Ok(target);
    }
    let mut extended = OsString::from(start);
    extended.push(OsString::from_wide(&wide[skip..]));
    Ok(extended.into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn write(p: &Path, b: &[u8]) {
        let mut f = std::fs::File::create(p).unwrap();
        f.write_all(b).unwrap();
    }

    #[test]
    fn same_fs_within_tempdir() {
        let td = tempfile::tempdir().unwrap();
        let a = td.path().join("a");
        let b = td.path().join("sub/b");
        std::fs::create_dir_all(b.parent().unwrap()).unwrap();
        write(&a, b"x");
        // both under same tempdir ⇒ same device
        assert!(same_filesystem(&a, &b));
    }

    #[test]
    fn auto_materialize_hardlinks_same_fs() {
        let td = tempfile::tempdir().unwrap();
        let src = td.path().join("blob");
        write(&src, b"hello");
        let dst = td.path().join("out/file");
        let used = materialize(&src, &dst, LinkMode::Auto).unwrap();
        // same tempdir ⇒ hardlink expected
        assert_eq!(used, LinkMode::Hardlink);
        assert_eq!(std::fs::read(&dst).unwrap(), b"hello");
    }

    #[test]
    fn copy_mode_duplicates_content() {
        let td = tempfile::tempdir().unwrap();
        let src = td.path().join("blob");
        write(&src, b"data");
        let dst = td.path().join("copy");
        let used = materialize(&src, &dst, LinkMode::Copy).unwrap();
        assert_eq!(used, LinkMode::Copy);
        assert_eq!(std::fs::read(&dst).unwrap(), b"data");
    }

    #[cfg(windows)]
    #[test]
    fn windows_symlink_targets_are_native_before_creation() {
        for (input, expected) in [
            ("C:/store/file", r"C:\store\file"),
            (r"..\file", r"..\file"),
            (r"\\?\C:\store\file", r"\\?\C:\store\file"),
        ] {
            assert_eq!(
                windows_symlink_target(Path::new(input))
                    .unwrap()
                    .as_os_str(),
                expected
            );
        }
        let tail = "path/".repeat(60) + "file";
        for (base, expected) in [
            ("C:/", r"\\?\C:\"),
            ("//server/share/", r"\\?\UNC\server\share\"),
        ] {
            let target = windows_symlink_target(Path::new(&format!("{base}{tail}"))).unwrap();
            let expected = format!("{expected}{}", tail.replace('/', r"\"));
            assert_eq!(target.as_os_str(), std::ffi::OsStr::new(&expected));
        }
    }

    #[cfg(windows)]
    #[test]
    fn windows_reflink_fallback_checks_the_entire_error_code() {
        let unsupported =
            |code: u32| is_unsupported(&std::io::Error::from_raw_os_error(code as i32));
        for code in [1, 0x8007_0001, 50, 0x8007_0032] {
            assert!(unsupported(code), "{code:#x}");
        }
        // Missing file, access denied, sharing violation, disk full, existing
        // file, unrelated Unix errnos and another facility with the same low bits.
        for code in [2, 5, 32, 80, 112, 183, 18, 38, 95] {
            assert!(!unsupported(code), "{code:#x}");
            assert!(!unsupported(0x8007_0000 | code), "{code:#x}");
        }
        for code in [0x8004_0001, 0x0007_0001, 0x8004_0032, 0x0007_0032] {
            assert!(!unsupported(code), "{code:#x}");
        }
    }

    #[test]
    fn explicit_reflink_materializes_an_independent_file() {
        let td = tempfile::tempdir().unwrap();
        let src = td.path().join("source");
        let dst = td.path().join("destination");
        write(&src, b"original");
        // The temporary volume may support cloning. Use a separate file on
        // that volume to check which mode materialize should report.
        let probe = td.path().join("probe");
        let expected = match reflink_copy::reflink(&src, &probe) {
            Ok(()) => {
                std::fs::remove_file(&probe).unwrap();
                LinkMode::Reflink
            }
            Err(e) if is_unsupported(&e) => LinkMode::Copy,
            Err(e) => {
                let Err(Error::Io { source, .. }) = materialize(&src, &dst, LinkMode::Reflink)
                else {
                    panic!("unexpected clone error must propagate: {e}");
                };
                assert_eq!(source.raw_os_error(), e.raw_os_error());
                assert!(!dst.exists());
                return;
            }
        };

        assert_eq!(
            materialize(&src, &dst, LinkMode::Reflink).unwrap(),
            expected
        );
        assert_eq!(std::fs::read(&dst).unwrap(), b"original");
        write(&dst, b"edited");
        assert_eq!(std::fs::read(&src).unwrap(), b"original");
        assert_eq!(std::fs::read_dir(td.path()).unwrap().count(), 2);
    }

    #[cfg(windows)]
    #[test]
    fn windows_reflink_preserves_an_existing_destination() {
        let td = tempfile::tempdir().unwrap();
        let src = td.path().join("source");
        let dst = td.path().join("destination");
        write(&src, b"original");
        write(&dst, b"keep");
        let Err(Error::Io { source, .. }) = try_reflink(&src, &dst) else {
            panic!("an existing file must prevent the copy fallback");
        };
        assert_eq!(source.kind(), std::io::ErrorKind::AlreadyExists);
        assert_eq!(std::fs::read(&dst).unwrap(), b"keep");
    }

    #[cfg(windows)]
    #[test]
    fn windows_volume_detection_uses_actual_volume_root() {
        let temporary = tempfile::tempdir().unwrap();
        let source = temporary.path().join("source");
        let destination = temporary.path().join("nested/destination");
        std::fs::create_dir_all(destination.parent().unwrap()).unwrap();
        write(&source, b"volume");

        assert!(same_filesystem(&source, &destination));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn auto_mode_falls_back_across_filesystems() {
        let source_root = tempfile::tempdir().unwrap();
        let Some(shared_memory) = std::path::Path::new("/dev/shm")
            .is_dir()
            .then(|| tempfile::tempdir_in("/dev/shm").ok())
            .flatten()
        else {
            return;
        };
        let source = source_root.path().join("source");
        let destination = shared_memory.path().join("destination");
        std::fs::write(&source, b"cross-filesystem").unwrap();
        if same_filesystem(source_root.path(), shared_memory.path()) {
            return;
        }

        materialize(&source, &destination, LinkMode::Auto).unwrap();
        assert_eq!(std::fs::read(destination).unwrap(), b"cross-filesystem");
    }

    #[test]
    fn parse_link_mode() {
        assert_eq!("auto".parse::<LinkMode>().unwrap(), LinkMode::Auto);
        assert_eq!("hard".parse::<LinkMode>().unwrap(), LinkMode::Hardlink);
        assert_eq!("cow".parse::<LinkMode>().unwrap(), LinkMode::Reflink);
        assert!("bogus".parse::<LinkMode>().is_err());
    }
}
