//! A CAS key describes bytes, not Unix permissions. Publish without replacing
//! a concurrent winner, then share its inode only for matching permissions.

use std::fs;
use std::io;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::Path;

use tempfile::{NamedTempFile, TempPath};

use super::{hash_file, link::materialize_new, LinkMode};
use crate::error::{Error, Result};

/// Both direct ingestion and preserved downloads must race on the same
/// no-replace operation. Only a complete file can acquire the final name.
pub(super) fn publish(src: &Path, object: &Path, hash: &str, preserve: bool) -> Result<bool> {
    if !preserve {
        // Keep the same-volume move fast path. The input still belongs to the
        // caller if the move fails (including a cross-device move).
        let mut input = TempPath::try_from_path(src).map_err(|error| Error::io(src, error))?;
        input.disable_cleanup(true);
        match input.persist_noclobber(object) {
            Ok(()) => return Ok(true),
            Err(e) if e.error.kind() == io::ErrorKind::AlreadyExists => {
                return verify_winner(object, hash);
            }
            Err(_) => {}
        }
    }

    // Separate temporary files even for simultaneous imports in one process.
    let parent = object.parent().expect("CAS object has a shard directory");
    let temp = NamedTempFile::new_in(parent).map_err(|e| Error::io(parent, e))?;
    fs::copy(src, temp.path()).map_err(|e| Error::io(src, e))?;
    match temp.into_temp_path().persist_noclobber(object) {
        Ok(_) => Ok(true),
        Err(e) if e.error.kind() == io::ErrorKind::AlreadyExists => verify_winner(object, hash),
        Err(e) => Err(Error::io(object, e.error)),
    }
}

fn verify_winner(object: &Path, hash: &str) -> Result<bool> {
    if object
        .symlink_metadata()
        .map_err(|e| Error::io(object, e))?
        .is_file()
        && hash_file(object)? == hash
    {
        Ok(false)
    } else {
        Err(Error::other(format!(
            "invalid concurrent CAS object {hash}"
        )))
    }
}

pub(super) fn file_mode(path: &Path) -> Result<u32> {
    let metadata = path.symlink_metadata().map_err(|e| Error::io(path, e))?;
    if !metadata.is_file() {
        return Err(Error::other("expected a regular file during CAS ingestion"));
    }
    Ok(metadata.mode())
}

pub(super) fn materialize_entry(
    object: &Path,
    dst: &Path,
    mode: LinkMode,
    expected: u32,
) -> Result<()> {
    if file_mode(object)? == expected {
        // A copy fallback would write through the old link if unlink failed.
        // The tree walker has already created the containing directory.
        match fs::remove_file(dst) {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(Error::io(dst, e)),
        }
        // Even a redundant chmod would touch the shared object's ctime.
        return materialize_new(object, dst, mode).map(|_| ());
    }

    // Change permissions only through a private descriptor. In particular do
    // not chmod an existing destination or follow a stale destination symlink.
    let parent = dst.parent().expect("install file has a parent");
    let mut temp = NamedTempFile::new_in(parent).map_err(|e| Error::io(parent, e))?;
    let mut source = fs::File::open(object).map_err(|e| Error::io(object, e))?;
    io::copy(&mut source, temp.as_file_mut()).map_err(|e| Error::io(dst, e))?;
    temp.as_file()
        .set_permissions(fs::Permissions::from_mode(expected))
        .map_err(|e| Error::io(dst, e))?;
    temp.into_temp_path()
        .persist(dst)
        .map_err(|e| Error::io(dst, e.error))?;
    Ok(())
}

/// Only damaged objects need a lock. Keep the previous ordinary mode for
/// existing symlinks, without writing to any hardlinked install.
pub(super) fn repair(src: &Path, object: &Path, hash: &str) -> Result<bool> {
    use std::os::unix::fs::OpenOptionsExt;

    let old = fs::File::options()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(object)
        .map_err(|e| Error::io(object, e))?;
    let original = old.metadata().map_err(|e| Error::io(object, e))?;
    if !original.is_file() {
        return Err(Error::other("cannot repair a non-regular CAS object"));
    }
    old.lock().map_err(|e| Error::io(object, e))?;
    let current = object
        .symlink_metadata()
        .map_err(|e| Error::io(object, e))?;
    if (current.dev(), current.ino()) != (original.dev(), original.ino()) {
        return verify_winner(object, hash);
    }
    if hash_file(object)? == hash {
        return Ok(false);
    }

    let bits = current.mode() & 0o777;
    let parent = object.parent().expect("CAS object has a shard directory");
    let mut tmp = NamedTempFile::new_in(parent).map_err(|e| Error::io(parent, e))?;
    let created = tmp.as_file().metadata().map_err(|e| Error::io(parent, e))?;
    if (created.uid(), created.gid()) != (current.uid(), current.gid())
        || bits & !file_mode(src)? & 0o666 != 0
    {
        return Err(Error::other(format!(
            "cannot safely preserve permissions while repairing CAS object {hash}"
        )));
    }
    let mut source = fs::File::open(src).map_err(|e| Error::io(src, e))?;
    io::copy(&mut source, tmp.as_file_mut()).map_err(|e| Error::io(object, e))?;
    if hash_file(tmp.path())? != hash {
        return Err(Error::other("CAS repair source changed during copying"));
    }
    tmp.as_file()
        .set_permissions(fs::Permissions::from_mode(bits))
        .map_err(|e| Error::io(object, e))?;
    tmp.into_temp_path()
        .persist(object)
        .map_err(|e| Error::io(object, e.error))?;
    Ok(true)
}
