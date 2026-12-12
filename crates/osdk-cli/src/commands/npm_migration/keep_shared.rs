//! Remove only entries owned by the selected legacy packages. npm uninstall
//! can reify the rest of the prefix, which is outside this operation's scope.

use std::fs;
use std::io::ErrorKind;

use osdk_core::store::dirlink;

use super::*;

pub(super) fn run(
    app: &App,
    from: &str,
    source: &ManagedNodeTools,
    prefix: &Path,
    selected: &[String],
    apply: bool,
) -> Result<()> {
    let legacy = packages(&source.prefix)?;
    let shared = packages(prefix)?;
    let shared_bin = if cfg!(windows) {
        prefix.to_owned()
    } else {
        prefix.join("bin")
    };
    let mut roots = BTreeSet::new();
    let mut launchers = BTreeSet::new();
    let mut names = BTreeSet::new();
    let mut plan = Vec::new();

    for name in selected.iter().collect::<BTreeSet<_>>() {
        let old = named_package(&legacy, name, &source.prefix)?;
        let retained = named_package(&shared, name, prefix)?;
        let old_root = real_package_root(&source.prefix, &old.root)?;
        let shared_root = real_package_root(prefix, &retained.root)?;
        if old_root.starts_with(&shared_root) || shared_root.starts_with(&old_root) {
            return Err(anyhow!(
                "legacy and shared package paths overlap for {name}"
            ));
        }
        for name in old.bins.keys() {
            if !retained.bins.contains_key(name) {
                return Err(anyhow!(
                    "shared {} does not provide legacy command `{name}`",
                    retained.spec()
                ));
            }
        }
        launchers.extend(verified_launchers(
            &source.prefix,
            &source.bin,
            old,
            &old_root,
            false,
        )?);
        verified_launchers(prefix, &shared_bin, retained, &shared_root, true)?;
        roots.insert(old.root.clone());
        names.extend(retained.bins.keys().cloned());
        plan.push((old, retained));
    }

    check_references(&source.prefix, &roots, &launchers)?;
    check_references(prefix, &roots, &launchers)?;
    let owners = installed_shim_owners(app)?;
    for name in &names {
        let routed_to_npm = owners.get(name).is_some_and(|ids| {
            (ids.len() == 1 && ids.contains("npm"))
                || osdk_core::shim::precedence_winner(name, ids) == Some("npm")
        });
        if !routed_to_npm {
            return Err(anyhow!(
                "shared npm cannot provide the osdk command `{name}`"
            ));
        }
    }

    println!(
        "{}",
        if apply {
            t!("msg.node_migrate_applying", version = from)
        } else {
            t!("msg.node_migrate_previewing", version = from)
        }
    );
    for (old, retained) in plan {
        println!(
            "  {}",
            t!(
                "msg.node_migrate_keep",
                shared = retained.spec(),
                legacy = old.spec()
            )
        );
    }
    if !apply {
        println!("\n{}", t!("msg.node_migrate_preview_only"));
        return Ok(());
    }

    if !names.is_empty() {
        let shim = osdk_core::shim::find_shim_binary(&app.ctx.dirs)
            .ok_or_else(|| anyhow!("osdk-shim is required to publish the retained npm commands"))?;
        for name in names {
            osdk_core::shim::ensure_shim(&app.ctx.dirs, &name, &shim)?;
        }
    }
    quarantine(&source.prefix, launchers.iter().chain(&roots))?;
    println!("\n{}", t!("msg.node_migrate_kept", count = roots.len()));
    Ok(())
}

fn named_package<'a>(
    packages: &'a [GlobalPackage],
    name: &str,
    prefix: &Path,
) -> Result<&'a GlobalPackage> {
    let package = packages
        .iter()
        .find(|package| package.install_key == name)
        .ok_or_else(|| anyhow!("no package `{name}` under {}", prefix.display()))?;
    let manifest = package.root.join("package.json").symlink_metadata()?;
    if !package.registry_package() || !manifest.is_file() || dirlink::is_link(&manifest) {
        return Err(anyhow!(
            "cannot keep or remove linked or aliased package at {}",
            package.root.display()
        ));
    }
    Ok(package)
}

fn real_package_root(prefix: &Path, path: &Path) -> Result<PathBuf> {
    let mut directory = prefix.to_owned();
    for component in std::iter::once(None).chain(path.strip_prefix(prefix)?.iter().map(Some)) {
        if let Some(component) = component {
            directory.push(component);
        }
        let metadata = directory.symlink_metadata()?;
        if !metadata.is_dir() || dirlink::is_link(&metadata) {
            return Err(anyhow!("not a real npm directory: {}", directory.display()));
        }
    }
    Ok(fs::canonicalize(path)?)
}

