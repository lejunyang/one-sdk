//! Content-addressed store (CAS): the dedup engine.
//!
//! Every regular file extracted from an SDK archive is hashed with blake3 and
//! stored once at `store/<aa>/<bb>/<hash>`. Multiple tool versions that share
//! identical files (e.g. node 20.11.0 and 20.11.1) therefore keep only one copy
//! on disk; each install dir is materialized from the store via hardlink /
//! reflink / copy (see [`super::link`]).

use std::io::Read;
use std::path::{Path, PathBuf};

use walkdir::WalkDir;

use crate::dirs::create_dir_all;
use crate::error::{Error, Result};

pub mod dirlink;
mod gc;
pub mod link;
pub mod manifest;
#[cfg(all(test, unix))]
mod modes_test;
mod object_link;
#[cfg(unix)]
mod unix;

pub use gc::GcCandidate;
use link::{materialize, LinkMode};
use manifest::{FileEntry, Manifest};

pub struct Cas {
    root: PathBuf,
}

/// Outcome of materializing an extracted tree into an install dir.
pub struct MaterializeReport {
    pub manifest: Manifest,
    /// Distinct link modes actually used (for diagnostics).
    pub files_written: usize,
    pub bytes_ingested: u64,
    pub objects_new: usize,
}

impl Cas {
    pub fn new(root: impl Into<PathBuf>) -> Cas {
        Cas { root: root.into() }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Path of a blob given its hex hash, with 2-level fanout.
    pub fn object_path(&self, hash: &str) -> PathBuf {
        let (a, b) = (&hash[0..2], &hash[2..4]);
        self.root.join(a).join(b).join(hash)
    }

    pub fn has_object(&self, hash: &str) -> bool {
        self.object_path(hash).exists()
    }

    /// Confirm an existing object still holds the content its name promises,
    /// discarding it if not.
    ///
    /// Installs are hardlinked to these objects, so editing an installed file
    /// rewrites the object itself and every other install that shares it. The
    /// name alone therefore cannot be trusted: a reinstall would link the
    /// damaged bytes straight back and report success without repairing
    /// anything. Dropping the object instead lets the normal ingest path refill
    /// it from the extracted archive.
    ///
    /// Returns whether a usable object is present afterwards.
    fn object_is_intact(&self, hash: &str) -> Result<bool> {
        let obj = self.object_path(hash);
        if !obj.exists() {
            return Ok(false);
        }
        if hash_file(&obj)?.eq_ignore_ascii_case(hash) {
            return Ok(true);
        }
        // A hardlinked install still points at this inode, so removing the
        // store's own name for it is what lets a fresh copy take its place.
        let _ = std::fs::remove_file(&obj);
        Ok(false)
    }
    fn ingest_file(&self, src: &Path) -> Result<(String, bool, u64)> {
        let hash = hash_file(src)?;
        let obj = self.object_path(&hash);
        let mut size = 0u64;
        if let Ok(m) = std::fs::metadata(src) {
            size = m.len();
        }
        if self.object_is_intact(&hash)? {
            return Ok((hash, false, size));
        }
        if let Some(parent) = obj.parent() {
            create_dir_all(parent)?;
        }
        #[cfg(unix)]
        let published = unix::publish(src, &obj, &hash, false)?;
        #[cfg(not(unix))]
        let published = {
            // Move into place when possible (same fs), else copy. Use a temp name
            // then atomic rename so concurrent ingests don't see partial objects.
            let tmp = obj.with_extension("tmp");
            match std::fs::rename(src, &obj) {
                Ok(()) => {}
                Err(_) => {
                    std::fs::copy(src, &tmp).map_err(|e| Error::io(&tmp, e))?;
                    // ignore error if another process won the race
                    let _ = std::fs::rename(&tmp, &obj);
                    let _ = std::fs::remove_file(&tmp);
                }
            }
            true
        };
        Ok((hash, published, size))
    }

    /// Ingest one file and return its content hash, whether the object was new,
    /// and its size. The source may be moved into the store.
    pub fn ingest(&self, src: &Path) -> Result<(String, bool, u64)> {
        self.ingest_file(src)
    }

    /// Ingest one file without consuming the source cache entry.
    pub fn ingest_preserve(&self, src: &Path) -> Result<(String, bool, u64)> {
        let hash = hash_file(src)?;
        let object = self.object_path(&hash);
        let size = std::fs::metadata(src)
            .map_err(|error| Error::io(src, error))?
            .len();
        if self.object_is_intact(&hash)? {
            return Ok((hash, false, size));
        }
        if let Some(parent) = object.parent() {
            create_dir_all(parent)?;
        }
        #[cfg(unix)]
        {
            let published = unix::publish(src, &object, &hash, true)?;
            Ok((hash, published, size))
        }
        #[cfg(not(unix))]
        {
            let temporary = object.with_extension(format!("tmp-{}", std::process::id()));
            std::fs::copy(src, &temporary).map_err(|error| Error::io(&temporary, error))?;
            match std::fs::rename(&temporary, &object) {
                Ok(()) => Ok((hash, true, size)),
                Err(_) if object.exists() => {
                    let _ = std::fs::remove_file(&temporary);
                    Ok((hash, false, size))
                }
                Err(error) => {
                    let _ = std::fs::remove_file(&temporary);
                    Err(Error::io(&object, error))
                }
            }
        }
    }

    /// Materialize one existing CAS object at `destination`.
    pub fn materialize_object(&self, hash: &str, destination: &Path, mode: LinkMode) -> Result<()> {
        let object = self.object_path(hash);
        if !object.is_file() {
            return Err(Error::other(format!(
                "content-addressed object is missing: {hash}"
            )));
        }
        // Installs are hardlinked to these objects, so editing an installed file
        // edits the object itself and every other install sharing it. Trusting
        // the file name would then hand the corrupted bytes to each new install
        // and make a reinstall re-link the same damage instead of repairing it,
        // so confirm the object still hashes to the name it is filed under.
        let actual = hash_file(&object)?;
        if !actual.eq_ignore_ascii_case(hash) {
            // Drop it: it is not the content this hash promises, and leaving it
            // in place would keep poisoning every later install. The caller can
            // re-download, which is what the missing-object path already does.
            let _ = std::fs::remove_file(&object);
            return Err(Error::other(format!(
                "content-addressed object {hash} no longer matches its contents \
                 (found {actual}); it has been discarded, retry to re-download"
            )));
        }
        materialize(&object, destination, mode).map(|_| ())
    }

    /// Ingest an extracted directory tree into the store and materialize it at
    /// `install_dir` using `mode`. Writes and returns the manifest.
    pub fn ingest_tree(
        &self,
        extracted_root: &Path,
        install_dir: &Path,
        tool: &str,
        version: &str,
        mode: LinkMode,
    ) -> Result<MaterializeReport> {
        let _publication = self.begin_publication()?;
        create_dir_all(install_dir)?;
        let mut manifest = Manifest::new(tool, version, mode.to_string());
        let mut files_written = 0usize;
        let mut bytes_ingested = 0u64;
        let mut objects_new = 0usize;

        for entry in WalkDir::new(extracted_root).follow_links(false) {
            let entry = entry.map_err(|e| Error::other(format!("walkdir: {e}")))?;
            let path = entry.path();
            let rel = path
                .strip_prefix(extracted_root)
                .map_err(|_| Error::other("strip_prefix failed"))?;
            if rel.as_os_str().is_empty() {
                continue;
            }
            let rel_str = rel_to_slash(rel);
            let ft = entry.file_type();
            let dst = install_dir.join(rel);

            if ft.is_dir() {
                create_dir_all(&dst)?;
            } else if ft.is_symlink() {
                let target = std::fs::read_link(path).map_err(|e| Error::io(path, e))?;
                recreate_symlink(path, &target, &dst)?;
                manifest.files.push(FileEntry {
                    path: rel_str,
                    hash: None,
                    mode: 0,
                    symlink: Some(rel_to_slash(&target)),
                });
            } else if ft.is_file() {
                #[cfg(unix)]
                let mode_bits = unix::file_mode(path)?;
                #[cfg(not(unix))]
                let mode_bits = 0;
                let (hash, is_new, size) = self.ingest_file(path)?;
                if is_new {
                    objects_new += 1;
                    bytes_ingested += size;
                }
                let obj = self.object_path(&hash);
                #[cfg(unix)]
                unix::materialize_entry(&obj, &dst, mode, mode_bits)?;
                #[cfg(not(unix))]
                materialize(&obj, &dst, mode)?;
                files_written += 1;
                manifest.files.push(FileEntry {
                    path: rel_str,
                    hash: Some(hash),
                    mode: mode_bits,
                    symlink: None,
                });
            }
        }

        manifest.save(install_dir)?;
        Ok(MaterializeReport {
            manifest,
            files_written,
            bytes_ingested,
            objects_new,
        })
    }

    /// Garbage-collect: delete store objects not referenced by any manifest in
    /// `installs_root`. Returns (objects_removed, bytes_removed).
    pub fn gc(&self, installs_root: &Path) -> Result<(usize, u64)> {
        self.gc_roots(&[installs_root])
    }
}

/// Compute the blake3 hash of a file's contents (hex).
pub fn hash_file(path: &Path) -> Result<String> {
    let mut f = std::fs::File::open(path).map_err(|e| Error::io(path, e))?;
    let mut hasher = blake3::Hasher::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = f.read(&mut buf).map_err(|e| Error::io(path, e))?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hasher.finalize().to_hex().to_string())
}

