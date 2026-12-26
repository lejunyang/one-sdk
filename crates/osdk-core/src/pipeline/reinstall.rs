//! A forced replacement applies only to the requested fixed archive. A backend
//! can install dependencies on the same task, so match the exact target root.
//! The scope also owns the backup until backend post-processing has succeeded.

use crate::error::{Error, Result};
use crate::lock::FileLock;
use crate::store::{dirlink, Cas};
use std::cell::RefCell;
use std::fs;
use std::path::{Path, PathBuf};

tokio::task_local! {
    static REPLACEMENT: Replacement;
}

struct Replacement {
    root: PathBuf,
    pending: RefCell<Option<Swap>>,
}

/// Run one fixed backend installation with replacement enabled. No persistent
/// force flag is left behind if resolution, download or extraction fails.
pub async fn reinstall_fixed(
    root: PathBuf,
    install: impl std::future::Future<Output = Result<()>>,
) -> Result<()> {
    check_target(
        root.parent()
            .ok_or_else(|| Error::other("missing install parent"))?,
    )?;
    check_target(&root)?;
    REPLACEMENT
        .scope(
            Replacement {
                root,
                pending: RefCell::new(None),
            },
            async {
                let result = install.await;
                if let Some(mut swap) = REPLACEMENT.with(|state| state.pending.take()) {
                    if result.is_ok() {
                        swap.commit()?;
                    } else {
                        swap.restore()?;
                    }
                }
                result
            },
        )
        .await
}

pub(super) fn requested(root: &Path) -> bool {
    REPLACEMENT
        .try_with(|state| state.root == root)
        .unwrap_or(false)
}

pub(super) fn check_target(root: &Path) -> Result<()> {
    match root.symlink_metadata() {
        Ok(meta) if meta.is_dir() && !dirlink::is_link(&meta) => Ok(()),
        Ok(_) => Err(Error::other(crate::t!("err.reinstall_target"))),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(Error::io(root, e)),
    }
}

/// Stage beside the old install, on the same volume and under the normal GC
/// scan root. The hidden parent never looks like an installed version.
pub(super) fn stage(root: &Path) -> Result<tempfile::TempDir> {
    let parent = root
        .parent()
        .ok_or_else(|| Error::other("missing install parent"))?;
    check_target(parent)?;
    tempfile::Builder::new()
        .prefix(".osdk-reinstall-")
        .tempdir_in(parent)
        .map_err(|e| Error::io(parent, e))
}

struct Swap {
    root: PathBuf,
    stage: Option<tempfile::TempDir>,
    _version: FileLock,
    cas: Cas,
}

pub(super) fn publish(
    root: &Path,
    stage: tempfile::TempDir,
    version: FileLock,
    cas: &Cas,
) -> Result<()> {
    // ingest_tree has returned and released its own publication lock. Its
    // staged manifest is visible to any GC that ran in between. Guard the
    // renames so a concurrent scan cannot miss either set of references.
    let _publication = cas.begin_publication()?;
    check_target(root)?;
    let next = stage.path().join("next");
    fs::rename(root, stage.path().join("previous")).map_err(|e| Error::io(root, e))?;
    if let Err(error) = fs::rename(&next, root) {
        if let Err(restore) = fs::rename(stage.path().join("previous"), root) {
            return Err(kept_backup(stage, restore));
        }
        return Err(Error::io(root, error));
    }
    let swap = Swap {
        root: root.to_owned(),
        stage: Some(stage),
        _version: version,
        cas: Cas::new(cas.root().to_owned()),
    };
    REPLACEMENT.with(|state| state.pending.replace(Some(swap)));
    Ok(())
}

fn kept_backup(stage: tempfile::TempDir, error: impl std::fmt::Display) -> Error {
    let backup = stage.keep().join("previous");
    Error::other(crate::t!(
        "err.reinstall_restore",
        error = error,
        path = backup.display()
    ))
}

impl Swap {
    fn commit(&mut self) -> Result<()> {
        // Only this marker makes the new version discoverable. Wait until
        // post-install succeeded, including npm defaults and Corepack.
        check_target(&self.root)?;
        let marker = self.root.join(super::COMPLETE_MARKER);
        fs::File::create_new(&marker).map_err(|e| Error::io(&marker, e))?;
        if let Some(stage) = self.stage.take() {
            if let Err(error) = stage.close() {
                tracing::warn!(%error, "could not remove previous installation");
            }
        }
        Ok(())
    }

    fn restore(&mut self) -> Result<()> {
        let Some(stage) = self.stage.take() else {
            return Ok(());
        };
        // Neither download nor backend post-processing holds the GC lock.
        // Both manifests are independently visible while those hooks run.
        let restore = || -> Result<()> {
            let _publication = self.cas.begin_publication()?;
            // A backend may already have removed its failed candidate.
            check_target(&self.root)?;
            match fs::rename(&self.root, stage.path().join("failed")) {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e.into()),
                _ => {}
            }
            fs::rename(stage.path().join("previous"), &self.root)?;
            Ok(())
        };
        restore().map_err(|error| kept_backup(stage, error))
    }
}

impl Drop for Swap {
    fn drop(&mut self) {
        // A concurrent failed install can cancel the enclosing future.
        if let Err(error) = self.restore() {
            tracing::warn!(%error);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn refuses_a_linked_root_before_entering_the_backend() {
        let temp = tempfile::tempdir().unwrap();
        let outside = temp.path().join("outside");
        fs::create_dir(&outside).unwrap();
        let root = temp.path().join("version");
        dirlink::create(&outside, &root).unwrap();
        let result = reinstall_fixed(root, async { panic!("must not call the backend") }).await;
        assert!(result.is_err());
        assert!(outside.is_dir());
    }

    #[tokio::test]
    async fn failed_swap_restores_the_only_affected_version() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("version");
        let cas = Cas::new(temp.path().join("store"));
        fs::create_dir(&root).unwrap();
        fs::write(root.join("old"), b"keep").unwrap();
        let result = reinstall_fixed(root.clone(), async {
            assert!(requested(&root));
            assert!(!requested(&temp.path().join("sibling")));
            let version = FileLock::acquire(temp.path().join("lock"))?;
            // Deliberately omit the staged tree, so the second rename fails.
            publish(&root, stage(&root)?, version, &cas)
        })
        .await;
        assert!(result.is_err());
        assert!(!requested(&root));
        assert_eq!(fs::read(root.join("old")).unwrap(), b"keep");
    }

    #[tokio::test]
    async fn failed_restore_keeps_the_backup_and_identifies_it() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("version");
        let cas = Cas::new(temp.path().join("store"));
        fs::create_dir(&root).unwrap();
        fs::write(root.join("old"), b"keep").unwrap();
        let staged = stage(&root).unwrap();
        let backup = staged.path().join("previous");
        fs::create_dir(staged.path().join("next")).unwrap();
        let result = reinstall_fixed(root.clone(), async {
            publish(
                &root,
                staged,
                FileLock::acquire(temp.path().join("lock"))?,
                &cas,
            )?;
            // Simulate a backend replacing its directory with a regular file.
            fs::remove_dir(&root)?;
            fs::write(&root, b"unexpected")?;
            Err(Error::other("post-install failed"))
        })
        .await;
        assert!(result
            .unwrap_err()
            .to_string()
            .contains(&backup.display().to_string()));
        assert_eq!(fs::read(backup.join("old")).unwrap(), b"keep");
        assert_eq!(fs::read(root).unwrap(), b"unexpected");
    }
}
