//! Complete both the manifest scan and the candidate scan before unlinking
//! anything. Publication holds a shared lock until its manifest is visible.
//! Collection takes the exclusive lock before scanning, preview takes none.

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

use walkdir::WalkDir;

use super::{dirlink, manifest, Cas, Manifest};
use crate::error::{Error, Result};
use crate::model::{SnapshotManifest, MODEL_MANIFEST_FILE};

/// A snapshot of an unreferenced object's identity and logical length.
pub struct GcCandidate {
    pub hash: String,
    pub bytes: u64,
}

// Always acquired last, after any registry, download, version or snapshot
// lock. Keep this file in place: unlinking it would split concurrent lockers
// across two inodes. Drop the handle at the end of the synchronous operation.
const LOCK_FILE: &str = ".osdk-gc.lock";

enum Access {
    Publish,
    Collect,
}

fn lock_store(root: &Path, access: Access) -> Result<fs::File> {
    let failed = || Error::other("cannot lock CAS for publication or cleanup");
    let path = root.join(LOCK_FILE);
    match path.symlink_metadata() {
        Ok(meta) if !meta.is_file() || dirlink::is_link(&meta) => return Err(failed()),
        Err(err) if err.kind() != std::io::ErrorKind::NotFound => return Err(failed()),
        _ => {}
    }
    let mut options = fs::OpenOptions::new();
    options.read(true).write(true).create(true).truncate(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options.custom_flags(windows_sys::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT);
    }
    let file = options.open(path).map_err(|_| failed())?;
    let meta = file.metadata().map_err(|_| failed())?;
    if !meta.is_file() || dirlink::is_link(&meta) {
        return Err(failed());
    }
    let attempt = match access {
        Access::Publish => file.try_lock_shared(),
        Access::Collect => file.try_lock(),
    };
    match attempt {
        Ok(()) => {}
        Err(fs::TryLockError::WouldBlock) => {
            tracing::debug!("waiting for CAS lock");
            match access {
                Access::Publish => file.lock_shared(),
                Access::Collect => file.lock(),
            }
            .map_err(|_| failed())?;
        }
        Err(fs::TryLockError::Error(_)) => return Err(failed()),
    }
    Ok(file)
}

impl Cas {
    pub(crate) fn begin_publication(&self) -> Result<fs::File> {
        super::create_dir_all(self.root())?;
        // Existing installs may use an alias for the store. Publish through
        // the same lock as its real path, but keep GC strict about roots.
        let root = fs::canonicalize(self.root()).map_err(|error| Error::io(self.root(), error))?;
        lock_store(&root, Access::Publish)
    }

    /// Remove objects no manifest under any of the supplied roots references.
    pub fn gc_roots(&self, roots: &[&Path]) -> Result<(usize, u64)> {
        let (store, exists) = real_root(self.root())?;
        // Reject overlapping roots before creating lock metadata. Resolve the
        // roots again under the lock: a first install can create a new tree.
        validate_roots(&store, roots)?;
        if !exists {
            // Validate existing manifests just as a preview would, but never
            // sweep a store created concurrently without holding its lock.
            self.gc_candidates(roots)?;
            return Ok((0, 0));
        }
        let _guard = lock_store(&store, Access::Collect)?;
        let objects = self.gc_candidates(roots)?;
        let mut bytes = 0;
        for object in &objects {
            let path = self.object_path(&object.hash);
            // A shard may have been replaced since the scan. Do not follow
            // directory links into another tree when applying the plan.
            for dir in path.ancestors().skip(1).take(3) {
                let meta = dir.symlink_metadata().map_err(scan_error)?;
                if !meta.is_dir() || dirlink::is_link(&meta) {
                    return Err(Error::other("refusing store GC: store directory changed"));
                }
            }
            fs::remove_file(path).map_err(|_| Error::other("could not remove a store object"))?;
            bytes += object.bytes;
        }
        Ok((objects.len(), bytes))
    }

