//! Shared, read-only inventory of native npm and pnpm package manifests.

use super::*;
use crate::inventory::read_stable_regular_file;

const MAX_MANIFEST_BYTES: u64 = 4 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InstallScriptKind {
    Preinstall,
    Install,
    Postinstall,
    /// npm's implicit install step for binding.gyp/gypfile packages.
    ImplicitNodeGyp,
}

impl InstallScriptKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::Preinstall => "preinstall",
            Self::Install => "install",
            Self::Postinstall => "postinstall",
            Self::ImplicitNodeGyp => "implicit node-gyp",
        }
    }
}

#[derive(Debug, Clone)]
pub struct InstalledNpmPackage {
    pub install_key: String,
    pub manifest_name: String,
    pub version: String,
    pub root: PathBuf,
    pub linked: bool,
    pub alias: bool,
    pub scripts: Vec<InstallScriptKind>,
    pub bins: BTreeMap<String, PathBuf>,
    /// Conservative migration guard, including npm's hasInstallScript marker.
    pub native: bool,
}

impl InstalledNpmPackage {
    pub fn registry_package(&self) -> bool {
        !self.linked && !self.alias
    }

    pub fn spec(&self) -> String {
        format!("{}@{}", self.install_key, self.version)
    }
}

#[derive(Debug)]
pub struct InstalledNpmPackageError {
    pub install_key: String,
    pub root: PathBuf,
    pub error: Error,
}

pub type InstalledNpmPackageResult =
    std::result::Result<InstalledNpmPackage, Box<InstalledNpmPackageError>>;

/// Enumerate one node_modules directory, preserving individual read failures.
/// A missing directory is an empty inventory; other enumeration errors fail.
/// Callers choose whether package errors abort migration or become diagnostics.
pub fn scan_node_modules(modules: &Path) -> Result<Vec<InstalledNpmPackageResult>> {
    let entries = match std::fs::read_dir(modules) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(Error::io(modules, error)),
    };
    let mut packages = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|error| Error::io(modules, error))?;
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with('.') || matches!(name.as_str(), "npm" | "corepack") {
            continue;
        }
        let root = entry.path();
        if name.starts_with('@') && root.is_dir() {
            match std::fs::read_dir(&root) {
                Ok(scoped) => {
                    for entry in scoped {
                        let entry = entry.map_err(|error| Error::io(&root, error))?;
                        let key = format!("{name}/{}", entry.file_name().to_string_lossy());
                        packages.push(read_package(key, entry.path()));
                    }
                }
                Err(error) => packages.push(Err(Box::new(InstalledNpmPackageError {
                    install_key: name,
                    error: Error::io(&root, error),
                    root,
                }))),
            }
        } else if root.is_dir() {
            packages.push(read_package(name, root));
        }
    }
    fn key(entry: &InstalledNpmPackageResult) -> &str {
        match entry {
            Ok(package) => &package.install_key,
            Err(error) => &error.install_key,
        }
    }
    packages.sort_by(|left, right| key(left).cmp(key(right)));
    Ok(packages)
}

fn read_package(install_key: String, root: PathBuf) -> InstalledNpmPackageResult {
    decode_package(&install_key, &root).map_err(|error| {
        Box::new(InstalledNpmPackageError {
            install_key,
            root,
            error,
        })
    })
}