fn verified_launchers(
    prefix: &Path,
    bin: &Path,
    package: &GlobalPackage,
    root: &Path,
    required: bool,
) -> Result<Vec<PathBuf>> {
    let mut owned = Vec::new();
    if !package.bins.is_empty() {
        real_package_root(prefix, bin)?;
    }
    for (name, target) in &package.bins {
        let target = canonical_bin_target(package, root, target)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let launcher = bin.join(name);
            if let Some(metadata) = inspect(&launcher)? {
                if !dirlink::is_link(&metadata) || fs::canonicalize(&launcher)? != target {
                    return Err(unowned(&launcher, package));
                }
                if required && target.metadata()?.permissions().mode() & 0o111 == 0 {
                    return Err(anyhow!(
                        "npm launcher is not executable: {}",
                        launcher.display()
                    ));
                }
                owned.push(launcher);
            } else if required {
                return Err(anyhow!(
                    "missing shared npm launcher {}",
                    launcher.display()
                ));
            }
        }
        #[cfg(windows)]
        {
            for extension in [".exe", ".com", ".bat"] {
                let shadow = bin.join(format!("{name}{extension}"));
                if inspect(&shadow)?.is_some() {
                    return Err(unowned(&shadow, package));
                }
            }
            for extension in [".cmd", "", ".ps1"] {
                let launcher = bin.join(format!("{name}{extension}"));
                if let Some(metadata) = inspect(&launcher)? {
                    if !metadata.is_file()
                        || dirlink::is_link(&metadata)
                        || windows_launcher_target(&launcher, extension, &metadata)? != target
                    {
                        return Err(unowned(&launcher, package));
                    }
                    owned.push(launcher);
                } else if required && extension == ".cmd" {
                    return Err(anyhow!(
                        "missing shared npm launcher {}",
                        launcher.display()
                    ));
                }
            }
        }
    }
    Ok(owned)
}

fn unowned(launcher: &Path, package: &GlobalPackage) -> anyhow::Error {
    anyhow!(
        "npm launcher {} is not owned by {}",
        launcher.display(),
        package.spec()
    )
}

#[cfg(windows)]
fn windows_launcher_target(
    launcher: &Path,
    extension: &str,
    metadata: &fs::Metadata,
) -> Result<PathBuf> {
    if extension == ".cmd" {
        let target = osdk_core::backend::npm_package::parse_windows_project_wrapper(launcher)?;
        return Ok(fs::canonicalize(target)?);
    }
    // cmd-shim also writes POSIX and PowerShell launchers. Every invocation
    // in either wrapper must pass the same basedir-relative package target.
    let invalid = || anyhow!("unrecognized npm launcher {}", launcher.display());
    if metadata.len() > 8192 {
        return Err(invalid());
    }
    let text = fs::read_to_string(launcher)?;
    let (header, invocation, args) = if extension == ".ps1" {
        ("#!/usr/bin/env pwsh", "& ", " $args")
    } else {
        ("#!/bin/sh", "exec ", " \"$@\"")
    };
    if text.lines().next() != Some(header) {
        return Err(invalid());
    }
    let mut paths = BTreeSet::new();
    for line in text.lines().filter(|line| line.trim_end().ends_with(args)) {
        let (_, command) = line.split_once(invocation).ok_or_else(invalid)?;
        let command = command.trim_end().strip_suffix(args).ok_or_else(invalid)?;
        let (before, _) = command.rsplit_once('"').ok_or_else(invalid)?;
        let (_, target) = before.rsplit_once("\"$basedir/").ok_or_else(invalid)?;
        if target.contains(['"', '$', '%', '`', ':'])
            || !target.replace('\\', "/").starts_with("node_modules/")
        {
            return Err(invalid());
        }
        paths.insert(fs::canonicalize(
            launcher.parent().unwrap().join(target.replace('\\', "/")),
        )?);
    }
    if paths.len() != 1 {
        return Err(invalid());
    }
    Ok(paths.pop_first().unwrap())
}

fn inspect(path: &Path) -> Result<Option<fs::Metadata>> {
    match path.symlink_metadata() {
        Ok(metadata) => Ok(Some(metadata)),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error).with_context(|| format!("reading {}", path.display())),
    }
}

fn check_references(
    prefix: &Path,
    roots: &BTreeSet<PathBuf>,
    owned: &BTreeSet<PathBuf>,
) -> Result<()> {
    let canonical = roots
        .iter()
        .map(fs::canonicalize)
        .collect::<std::io::Result<Vec<_>>>()?;
    let mut directories = vec![prefix.to_owned()];
    while let Some(directory) = directories.pop() {
        for entry in fs::read_dir(directory)? {
            let entry = entry?;
            let path = entry.path();
            if roots.contains(&path) || owned.contains(&path) {
                continue;
            }
            let metadata = path.symlink_metadata()?;
            if dirlink::is_link(&metadata) {
                match fs::canonicalize(&path) {
                    Ok(target) if canonical.iter().any(|root| target.starts_with(root)) => {
                        return Err(anyhow!(
                            "unselected npm link {} points into a legacy package",
                            path.display()
                        ));
                    }
                    Ok(_) => {}
                    Err(error) if error.kind() == ErrorKind::NotFound => {}
                    Err(error) => {
                        return Err(error).with_context(|| format!("resolving {}", path.display()))
                    }
                }
            } else if metadata.is_dir() {
                directories.push(path);
            }
        }
    }
    Ok(())
}