    /// Inspect the same objects as `gc_roots` without changing any files.
    /// Execution always rescans rather than accepting a stale preview.
    pub fn gc_candidates(&self, roots: &[&Path]) -> Result<Vec<GcCandidate>> {
        let (store, exists) = real_root(&self.root)?;
        let mut live = HashSet::new();
        for (root, configured) in validate_roots(&store, roots)? {
            mark(&root, configured, &mut live)?;
        }

        let mut objects = Vec::new();
        if exists {
            let cas = Cas::new(store);
            let mut walk = WalkDir::new(cas.root())
                .follow_root_links(false)
                .min_depth(1)
                .max_depth(3)
                .into_iter();
            while let Some(entry) = walk.next() {
                let entry = entry.map_err(scan_error)?;
                let name = entry.file_name().to_str().unwrap_or_default();
                if entry.file_type().is_dir() {
                    if !lower_hex(name, 2)
                        || dirlink::is_link(&entry.metadata().map_err(scan_error)?)
                    {
                        walk.skip_current_dir();
                    }
                } else if entry.file_type().is_file()
                    && lower_hex(name, 64)
                    && entry.path() == cas.object_path(name)
                    && !live.contains(name)
                {
                    let meta = entry.metadata().map_err(scan_error)?;
                    if meta.is_file() && !dirlink::is_link(&meta) {
                        objects.push(GcCandidate {
                            hash: name.to_string(),
                            bytes: meta.len(),
                        });
                    }
                }
            }
        }
        Ok(objects)
    }
}

fn validate_roots<'a>(store: &Path, roots: &[&'a Path]) -> Result<Vec<(PathBuf, &'a Path)>> {
    if roots.is_empty() {
        return Err(Error::other("refusing store GC: no manifest roots"));
    }
    let mut present = Vec::new();
    for &configured in roots {
        let (root, exists) = real_root(configured)?;
        if store.starts_with(&root) || root.starts_with(store) {
            return Err(Error::other(
                "refusing store GC: store and manifest roots overlap",
            ));
        }
        if exists {
            present.push((root, configured));
        }
    }
    Ok(present)
}