fn rel_to_slash(p: &Path) -> String {
    p.components()
        .map(|c| c.as_os_str().to_string_lossy())
        .collect::<Vec<_>>()
        .join("/")
}

#[cfg(unix)]
fn recreate_symlink(_source_link: &Path, target: &Path, dst: &Path) -> Result<()> {
    if let Some(parent) = dst.parent() {
        create_dir_all(parent)?;
    }
    let _ = std::fs::remove_file(dst);
    std::os::unix::fs::symlink(target, dst).map_err(|e| Error::io(dst, e))
}

#[cfg(windows)]
fn recreate_symlink(source_link: &Path, target: &Path, dst: &Path) -> Result<()> {
    recreate_windows_symlink(source_link, target, dst, |target, dst, is_directory| {
        if is_directory {
            std::os::windows::fs::symlink_dir(target, dst)
        } else {
            std::os::windows::fs::symlink_file(target, dst)
        }
    })
}

#[cfg(windows)]
fn recreate_windows_symlink(
    source_link: &Path,
    target: &Path,
    dst: &Path,
    create: impl FnOnce(&Path, &Path, bool) -> std::io::Result<()>,
) -> Result<()> {
    if let Some(parent) = dst.parent() {
        create_dir_all(parent)?;
    }
    if dst.symlink_metadata().is_ok() {
        if dst.is_dir() {
            let _ = std::fs::remove_dir_all(dst);
        } else {
            let _ = std::fs::remove_file(dst);
        }
    }
    let source = if target.is_absolute() {
        target.to_path_buf()
    } else {
        source_link
            .parent()
            .unwrap_or_else(|| Path::new("."))
            .join(target)
    };
    let is_directory = source.is_dir();
    if create(target, dst, is_directory).is_err() {
        if is_directory {
            copy_directory(&source, dst)?;
        } else {
            std::fs::copy(&source, dst).map_err(|e| Error::io(&source, e))?;
        }
    }
    Ok(())
}