fn quarantine<'a>(prefix: &Path, paths: impl Iterator<Item = &'a PathBuf>) -> Result<()> {
    let backup = tempfile::Builder::new()
        .prefix(".npm-keep-shared-")
        .tempdir_in(prefix)?;
    let moves = paths
        .map(|source| {
            let target = backup.path().join(source.strip_prefix(prefix)?);
            fs::create_dir_all(target.parent().unwrap())?;
            Ok((source, target))
        })
        .collect::<Result<Vec<_>>>()?;
    // Keep the quarantine on interruption. The original relative paths in
    // it identify every moved entry, and shared commands already work.
    let backup = backup.keep();
    let mut moved = Vec::new();
    for (source, target) in &moves {
        if let Err(error) = fs::rename(source, target) {
            for (original, saved) in moved.into_iter().rev() {
                if let Err(restore) = restore_entry(original, saved) {
                    return Err(anyhow!(
                        "cleanup failed at {}: {error}; rollback failed: {restore}; backup kept at {}",
                        source.display(), backup.display()
                    ));
                }
            }
            fs::remove_dir_all(&backup)?;
            return Err(error)
                .with_context(|| format!("cleaning legacy entry {}", source.display()));
        }
        moved.push((source.as_path(), target.as_path()));
    }
    dirlink::remove_tree_links_first(&backup)
        .and_then(|()| fs::remove_dir_all(&backup))
        .with_context(|| format!("removing legacy quarantine {}", backup.display()))
}

fn restore_entry(original: &Path, saved: &Path) -> Result<()> {
    if inspect(original)?.is_some() {
        return Err(anyhow!("rollback would overwrite {}", original.display()));
    }
    Ok(fs::rename(saved, original)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn staging_failure_restores_entries_already_moved() {
        let temp = tempfile::tempdir().unwrap();
        let first = temp.path().join("first");
        let missing = temp.path().join("missing");
        fs::write(&first, "original bytes").unwrap();
        let result = quarantine(temp.path(), [&first, &missing].into_iter());
        assert!(result.unwrap_err().to_string().contains("missing"));
        assert_eq!(fs::read_to_string(&first).unwrap(), "original bytes");
        assert_eq!(fs::read_dir(temp.path()).unwrap().count(), 1);
    }

    #[cfg(windows)]
    #[test]
    fn native_windows_launchers_are_bound_to_the_declared_target() {
        let temp = tempfile::Builder::new()
            .prefix("路径 space ")
            .tempdir()
            .unwrap();
        let prefix = temp.path();
        let root = modules(prefix).join("@scope/example");
        fs::create_dir_all(root.join("程序 folder")).unwrap();
        let target = "程序 folder/cli.js";
        fs::write(root.join(target), "console.log('fixture')").unwrap();
        let mut package = GlobalPackage {
            install_key: "@scope/example".into(),
            manifest_name: "@scope/example".into(),
            version: "2.0.0".into(),
            root,
            bins: [("example".into(), target.into())].into(),
            native: false,
            linked: false,
            alias: false,
            scripts: Vec::new(),
        };
        let cmd = prefix.join("example.cmd");
        let batch = "@ECHO off\r\nGOTO start\r\n:find_dp0\r\nSET dp0=%~dp0\r\nEXIT /b\r\n:start\r\nSETLOCAL\r\nCALL :find_dp0\r\n";
        let write_cmd = |relative: &str| {
            fs::write(&cmd, format!("{batch}\"%dp0%\\{relative}\" %*\r\n")).unwrap();
        };
        write_cmd("node_modules\\@scope\\example\\程序 folder\\cli.js");
        let posix = prefix.join("example");
        fs::write(&posix, "#!/bin/sh\nexec node \"$basedir/node_modules/@scope/example/程序 folder/cli.js\" \"$@\"\n").unwrap();
        fs::write(prefix.join("example.ps1"), "#!/usr/bin/env pwsh\n  & \"node$exe\" \"$basedir/node_modules/@scope/example/程序 folder/cli.js\" $args\n").unwrap();
        let canonical = fs::canonicalize(&package.root).unwrap();
        assert_eq!(
            verified_launchers(prefix, prefix, &package, &canonical, true)
                .unwrap()
                .len(),
            3
        );
        package
            .bins
            .insert("example".into(), target.replace('/', "\\").into());
        assert!(verified_launchers(prefix, prefix, &package, &canonical, true).is_ok());
        fs::write(prefix.join("node_modules/not-ours.js"), "other program").unwrap();
        write_cmd("node_modules\\not-ours.js");
        assert!(verified_launchers(prefix, prefix, &package, &canonical, true).is_err());
        write_cmd("node_modules\\@scope\\example\\程序 folder\\cli.js");
        fs::write(
            &posix,
            "#!/bin/sh\nexec node \"$basedir/node_modules/not-ours.js\" \"$@\"\n",
        )
        .unwrap();
        assert!(verified_launchers(prefix, prefix, &package, &canonical, true).is_err());
    }
}
