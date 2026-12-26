//! Standalone package managers supply their own Node entry points. Their
//! launchers belong to this install, even when the archive shipped the same name.

use crate::error::{Error, Result};
use crate::pipeline::{self, InstallPlan, PipelineCtx};
use crate::store::dirlink;
use crate::store::manifest::{FileEntry, Manifest};
use std::io::Write;
use std::path::{Path, PathBuf};

fn check_directory(path: &Path) -> Result<()> {
    match path.symlink_metadata() {
        Ok(meta) if meta.is_dir() && !dirlink::is_link(&meta) => Ok(()),
        Ok(_) => Err(Error::other(format!(
            "expected a regular directory for Node launchers: {}",
            path.display()
        ))),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(Error::io(path, error)),
    }
}

pub(super) async fn install(
    plan: &InstallPlan,
    ctx: &PipelineCtx<'_>,
    finalize: fn(&Path, &mut Manifest) -> Result<()>,
) -> Result<PathBuf> {
    let root = ctx.dirs.install_path(&plan.tool, &plan.version);
    check_directory(root.parent().unwrap())?;
    check_directory(&root)?;
    pipeline::run_with_finalizer(plan, ctx, finalize).await
}

pub(super) fn publish(
    root: &Path,
    manifest: &mut Manifest,
    name: &str,
    script: &Path,
) -> Result<()> {
    let bin = root.join("bin");
    check_directory(root)?;
    check_directory(&bin)?;
    crate::dirs::create_dir_all(&bin)?;

    #[cfg(unix)]
    let contents = format!("#!/bin/sh\nexec node \"{}\" \"$@\"\n", script.display());
    #[cfg(windows)]
    let (name, contents) = (
        format!("{name}.cmd"),
        format!("@echo off\r\nnode \"{}\" %*\r\n", script.display()),
    );
    let relative = format!("bin/{name}");
    let path = root.join(&relative);
    // Never write or chmod the old inode. It can be a store object, an
    // archive symlink or a hardlink also used by another installed version.
    let mut temp = tempfile::NamedTempFile::new_in(&bin)?;
    temp.write_all(contents.as_bytes())?;
    #[cfg(unix)]
    let mode = {
        use std::os::unix::fs::PermissionsExt;
        temp.as_file()
            .set_permissions(std::fs::Permissions::from_mode(0o755))?;
        temp.as_file().metadata()?.permissions().mode()
    };
    #[cfg(windows)]
    let mode = 0;
    // Replacing a symlink directly can leave stale reparse data under Wine.
    // This install is still unpublished. Unlink only the launcher itself.
    #[cfg(windows)]
    if path.is_symlink() {
        std::fs::remove_file(&path).map_err(|error| Error::io(&path, error))?;
    }
    temp.persist(&path).map_err(|e| Error::io(path, e.error))?;

    manifest.files.retain(|entry| {
        entry.path != relative && !(cfg!(windows) && entry.path.eq_ignore_ascii_case(&relative))
    });
    manifest.files.push(FileEntry {
        path: relative,
        hash: Some(blake3::hash(contents.as_bytes()).to_hex().to_string()),
        mode,
        symlink: None,
    });
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_linked_bin_directory_cannot_redirect_publication() {
        let temp = tempfile::tempdir().unwrap();
        let outside = temp.path().join("outside");
        std::fs::create_dir(&outside).unwrap();
        dirlink::create(&outside, &temp.path().join("bin")).unwrap();
        let mut manifest = Manifest::new("npm", "1", "copy");
        assert!(publish(temp.path(), &mut manifest, "npm", Path::new("npm-cli.js")).is_err());
        assert!(manifest.files.is_empty());
        assert_eq!(std::fs::read_dir(outside).unwrap().count(), 0);
    }

    #[test]
    fn publication_replaces_the_link_without_touching_its_target() {
        #[cfg(unix)]
        use std::os::unix::fs::symlink;
        #[cfg(windows)]
        use std::os::windows::fs::symlink_file as symlink;

        let temp = tempfile::tempdir().unwrap();
        let bin = temp.path().join("bin");
        std::fs::create_dir(&bin).unwrap();
        let target = temp.path().join("original");
        std::fs::write(&target, b"untouched").unwrap();
        let name = if cfg!(windows) { "npm.cmd" } else { "npm" };
        let launcher = bin.join(name);
        if let Err(error) = symlink(&target, &launcher) {
            if cfg!(windows) && error.raw_os_error() == Some(1314) {
                return; // Creating a symbolic link requires a Windows privilege.
            }
            panic!("{error}");
        }
        let mut manifest = Manifest::new("npm", "1", "auto");
        manifest.files.push(FileEntry {
            path: format!("bin/{name}"),
            hash: None,
            symlink: Some(target.to_string_lossy().into_owned()),
            mode: 0,
        });
        publish(temp.path(), &mut manifest, "npm", Path::new("npm-cli.js")).unwrap();
        assert_eq!(std::fs::read(target).unwrap(), b"untouched");
        assert!(!launcher.is_symlink());
        assert_eq!(manifest.files.len(), 1);
        assert!(manifest.verify(temp.path()).unwrap().is_empty());
    }
}