pub(super) fn lower_hex(name: &str, length: usize) -> bool {
    name.len() == length && name.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

// Keep private names and manifest contents out of diagnostics.
fn scan_error<T>(_: T) -> Error {
    Error::other("refusing store GC: cannot scan a store or manifest directory")
}

// A missing leaf is normal on a fresh machine. Resolve its existing parent
// before comparing roots. A broken ancestor or unresolved `..` must not turn
// an inaccessible reference tree into an empty one.
fn real_root(path: &Path) -> Result<(PathBuf, bool)> {
    let path = std::path::absolute(path).map_err(scan_error)?;
    // Drop trailing separators so symlink_metadata inspects the root itself.
    let path: PathBuf = path.components().collect();
    for ancestor in path.ancestors() {
        let exists = ancestor == path;
        match ancestor.symlink_metadata() {
            Ok(meta) if exists && dirlink::is_link(&meta) => break,
            Ok(_) => {
                let resolved = fs::canonicalize(ancestor).map_err(scan_error)?;
                if !resolved.metadata().map_err(scan_error)?.is_dir() {
                    break;
                }
                let suffix = path.strip_prefix(ancestor).map_err(scan_error)?;
                return Ok((resolved.join(suffix), exists));
            }
            Err(error)
                if error.kind() == std::io::ErrorKind::NotFound
                    && ancestor.file_name().is_some() => {}
            Err(error) => return Err(scan_error(error)),
        }
    }
    Err(Error::other(
        "refusing store GC: expected a real directory root",
    ))
}

// A native manifest refresh may record a symlink instead of its original
// hash. Protect the target by its CAS suffix, without following the link.
fn mark_link_target(target: &Path, live: &mut HashSet<String>) {
    if let Some(hash) = target.file_name().and_then(|name| name.to_str()) {
        if lower_hex(hash, 64) && target.ends_with(Cas::new("").object_path(hash)) {
            live.insert(hash.to_string());
        }
    }
}

fn mark(root: &Path, configured: &Path, live: &mut HashSet<String>) -> Result<()> {
    let corrupt = || Error::other("refusing store GC: unreadable or corrupt manifest");
    let mut owners = HashSet::new();
    let mut link_parents = HashSet::new();
    let mut walk = WalkDir::new(root).follow_root_links(false).into_iter();
    while let Some(entry) = walk.next() {
        let entry = entry.map_err(scan_error)?;
        let name = entry.file_name();
        // SDKs and skills can ship arbitrary files named .osdk-model.json.
        // Only <models>/<name>/snapshots/<key>/ owns snapshot metadata.
        let model_manifest = name == MODEL_MANIFEST_FILE
            && root.ends_with("models")
            && entry.depth() == 4
            && entry
                .path()
                .ancestors()
                .nth(2)
                .is_some_and(|path| path.ends_with("snapshots"));
        if name != manifest::MANIFEST_FILE && !model_manifest {
            // A junction on Windows need not have a symlink file type.
            let ty = entry.file_type();
            if ty.is_symlink()
                || (ty.is_dir() && dirlink::is_link(&entry.metadata().map_err(scan_error)?))
            {
                if ty.is_dir() {
                    walk.skip_current_dir();
                }
                if root.ends_with("models") && entry.depth() == 2 && name == "current" {
                    continue;
                }
                let path = entry.path();
                let parent = path.parent().ok_or_else(corrupt)?;
                let target = fs::read_link(path).map_err(scan_error)?;
                mark_link_target(&target, live);
                // Internal aliases (e.g. the Android SDK projection) point
                // back into the tree already being scanned.
                let target = parent.join(target);
                // Match either spelling: a platform alias above the
                // configured root (e.g. /var) may survive in the target.
                let internal = [root, configured].into_iter().any(|base| {
                    dunce::simplified(&target)
                        .strip_prefix(dunce::simplified(base))
                        .is_ok_and(|suffix| {
                            suffix
                                .components()
                                .all(|part| matches!(part, std::path::Component::Normal(_)))
                        })
                });
                if !internal {
                    link_parents.insert(parent.to_path_buf());
                }
            }
            continue;
        }
        if !entry.file_type().is_file() || dirlink::is_link(&entry.metadata().map_err(scan_error)?)
        {
            return Err(corrupt());
        }
        let mut record = |hash: &str| {
            if !lower_hex(hash, 64) {
                return Err(corrupt());
            }
            live.insert(hash.to_owned());
            Ok(())
        };
        let install = entry.path().parent().ok_or_else(corrupt)?;
        owners.insert(install.to_path_buf());
        if name == manifest::MANIFEST_FILE {
            let manifest = Manifest::load(install).map_err(|_| corrupt())?;
            for hash in manifest.referenced_hashes() {
                record(hash)?;
            }
        } else {
            let bytes = fs::read(entry.path()).map_err(|_| corrupt())?;
            let model: SnapshotManifest = serde_json::from_slice(&bytes).map_err(|_| corrupt())?;
            for file in model.files {
                record(&file.cas_hash)?;
            }
        }
    }
    // Order on disk is arbitrary. Only after all manifests are known can
    // we distinguish payload links from a link hiding an entire install.
    for parent in link_parents {
        if !parent.ancestors().any(|dir| owners.contains(dir)) {
            return Err(Error::other(
                "refusing store GC: a link may hide a manifest",
            ));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn publications_share_one_lock_across_store_aliases() {
        let temp = tempfile::tempdir().unwrap();
        let cas = Cas::new(temp.path().join("store"));
        let alias = temp.path().join("alias");
        let publication = cas.begin_publication().unwrap();
        dirlink::create(cas.root(), &alias).unwrap();
        let second = fs::File::open(alias.join(LOCK_FILE)).unwrap();
        second.try_lock_shared().unwrap();
        let other = Cas::new(&alias).begin_publication().unwrap();
        drop(publication);
        drop(second);
        let probe = fs::File::options()
            .read(true)
            .write(true)
            .open(cas.root().join(LOCK_FILE))
            .unwrap();
        assert!(matches!(
            probe.try_lock(),
            Err(fs::TryLockError::WouldBlock)
        ));
        drop(other);
        probe.try_lock().unwrap();
    }

    #[test]
    fn preview_never_creates_a_lock_and_gc_rejects_a_link_in_its_place() {
        let temp = tempfile::tempdir().unwrap();
        let cas = Cas::new(temp.path().join("store"));
        let installs = temp.path().join("installs");
        let lock = cas.root().join(LOCK_FILE);
        fs::create_dir(cas.root()).unwrap();
        assert!(cas.gc_candidates(&[&installs]).unwrap().is_empty());
        assert!(!lock.exists());
        fs::create_dir(&installs).unwrap();
        dirlink::create(&installs, &lock).unwrap();
        assert!(cas.gc(&installs).is_err());
        assert!(cas.begin_publication().is_err());
        assert!(dirlink::exists(&lock));
    }
}