fn decode_package(install_key: &str, root: &Path) -> Result<InstalledNpmPackage> {
    let path = root.join("package.json");
    let bytes = read_stable_regular_file(&path, MAX_MANIFEST_BYTES)
        .map_err(|error| Error::io(&path, error))?;
    let manifest: serde_json::Value = serde_json::from_slice(&bytes).map_err(|error| {
        Error::other(format!(
            "invalid package.json in {}: {error}",
            root.display()
        ))
    })?;
    crate::tool::ToolId::parse(&format!("npm:{install_key}"))?;
    let name = manifest["name"].as_str().unwrap_or("");
    // npm link can create junctions on Windows, including at the scope level.
    let linked_dir = |path: &Path| {
        std::fs::symlink_metadata(path)
            .map(|meta| crate::store::dirlink::is_link(&meta))
            .map_err(|error| Error::io(path, error))
    };
    let linked =
        linked_dir(root)? || linked_dir(root.parent().expect("node_modules package parent"))?;
    let mut scripts = Vec::new();
    let mut has_install_script = false;
    for (key, kind) in [
        ("preinstall", InstallScriptKind::Preinstall),
        ("install", InstallScriptKind::Install),
        ("postinstall", InstallScriptKind::Postinstall),
    ] {
        if let Some(script) = manifest["scripts"][key].as_str() {
            // Migration conservatively preserves even empty script declarations.
            has_install_script = true;
            if !script.trim().is_empty() {
                scripts.push(kind);
            }
        }
    }
    let binding_gyp = root.join("binding.gyp");
    let gyp = manifest["gypfile"].as_bool() == Some(true)
        || (manifest["gypfile"].is_null() && binding_gyp.is_file());
    if gyp && !scripts.contains(&InstallScriptKind::Install) {
        scripts.push(InstallScriptKind::ImplicitNodeGyp);
    }
    let native = manifest["gypfile"].as_bool() == Some(true)
        || manifest["hasInstallScript"].as_bool() == Some(true)
        || binding_gyp.exists()
        || has_install_script;
    Ok(InstalledNpmPackage {
        install_key: install_key.into(),
        manifest_name: name.into(),
        version: manifest["version"].as_str().unwrap_or("").into(),
        root: root.into(),
        linked,
        alias: name != install_key,
        scripts,
        bins: manifest_bin_entries(&manifest, name)?.into_iter().collect(),
        native,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(modules: &Path, key: &str, manifest: serde_json::Value) {
        let root = modules.join(key);
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("package.json"), manifest.to_string()).unwrap();
    }

    #[test]
    fn scans_scoped_alias_and_script_metadata_without_requiring_bins() {
        let temp = tempfile::tempdir().unwrap();
        write(
            temp.path(),
            "@scope/alias",
            serde_json::json!({
                "name":"@real/package", "version":"1.2.3", "bin":".\\dist\\cli.js",
                "scripts":{"preinstall":" ", "postinstall":"node setup.js"}
            }),
        );
        write(
            temp.path(),
            "plain",
            serde_json::json!({"name":"plain", "version":"2.0.0"}),
        );
        std::fs::write(temp.path().join("plain/binding.gyp"), "{}").unwrap();
        let entries = scan_node_modules(temp.path()).unwrap();
        let alias = entries[0].as_ref().unwrap();
        assert_eq!(alias.install_key, "@scope/alias");
        assert_eq!(alias.manifest_name, "@real/package");
        assert_eq!(alias.version, "1.2.3");
        assert!(alias.alias && !alias.linked && !alias.registry_package());
        assert_eq!(alias.scripts, [InstallScriptKind::Postinstall]);
        assert_eq!(alias.bins["package"], Path::new("dist/cli.js"));
        let plain = entries[1].as_ref().unwrap();
        assert!(plain.registry_package() && plain.native && plain.bins.is_empty());
        assert_eq!(plain.scripts, [InstallScriptKind::ImplicitNodeGyp]);
    }

    #[test]
    fn keeps_bad_package_errors_beside_healthy_packages() {
        let temp = tempfile::tempdir().unwrap();
        write(
            temp.path(),
            "good",
            serde_json::json!({"name":"good", "version":"1.0.0"}),
        );
        write(
            temp.path(),
            "bad",
            serde_json::json!({"name":"bad", "bin":{"bad":42}}),
        );
        let entries = scan_node_modules(temp.path()).unwrap();
        assert_eq!(entries.len(), 2);
        let bad = entries[0].as_ref().unwrap_err();
        assert_eq!(bad.install_key, "bad");
        assert_eq!(bad.root, temp.path().join("bad"));
        assert!(bad.error.to_string().contains("non-string or empty"));
        assert_eq!(entries[1].as_ref().unwrap().install_key, "good");
    }

    #[test]
    fn empty_bins_are_allowed_only_by_manifest_parser() {
        for manifest in [serde_json::json!({}), serde_json::json!({"bin":{}})] {
            assert!(manifest_bin_entries(&manifest, "pkg").unwrap().is_empty());
            assert!(package_bin_entries(&manifest, "pkg").is_err());
        }
    }

    #[test]
    fn both_bin_entrypoints_reject_unsafe_metadata_on_every_platform() {
        for target in [
            "../outside",
            "..\\outside",
            "/outside",
            "C:\\outside",
            "\\\\server\\file",
            ".",
            "",
        ] {
            let manifest = serde_json::json!({"bin":{"pkg":target}});
            assert!(manifest_bin_entries(&manifest, "pkg").is_err(), "{target}");
            assert!(package_bin_entries(&manifest, "pkg").is_err(), "{target}");
        }
        for name in ["../pkg", "pkg\\cmd", "pkg:cmd", "pkg&cmd", "CON", ""] {
            let manifest = serde_json::json!({"bin":{name:"cli.js"}});
            assert!(manifest_bin_entries(&manifest, "pkg").is_err(), "{name}");
            assert!(package_bin_entries(&manifest, "pkg").is_err(), "{name}");
        }
    }

    #[cfg(windows)]
    #[test]
    fn both_bin_entrypoints_reject_windows_case_collisions() {
        let manifest = serde_json::json!({"bin":{"Pkg":"a.js", "pkg":"b.js"}});
        assert!(manifest_bin_entries(&manifest, "pkg").is_err());
        assert!(package_bin_entries(&manifest, "pkg").is_err());
    }

    #[test]
    fn invalid_manifest_identifies_the_file_and_package() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("broken");
        std::fs::create_dir(&root).unwrap();
        std::fs::write(root.join("package.json"), "{").unwrap();
        let entries = scan_node_modules(temp.path()).unwrap();
        let message = entries[0].as_ref().unwrap_err().error.to_string();
        assert!(message.contains("invalid package.json"), "{message}");
        assert!(message.contains("broken"), "{message}");
    }

    #[test]
    fn package_directory_links_are_not_registry_installations() {
        let temp = tempfile::tempdir().unwrap();
        let modules = temp.path().join("node_modules");
        write(
            temp.path(),
            "external",
            serde_json::json!({"name":"pkg", "version":"1.0.0"}),
        );
        std::fs::create_dir(&modules).unwrap();
        crate::store::dirlink::create(&temp.path().join("external"), &modules.join("pkg")).unwrap();
        let entries = scan_node_modules(&modules).unwrap();
        let package = entries[0].as_ref().unwrap();
        assert!(package.linked && !package.alias && !package.registry_package());
    }

    #[test]
    fn scoped_parent_links_are_recorded_without_losing_install_key() {
        let temp = tempfile::tempdir().unwrap();
        let modules = temp.path().join("node_modules");
        let external = temp.path().join("external");
        write(
            &external,
            "pkg",
            serde_json::json!({"name":"@scope/pkg", "version":"1.0.0"}),
        );
        std::fs::create_dir(&modules).unwrap();
        crate::store::dirlink::create(&external, &modules.join("@scope")).unwrap();
        let entries = scan_node_modules(&modules).unwrap();
        let package = entries[0].as_ref().unwrap();
        assert_eq!(package.install_key, "@scope/pkg");
        assert!(package.linked && !package.alias && !package.registry_package());
    }
}
