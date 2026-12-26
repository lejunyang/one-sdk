//! Open a materialized CAS link without ever opening its untrusted target.
use std::fs::File;
use std::io;
use std::path::Path;

use super::{dirlink, gc::lower_hex, Cas};

impl Cas {
    /// None means this is not a direct link to a regular store object.
    /// The caller must hash the returned handle before trusting its contents.
    pub(crate) fn open_linked_object(&self, link: &Path, hash: &str) -> io::Result<Option<File>> {
        if !lower_hex(hash, 64) || !self.root().is_absolute() {
            return Ok(None);
        }
        let target = std::fs::read_link(link)?;
        let expected = self.object_path(hash);
        #[cfg(windows)]
        let direct = windows_target_matches(&target, &std::path::absolute(&expected)?);
        #[cfg(not(windows))]
        let direct = target.as_os_str() == expected.as_os_str();
        if !direct {
            return Ok(None);
        }

        // Never reopen the install link. Its destination could have changed.
        // Strip trailing separators and dots so no-follow checks the root itself.
        let file = match open_object(self.root().components().as_path(), hash) {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotADirectory => return Ok(None),
            #[cfg(unix)]
            Err(error) if error.raw_os_error() == Some(libc::ELOOP) => return Ok(None),
            Err(error) => return Err(error),
        };
        let metadata = file.metadata()?;
        Ok((metadata.is_file() && !dirlink::is_link(&metadata)).then_some(file))
    }
}

// Windows normalizes separators in the stored target and may add an extended
// path prefix for long names. Only normalize the trusted, absolute object
// path. The link text must still match exactly, including its last component.
#[cfg(windows)]
fn windows_target_matches(target: &Path, expected: &Path) -> bool {
    let actual = target.as_os_str().as_encoded_bytes();
    let expected = dunce::simplified(expected).as_os_str().as_encoded_bytes();
    actual == expected
        || actual.strip_prefix(br"\\?\") == Some(expected)
        || expected
            .strip_prefix(br"\\")
            .is_some_and(|unc| actual.strip_prefix(br"\\?\UNC\") == Some(unc))
}

// Pin each directory before opening its child. Checking the shard paths and
// then opening the full name would leave a race with a replaced shard.
#[cfg(unix)]
fn open_object(root: &Path, hash: &str) -> io::Result<File> {
    use std::os::fd::{AsRawFd, FromRawFd};
    use std::os::unix::fs::OpenOptionsExt;

    let mut parent = File::options()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
        .open(root)?;
    for component in [&hash[..2], &hash[2..4], hash] {
        let mode = if component == hash {
            libc::O_NONBLOCK
        } else {
            libc::O_DIRECTORY
        };
        let name = std::ffi::CString::new(component).expect("validated hex digest");
        let flags = libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_CLOEXEC | mode;
        // SAFETY: parent and the NUL-terminated component outlive the call.
        // No creation flags are used, so openat needs no mode argument.
        let fd = unsafe { libc::openat(parent.as_raw_fd(), name.as_ptr(), flags) };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: openat returned a fresh, owned descriptor.
        parent = unsafe { File::from_raw_fd(fd) };
    }
    Ok(parent)
}

#[cfg(windows)]
fn open_object(root: &Path, hash: &str) -> io::Result<File> {
    use std::os::windows::fs::OpenOptionsExt;
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_READ, FILE_SHARE_WRITE,
    };

    // Deny delete sharing until the object is open, so an inspected directory
    // cannot be renamed out of the way. Reject junctions as well as symlinks.
    let mut directories = Vec::new();
    let mut path = root.to_path_buf();
    for component in [&hash[..2], &hash[2..4], hash] {
        let dir = File::options()
            .access_mode(0)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
            .open(&path)?;
        let metadata = dir.metadata()?;
        if !metadata.is_dir() || dirlink::is_link(&metadata) {
            return Err(io::ErrorKind::NotADirectory.into());
        }
        directories.push(dir);
        path.push(component);
    }
    File::options()
        .read(true)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn open_pins_real_store_directories() {
        let temp = tempfile::tempdir().unwrap();
        let store = Cas::new(temp.path().join("store"));
        let hash = blake3::hash(b"payload").to_hex().to_string();
        let object = store.object_path(&hash);
        std::fs::create_dir_all(object.parent().unwrap()).unwrap();
        std::fs::write(&object, b"payload").unwrap();
        let file = open_object(store.root(), &hash).unwrap();
        assert_eq!(std::io::read_to_string(file).unwrap(), "payload");

        let shard = object.parent().unwrap();
        let moved = temp.path().join("moved");
        std::fs::rename(shard, &moved).unwrap();
        dirlink::create(&moved, shard).unwrap();
        assert!(open_object(store.root(), &hash).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn a_trailing_separator_cannot_hide_a_link_at_the_store_root() {
        let temp = tempfile::tempdir().unwrap();
        let store = Cas::new(temp.path().join("store/"));
        let hash = blake3::hash(b"payload").to_hex().to_string();
        let object = store.object_path(&hash);
        std::fs::create_dir_all(object.parent().unwrap()).unwrap();
        std::fs::write(&object, b"payload").unwrap();
        let link = temp.path().join("tool");
        std::os::unix::fs::symlink(&object, &link).unwrap();
        assert!(store.open_linked_object(&link, &hash).unwrap().is_some());
        let moved = temp.path().join("moved");
        let root = temp.path().join("store");
        std::fs::rename(&root, &moved).unwrap();
        dirlink::create(&moved, &root).unwrap();
        assert!(store.open_linked_object(&link, &hash).unwrap().is_none());
    }

    #[cfg(windows)]
    #[test]
    fn windows_link_targets_use_native_separators_and_long_path_prefixes() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("store");
        let forward = std::path::PathBuf::from(root.to_string_lossy().replace('\\', "/"));
        let long = root.join("ab".repeat(60)).join("cd".repeat(60));
        let long_forward = std::path::PathBuf::from(long.to_string_lossy().replace('\\', "/"));
        for (index, configured) in [forward, long, long_forward].into_iter().enumerate() {
            let store = Cas::new(configured);
            let hash = blake3::hash(b"payload").to_hex().to_string();
            let object = store.object_path(&hash);
            std::fs::create_dir_all(object.parent().unwrap()).unwrap();
            std::fs::write(&object, b"payload").unwrap();
            let link = temp.path().join(format!("tool-{index}"));
            match store.materialize_object(&hash, &link, crate::store::link::LinkMode::Symlink) {
                Ok(()) => {}
                // Only the first link can establish that this account lacks
                // symlink privilege. A failure on a later long path must fail.
                Err(crate::error::Error::Io { path, source })
                    if index == 0 && path == link && source.raw_os_error() == Some(1314) =>
                {
                    return;
                }
                Err(e) => panic!("could not materialize case {index}: {e}"),
            }
            assert_eq!(std::fs::read(&link).unwrap(), b"payload");
            let file = store.open_linked_object(&link, &hash).unwrap().unwrap();
            assert_eq!(std::io::read_to_string(file).unwrap(), "payload");
            let other = blake3::hash(b"other").to_hex().to_string();
            assert!(store.open_linked_object(&link, &other).unwrap().is_none());
        }
    }
}
