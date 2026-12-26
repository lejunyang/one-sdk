//! Publish a command from an archive without writing through a shared inode.

use crate::error::{Error, Result};
use crate::pipeline::{self, InstallPlan, PipelineCtx};
use crate::platform::Os;
use crate::store::{dirlink, manifest::Manifest, Cas};
use std::fs::File;
use std::io::{Read, Write};
use std::path::{Component, Path};
use tempfile::NamedTempFile;

pub(super) async fn install_runtime(
    plan: &InstallPlan,
    ctx: &PipelineCtx<'_>,
    os: Os,
    command: &str,
) -> Result<()> {
    #[cfg(unix)]
    if os != Os::Windows {
        return pipeline::run_with_finalizer(plan, ctx, |root, manifest| {
            ensure_executable(root, manifest, ctx.cas, command)
        })
        .await
        .map(drop);
    }
    #[cfg(not(unix))]
    let _ = (os, command);
    pipeline::run(plan, ctx).await.map(drop)
}

#[cfg(unix)]
fn ensure_executable(root: &Path, manifest: &mut Manifest, cas: &Cas, command: &str) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let index = manifest
        .files
        .iter()
        .position(|item| item.path == command)
        .ok_or_else(|| Error::other(format!("archive is missing {command}")))?;
    let path = root.join(command);
    let (file, hash) = open_source(root, &path, manifest, cas)?;
    let mode = file.metadata()?.permissions().mode();
    // An archive link may not be traversable as installed (for example,
    // its target text may end in '/'). Publish the verified file itself.
    if mode & 0o755 == 0o755 && manifest.files[index].symlink.is_none() {
        return Ok(());
    }
    let mode = (mode & 0o777) | 0o755;
    let temp = stage(file, hash, &path, mode)?;
    let published = temp.persist(&path).map_err(|e| Error::io(&path, e.error))?;
    let hash = hash.to_owned();
    let entry = &mut manifest.files[index];
    entry.mode = published.metadata()?.permissions().mode();
    entry.symlink = None;
    entry.hash = Some(hash);
    Ok(())
}

// Follow archive links within the manifest, never by opening a link target
// supplied by the archive. A materialized store link has a hash instead.
pub(super) fn open_source<'a>(
    root: &Path,
    source: &Path,
    manifest: &'a Manifest,
    cas: &Cas,
) -> Result<(File, &'a str)> {
    let invalid = || {
        Error::other(format!(
            "unsafe or missing archive command: {}",
            source.display()
        ))
    };
    let mut relative = source
        .strip_prefix(root)
        .map_err(|_| invalid())?
        .to_path_buf();
    for _ in 0..40 {
        if relative
            .components()
            .any(|part| !matches!(part, Component::Normal(_)))
        {
            return Err(invalid());
        }
        let entry = manifest
            .files
            .iter()
            .find(|item| Path::new(&item.path) == relative)
            .ok_or_else(invalid)?;
        let path = root.join(&relative);
        for dir in path
            .ancestors()
            .skip(1)
            .take_while(|dir| dir.starts_with(root))
        {
            let meta = dir.symlink_metadata().map_err(|e| Error::io(dir, e))?;
            if !meta.is_dir() || dirlink::is_link(&meta) {
                return Err(invalid());
            }
        }
        if let Some(target) = &entry.symlink {
            let target =
                pipeline::extract::archive_link_target(&relative, target).ok_or_else(invalid)?;
            relative = crate::fs::normalize_lexically(
                &relative.parent().ok_or_else(invalid)?.join(target),
            );
            continue;
        }
        let hash = entry.hash.as_deref().ok_or_else(invalid)?;
        let meta = path.symlink_metadata().map_err(|e| Error::io(&path, e))?;
        let file = if meta.is_file() && !dirlink::is_link(&meta) {
            let mut options = File::options();
            options.read(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
            }
            #[cfg(windows)]
            {
                use std::os::windows::fs::OpenOptionsExt;
                options.custom_flags(
                    windows_sys::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT,
                );
            }
            options.open(&path).map_err(|e| Error::io(&path, e))?
        } else if meta.is_symlink() && manifest.link_mode == "symlink" {
            cas.open_linked_object(&path, hash)
                .map_err(|e| Error::io(&path, e))?
                .ok_or_else(invalid)?
        } else {
            return Err(invalid());
        };
        let info = file.metadata()?;
        if !info.is_file() || dirlink::is_link(&info) {
            return Err(invalid());
        }
        return Ok((file, hash));
    }
    Err(invalid())
}

// Hash while copying so a large runtime need not fit in memory. Never chmod
// the original, even if a materialization mode requested a private copy.
pub(super) fn stage(
    mut file: File,
    hash: &str,
    destination: &Path,
    mode: u32,
) -> Result<NamedTempFile> {
    let mut temp = NamedTempFile::new_in(destination.parent().unwrap())?;
    let mut hasher = blake3::Hasher::new();
    let mut buffer = [0u8; 64 * 1024];
    loop {
        let n = file.read(&mut buffer)?;
        if n == 0 {
            break;
        }
        hasher.update(&buffer[..n]);
        temp.write_all(&buffer[..n])?;
    }
    if hasher.finalize().to_hex().as_str() != hash {
        return Err(Error::other(
            "archive command changed after materialization",
        ));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        temp.as_file()
            .set_permissions(std::fs::Permissions::from_mode(mode))?;
    }
    #[cfg(windows)]
    let _ = mode;
    Ok(temp)
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::{symlink, PermissionsExt};

    #[test]
    fn a_link_to_an_executable_publishes_a_usable_private_command() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let target = root.join("real");
        std::fs::write(&target, b"runtime").unwrap();
        std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o755)).unwrap();
        symlink("real/", root.join("deno")).unwrap();
        Manifest::record_tree(root, "deno", "1").unwrap();
        let mut manifest = Manifest::load(root).unwrap();
        let cas = Cas::new(root.join("store"));
        ensure_executable(root, &mut manifest, &cas, "deno").unwrap();
        assert!(!root.join("deno").is_symlink());
        assert_eq!(std::fs::read(root.join("deno")).unwrap(), b"runtime");
        assert!(manifest.verify(root).unwrap().is_empty());
    }

    #[test]
    fn archive_links_cannot_normalize_away_a_missing_directory() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let target = root.join("real");
        std::fs::write(&target, b"runtime").unwrap();
        std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o755)).unwrap();
        symlink("missing/../real", root.join("deno")).unwrap();
        Manifest::record_tree(root, "deno", "1").unwrap();
        let mut manifest = Manifest::load(root).unwrap();
        let cas = Cas::new(root.join("store"));
        assert!(ensure_executable(root, &mut manifest, &cas, "deno").is_err());
        assert_eq!(std::fs::read(&target).unwrap(), b"runtime");
    }
}
