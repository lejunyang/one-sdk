//! Complete both the manifest scan and the candidate scan before unlinking
//! anything. Neither scan is a lock against concurrent publication.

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

impl Cas {
    /// Remove objects no manifest under any of the supplied roots references.
    pub fn gc_roots(&self, roots: &[&Path]) -> Result<(usize, u64)> {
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
        let store = real_root(&self.root)?;
        let mut live = HashSet::new();
        for root in roots {
            let Some(root) = real_root(root)? else {
                continue;
            };
            if let Some(store) = &store {
                if store.starts_with(&root) || root.starts_with(store) {
                    return Err(Error::other(
                        "refusing store GC: store and manifest roots overlap",
                    ));
                }
            }
            mark(&root, &mut live)?;
        }

        let mut objects = Vec::new();
        if let Some(store) = store {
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

fn lower_hex(name: &str, length: usize) -> bool {
    name.len() == length && name.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

// Keep private names and manifest contents out of diagnostics.
fn scan_error<T>(_: T) -> Error {
    Error::other("refusing store GC: cannot scan a store or manifest directory")
}

fn real_root(path: &Path) -> Result<Option<PathBuf>> {
    // A trailing separator can cause symlink_metadata to follow a link.
    let path: PathBuf = path.components().collect();
    match path.symlink_metadata() {
        Ok(meta) if meta.is_dir() && !dirlink::is_link(&meta) => {
            fs::canonicalize(path).map(Some).map_err(scan_error)
        }
        Ok(_) => Err(Error::other(
            "refusing store GC: expected a real directory root",
        )),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(scan_error(error)),
    }
}

fn mark(root: &Path, live: &mut HashSet<String>) -> Result<()> {
    let corrupt = || Error::other("refusing store GC: unreadable or corrupt manifest");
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
            if entry.file_type().is_dir()
                && dirlink::is_link(&entry.metadata().map_err(scan_error)?)
            {
                walk.skip_current_dir();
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
        if name == manifest::MANIFEST_FILE {
            let install = entry.path().parent().ok_or_else(corrupt)?;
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
    Ok(())
}