#[cfg(windows)]
fn copy_directory(source: &Path, destination: &Path) -> Result<()> {
    create_dir_all(destination)?;
    for entry in WalkDir::new(source).min_depth(1) {
        let entry = entry.map_err(|error| Error::other(format!("walkdir: {error}")))?;
        let relative = entry
            .path()
            .strip_prefix(source)
            .map_err(|_| Error::other("strip_prefix failed"))?;
        let target = destination.join(relative);
        if entry.file_type().is_dir() {
            create_dir_all(&target)?;
        } else {
            if let Some(parent) = target.parent() {
                create_dir_all(parent)?;
            }
            std::fs::copy(entry.path(), &target).map_err(|error| Error::io(&target, error))?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn write(p: &Path, b: &[u8]) {
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        let mut f = std::fs::File::create(p).unwrap();
        f.write_all(b).unwrap();
    }

    #[test]
    fn a_corrupted_object_is_not_handed_to_a_new_install() {
        // Installs are hardlinked to store objects, so editing an installed
        // file edits the object. If the store trusted the file name, the next
        // install -- including a reinstall meant to repair -- would link the
        // damaged bytes back and report success.
        let temporary = tempfile::tempdir().unwrap();
        let cas = Cas::new(temporary.path().join("store"));
        let source = temporary.path().join("payload.bin");
        std::fs::write(&source, b"original").unwrap();
        let (hash, is_new, _) = cas.ingest_preserve(&source).unwrap();
        assert!(is_new);

        // Simulate the in-place rewrite reaching the object through its link.
        std::fs::write(cas.object_path(&hash), b"tampered!").unwrap();

        // The object must no longer be considered present under that hash.
        let (again, is_new_again, _) = cas.ingest_preserve(&source).unwrap();
        assert_eq!(again, hash);
        assert!(
            is_new_again,
            "a corrupted object must be refilled, not reused"
        );
        assert_eq!(
            std::fs::read(cas.object_path(&hash)).unwrap(),
            b"original",
            "the store must end up holding the content its hash promises"
        );
    }

    #[test]
    fn an_intact_object_is_still_reused() {
        // The repair path must not turn deduplication off: an untouched object
        // has to stay a cache hit, or every install re-ingests everything.
        let temporary = tempfile::tempdir().unwrap();
        let cas = Cas::new(temporary.path().join("store"));
        let source = temporary.path().join("payload.bin");
        std::fs::write(&source, b"original").unwrap();
        let (hash, is_new, _) = cas.ingest_preserve(&source).unwrap();
        assert!(is_new);
        let (again, is_new_again, _) = cas.ingest_preserve(&source).unwrap();
        assert_eq!(again, hash);
        assert!(!is_new_again, "an intact object must be reused");
    }

    #[test]
    fn dedup_identical_files_across_versions() {
        let td = tempfile::tempdir().unwrap();
        let cas = Cas::new(td.path().join("store"));
        let installs = td.path().join("installs");

        // version A
        let ex_a = td.path().join("ex_a");
        write(&ex_a.join("bin/node"), b"BINARY");
        write(&ex_a.join("README.md"), b"same-doc");
        cas.ingest_tree(
            &ex_a,
            &installs.join("node/20.11.0"),
            "node",
            "20.11.0",
            LinkMode::Copy,
        )
        .unwrap();

        // version B: README identical, binary different
        let ex_b = td.path().join("ex_b");
        write(&ex_b.join("bin/node"), b"BINARY-v2");
        write(&ex_b.join("README.md"), b"same-doc");
        let rep_b = cas
            .ingest_tree(
                &ex_b,
                &installs.join("node/20.11.1"),
                "node",
                "20.11.1",
                LinkMode::Copy,
            )
            .unwrap();

        // README was already in store ⇒ only the new binary is a new object.
        assert_eq!(rep_b.objects_new, 1);

        // store holds exactly 3 objects total: BINARY, same-doc, BINARY-v2
        let count = WalkDir::new(cas.root())
            .min_depth(3)
            .into_iter()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_type().is_file())
            .count();
        assert_eq!(count, 3);
    }

    #[test]
    fn gc_only_removes_regular_objects_in_their_own_shards() {
        let td = tempfile::tempdir().unwrap();
        let cas = Cas::new(td.path().join("store"));
        let source = td.path().join("payload");
        write(&source, b"orphan");
        let (hash, _, size) = cas.ingest(&source).unwrap();
        let object = cas.object_path(&hash);
        let protected = [
            cas.root().join("note.txt"),
            cas.root().join(&hash),
            cas.root()
                .join("extra")
                .join(&hash[..2])
                .join(&hash[2..4])
                .join(&hash),
            cas.root().join("00/11").join(&hash),
            object.with_extension("tmp"),
            object.with_extension("tmp-123"),
            object.with_file_name(format!("{}A", &hash[..63])),
            object.with_file_name(&hash[..63]),
            object.with_file_name(format!("{}g", &hash[..63])),
        ];
        for path in &protected {
            write(path, b"keep");
        }
        assert_eq!(cas.gc(&td.path().join("installs")).unwrap(), (1, size));
        assert!(!object.exists());
        for path in protected {
            assert_eq!(std::fs::read(path).unwrap(), b"keep");
        }
    }

    #[test]
    fn gc_stops_before_deletion_on_invalid_roots_or_references() {
        let td = tempfile::tempdir().unwrap();
        let cas = Cas::new(td.path().join("store"));
        let source = td.path().join("payload");
        write(&source, b"orphan");
        let (hash, _, _) = cas.ingest_preserve(&source).unwrap();
        let installs = td.path().join("installs");
        let broken = installs.join("private").join(manifest::MANIFEST_FILE);
        write(&broken, br#"{"tool":"example","version":"1","link_mode":"copy","files":[{"path":"a","hash":"bad"}]}"#);
        for root in [&source, cas.root(), td.path(), &installs] {
            let error = cas.gc(root).unwrap_err().to_string();
            assert!(!error.contains("private"), "{error}");
            assert!(cas.has_object(&hash));
        }
    }

    #[cfg(unix)]
    #[test]
    fn gc_stops_on_incomplete_traversal() {
        use std::fs::{read_dir, set_permissions, Permissions};
        use std::os::unix::fs::PermissionsExt;

        let td = tempfile::tempdir().unwrap();
        let cas = Cas::new(td.path().join("store"));
        let hash = "ab".repeat(32);
        write(&cas.object_path(&hash), b"keep");
        let installs = td.path().join("installs");
        for directory in [installs.join("private"), cas.root().join("cd/ef")] {
            create_dir_all(&directory).unwrap();
            set_permissions(&directory, Permissions::from_mode(0o000)).unwrap();
            // A privileged process may still be able to read mode 000.
            if read_dir(&directory).is_err() {
                assert!(cas.gc(&installs).is_err());
                assert!(cas.has_object(&hash));
            }
            set_permissions(&directory, Permissions::from_mode(0o700)).unwrap();
        }
    }

    #[test]
    fn gc_distinguishes_missing_roots_from_unresolved_ancestors_and_overlap() {
        let td = tempfile::tempdir().unwrap();
        let cas = Cas::new(td.path().join("store"));
        let hash = "ab".repeat(32);
        write(&cas.object_path(&hash), b"keep");
        assert!(cas.gc_roots(&[]).is_err());
        assert!(cas.gc(Path::new("")).is_err());
        assert!(cas.gc(&cas.root().join("missing")).is_err());
        #[cfg(unix)]
        {
            let alias = td.path().join("alias");
            std::os::unix::fs::symlink(td.path().join("gone"), &alias).unwrap();
            assert!(cas.gc(&alias.join("models")).is_err());
            assert!(cas.gc(&td.path().join("missing/../models")).is_err());
        }
        assert!(cas.has_object(&hash));
        assert_eq!(cas.gc(&td.path().join("new/models")).unwrap(), (1, 4));
    }

    #[test]
    fn gc_rejects_links_that_can_hide_manifests() {
        let td = tempfile::tempdir().unwrap();
        let cas = Cas::new(td.path().join("store"));
        let hash = "ab".repeat(32);
        write(&cas.object_path(&hash), b"keep");
        let external = td.path().join("external");
        create_dir_all(&external).unwrap();
        for root in ["models", "installs", "skills"] {
            let path = td.path().join(root);
            create_dir_all(&path).unwrap();
            dirlink::create(&external, &path.join("demo")).unwrap();
            assert!(cas.gc(&path).is_err());
            assert!(cas.has_object(&hash));
        }
    }

    #[test]
    fn gc_accepts_projections_back_into_the_same_install_tree() {
        let td = tempfile::tempdir().unwrap();
        let cas = Cas::new(td.path().join("store"));
        let data = td.path().join("data");
        let alias = td.path().join("alias");
        create_dir_all(&data).unwrap();
        dirlink::create(&data, &alias).unwrap();
        let installs = alias.join("installs");
        let target = installs.join("android-platform-tools/1");
        let projection = installs.join("android-sdk/platform-tools");
        create_dir_all(&target).unwrap();
        create_dir_all(projection.parent().unwrap()).unwrap();
        dirlink::create(&target, &projection).unwrap();
        assert_eq!(cas.gc(&installs).unwrap(), (0, 0));
    }

    #[cfg(unix)]
    #[test]
    fn gc_preserves_cas_links_after_a_native_manifest_refresh() {
        let td = tempfile::tempdir().unwrap();
        let cas = Cas::new(td.path().join("store"));
        let extracted = td.path().join("extracted");
        let installs = td.path().join("installs");
        let dest = installs.join("demo/1");
        write(&extracted.join("tool"), b"keep");
        cas.ingest_tree(&extracted, &dest, "demo", "1", LinkMode::Symlink)
            .unwrap();
        Manifest::record_tree(&dest, "demo", "1").unwrap();
        assert_eq!(cas.gc(&installs).unwrap(), (0, 0));
        assert_eq!(std::fs::read(dest.join("tool")).unwrap(), b"keep");
    }

    #[test]
    fn gc_does_not_follow_linked_roots_or_shards() {
        let td = tempfile::tempdir().unwrap();
        let cas = Cas::new(td.path().join("store"));
        let external = Cas::new(td.path().join("external"));
        let hash = "ab".repeat(32);
        let live = "cd".repeat(32);
        write(&external.object_path(&hash), b"external");
        write(&cas.object_path(&live), b"local");
        dirlink::create(&external.root().join("ab"), &cas.root().join("ab")).unwrap();
        let alias = td.path().join("alias");
        dirlink::create(external.root(), &alias).unwrap();
        let installs = td.path().join("installs");
        assert!(Cas::new(&alias).gc(&installs).is_err());
        assert!(cas.gc(&alias).is_err());
        assert_eq!(cas.gc(&installs).unwrap(), (1, 5));
        assert!(external.has_object(&hash));
    }

    #[test]
    fn gc_removes_unreferenced_after_uninstall() {
        let td = tempfile::tempdir().unwrap();
        let cas = Cas::new(td.path().join("store"));
        let installs = td.path().join("installs");

        let ex = td.path().join("ex");
        write(&ex.join("bin/tool"), b"unique-bytes");
        let inst = installs.join("go/1.22.0");
        cas.ingest_tree(&ex, &inst, "go", "1.22.0", LinkMode::Copy)
            .unwrap();

        // simulate uninstall: remove the install dir (and its manifest)
        std::fs::remove_dir_all(&inst).unwrap();

        let (removed, _) = cas.gc(&installs).unwrap();
        assert_eq!(removed, 1);
    }

    #[test]
    fn gc_refuses_to_delete_when_an_install_manifest_is_corrupt() {
        let temporary = tempfile::tempdir().unwrap();
        let cas = Cas::new(temporary.path().join("store"));
        let installs = temporary.path().join("installs");
        let extracted = temporary.path().join("extracted");
        write(&extracted.join("bin/tool"), b"preserve-me");
        let install = installs.join("tool/1.0.0");
        cas.ingest_tree(&extracted, &install, "tool", "1.0.0", LinkMode::Copy)
            .unwrap();
        std::fs::write(install.join(manifest::MANIFEST_FILE), b"{broken").unwrap();

        let error = cas.gc(&installs).unwrap_err();
        assert!(error.to_string().contains("refusing store GC"));
        assert_eq!(
            WalkDir::new(cas.root())
                .min_depth(3)
                .into_iter()
                .filter_map(|entry| entry.ok())
                .filter(|entry| entry.file_type().is_file())
                .count(),
            1
        );
    }

    #[cfg(windows)]
    #[test]
    fn relative_symlink_is_preserved_when_available() {
        let temporary = tempfile::tempdir().unwrap();
        let source_link = temporary.path().join("extracted/bin/alias.exe");
        let destination = temporary.path().join("installed/bin/alias.exe");
        let target = Path::new("real.exe");
        std::fs::create_dir_all(source_link.parent().unwrap()).unwrap();
        std::fs::create_dir_all(destination.parent().unwrap()).unwrap();
        std::fs::write(source_link.parent().unwrap().join(target), b"runtime").unwrap();
        std::fs::write(destination.parent().unwrap().join(target), b"runtime").unwrap();

        recreate_symlink(&source_link, target, &destination).unwrap();
        assert_eq!(std::fs::read(destination).unwrap(), b"runtime");
    }

    #[cfg(windows)]
    #[test]
    fn file_and_directory_symlinks_copy_when_permission_is_denied() {
        let temporary = tempfile::tempdir().unwrap();
        let extracted = temporary.path().join("extracted");
        let installed = temporary.path().join("installed");
        let denied = |_: &Path, _: &Path, _: bool| {
            Err(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                "fixture",
            ))
        };

        let file_link = extracted.join("bin/alias.exe");
        std::fs::create_dir_all(file_link.parent().unwrap()).unwrap();
        std::fs::write(extracted.join("bin/real.exe"), b"runtime").unwrap();
        let file_destination = installed.join("bin/alias.exe");
        recreate_windows_symlink(&file_link, Path::new("real.exe"), &file_destination, denied)
            .unwrap();
        assert_eq!(std::fs::read(file_destination).unwrap(), b"runtime");

        let directory_link = extracted.join("current");
        std::fs::create_dir_all(extracted.join("versions/1/bin")).unwrap();
        std::fs::write(extracted.join("versions/1/bin/tool.exe"), b"directory").unwrap();
        let directory_destination = installed.join("current");
        recreate_windows_symlink(
            &directory_link,
            Path::new("versions/1"),
            &directory_destination,
            denied,
        )
        .unwrap();
        assert_eq!(
            std::fs::read(directory_destination.join("bin/tool.exe")).unwrap(),
            b"directory"
        );
    }
}
