use std::path::{Path, PathBuf};
use std::process::Command;

fn isolated_command(root: &Path, cwd: &Path) -> Command {
    isolated_command_with(&PathBuf::from(env!("CARGO_BIN_EXE_osdk")), root, cwd)
}

fn resolve_json(root: &Path, cwd: &Path, name: &str) -> serde_json::Value {
    let output = isolated_command(root, cwd)
        .args(["which", name, "--json"])
        .env("FIXTURE_PRIVATE_TOKEN", "not-for-output")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{name}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(!String::from_utf8_lossy(&output.stdout).contains("not-for-output"));
    serde_json::from_slice(&output.stdout).unwrap()
}

#[cfg(unix)]
#[test]
fn resolve_json_reports_managed_go_without_running_it() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let install = root.join("installs/go/1.24.1");
    let executable = install.join("bin/go");
    let touched = root.join("ran");
    write_executable(
        &executable,
        &format!("#!/bin/sh\necho ran > '{}'\nexit 7\n", touched.display()),
    );
    std::fs::write(install.join(".osdk-complete"), "").unwrap();
    std::fs::write(root.join("osdk.toml"), "[tools]\ngo='1.24.1'\n").unwrap();
    let info = resolve_json(root, root, "go");
    assert_eq!(info["schema_version"], 1);
    assert_eq!(info["selection"], "managed");
    assert_eq!(info["backend"], "go");
    assert_eq!(info["executable"], executable.to_str().unwrap());
    assert!(info["install_roots"]
        .as_array()
        .unwrap()
        .contains(&serde_json::json!(install)));
    assert_eq!(info["runtime_env"]["GOROOT"], install.to_str().unwrap());
    assert_eq!(info["argv_prefix"], serde_json::json!([]));
    assert!(!touched.exists());
    let plain = isolated_command(root, root)
        .args(["which", "go"])
        .output()
        .unwrap();
    assert!(plain.status.success());
    assert_eq!(
        String::from_utf8_lossy(&plain.stdout).trim(),
        executable.to_str().unwrap()
    );
    assert!(!touched.exists());
}

#[cfg(unix)]
#[test]
fn resolve_json_global_runtime_and_collisions_are_reported_without_creating_cache() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let node = root.join("installs/node/24.18.1");
    let global = root.join("data/global/npm");
    let bin = global.join("bin");
    let touched = root.join("executed");
    write_executable(
        &node.join("bin/node"),
        &format!("#!/bin/sh\necho node > '{}'\nexit 9\n", touched.display()),
    );
    std::fs::write(node.join(".osdk-complete"), "").unwrap();
    let entry = bin.join("sample-app");
    write_executable(
        &entry,
        &format!("#!/usr/bin/env node\n// {}\n", touched.display()),
    );
    write_executable(&bin.join("node"), "#!/bin/sh\nexit 11\n");
    std::fs::write(root.join("osdk.toml"), "[tools]\nnode='24.18.1'\n").unwrap();
    let info = resolve_json(root, root, "sample-app");
    assert_eq!(info["selection"], "global");
    assert_eq!(info["executable"], entry.to_str().unwrap());
    assert_eq!(info["bin_dirs"][0], bin.to_str().unwrap());
    assert_eq!(info["launcher_overrides"][0]["name"], "node");
    assert_eq!(
        info["launcher_overrides"][0]["executable"],
        node.join("bin/node").to_str().unwrap()
    );
    assert!(info["install_roots"]
        .as_array()
        .unwrap()
        .contains(&serde_json::json!(global)));
    assert!(info["install_roots"]
        .as_array()
        .unwrap()
        .contains(&serde_json::json!(node)));
    assert!(!root.join("cache/node-runtime-path").exists());
    assert!(!touched.exists());
}

#[cfg(unix)]
#[test]
fn resolve_json_system_and_host_fallback_do_not_probe_the_executable() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let executable = root.join("external/bin/node");
    let log = root.join("probed");
    write_executable(
        &executable,
        &format!("#!/bin/sh\necho probed > '{}'\nexit 9\n", log.display()),
    );
    std::fs::create_dir_all(root.join("config")).unwrap();
    let config = root.join("config/config.toml");
    std::fs::write(&config, "[settings.precedence]\ntool_order=['system']\n").unwrap();
    let query = || {
        let output = isolated_command(root, root)
            .args(["which", "node", "--json"])
            .env("PATH", executable.parent().unwrap())
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        serde_json::from_slice::<serde_json::Value>(&output.stdout).unwrap()
    };
    let info = query();
    assert_eq!(info["executable"], executable.to_str().unwrap());
    assert_eq!(info["selection"], "system");
    assert_eq!(info["requires_verification"], true);
    assert!(!log.exists());
    std::fs::remove_file(config).unwrap();
    let info = query();
    assert_eq!(info["selection"], "host");
    assert!(!log.exists());
    let unknown = isolated_command(root, root)
        .args(["which", "not-installed-fixture", "--json"])
        .output()
        .unwrap();
    assert!(!unknown.status.success());
    assert!(unknown.stdout.is_empty());
}

#[cfg(windows)]
#[test]
fn which_resolves_windows_exe_without_launching_it() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let executable = root.join("installs/go/1.24.1/bin/go.exe");
    std::fs::create_dir_all(executable.parent().unwrap()).unwrap();
    // Intentionally not a runnable PE file: a query must never invoke it.
    std::fs::write(&executable, b"not an executable").unwrap();
    std::fs::write(
        executable
            .parent()
            .unwrap()
            .parent()
            .unwrap()
            .join(".osdk-complete"),
        b"",
    )
    .unwrap();
    std::fs::write(root.join("osdk.toml"), "[tools]\ngo='1.24.1'\n").unwrap();
    for name in ["go", "go.exe"] {
        let info = resolve_json(root, root, name);
        assert_eq!(info["selection"], "managed");
        assert_eq!(
            dunce::canonicalize(Path::new(info["executable"].as_str().unwrap())).unwrap(),
            dunce::canonicalize(&executable).unwrap()
        );
    }
}

fn isolated_command_with(program: &Path, root: &Path, cwd: &Path) -> Command {
    let mut command = Command::new(program);
    command
        .current_dir(cwd)
        .env_clear()
        .env("HOME", root.join("home"))
        .env("USERPROFILE", root.join("home"))
        .env("PATH", "")
        .env("OSDK_DATA_DIR", root.join("data"))
        .env("OSDK_CACHE_DIR", root.join("cache"))
        .env("OSDK_CONFIG_DIR", root.join("config"))
        .env("OSDK_STORE_DIR", root.join("store"))
        .env("OSDK_INSTALL_DIR", root.join("installs"))
        .env("CARGO_HOME", root.join("cargo"))
        .env("RUSTUP_HOME", root.join("rustup"));
    command
}

#[cfg(unix)]
fn write_executable(path: &Path, contents: &str) {
    use std::os::unix::fs::PermissionsExt;

    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, contents).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
}

#[cfg(unix)]
#[test]
fn which_resolves_global_canonical_dynamic_install() {
    let temporary = tempfile::tempdir().unwrap();
    let project = temporary.path().join("project");
    let log = temporary.path().join("global.log");
    std::fs::create_dir_all(&project).unwrap();
    std::fs::create_dir_all(temporary.path().join("config")).unwrap();
    std::fs::write(
        temporary.path().join("config/config.toml"),
        "[tools]\n\"npm:fixture-cli\" = { version = \"1.2.3\", installer = \"pnpm\", __osdk_node_version = \"1.0.0\" }\nnode = \"1.0.0\"\n",
    )
    .unwrap();
    let global_options = std::collections::BTreeMap::from([("installer".into(), "pnpm".into())]);
    let global_identity = dynamic_npm_identity(
        "npm:fixture-cli",
        "1.2.3",
        osdk_core::tool::InstallScope::Global,
        &global_options,
        Some("1.0.0"),
    );
    let global_root =
        osdk_core::dirs::InstallLocator::new(&test_dirs(temporary.path()), global_identity.clone())
            .unwrap()
            .install_root()
            .to_path_buf();
    write_executable(
        &global_root.join("bin/fixture-cli"),
        &format!(
            "#!/bin/sh\nprintf '%s|%s\\n' \"$(command -v node)\" \"$(command -v fixture-cli)\" > {}\n",
            log.display()
        ),
    );
    let mut manifest =
        osdk_core::inventory::DynamicToolManifest::from_identity(global_identity).unwrap();
    manifest.bins = vec![osdk_core::inventory::DynamicToolBin {
        name: "fixture-cli".into(),
        path: "bin/fixture-cli".into(),
        ..Default::default()
    }];
    manifest.write_atomic(&global_root).unwrap();
    // A pnpm global install materializes under `pnpm-global/`, not in a
    // synthetic `project/`: that is where both the package manifest and the
    // native lock are looked up. Writing the npm-style layout here made the
    // evidence check find neither and refuse the install.
    let global_project = global_root.join("pnpm-global/global/5");
    let global_package = global_project.join("node_modules/fixture-cli");
    std::fs::create_dir_all(&global_package).unwrap();
    std::fs::write(
        global_package.join("package.json"),
        r#"{"name":"fixture-cli","version":"1.2.3"}"#,
    )
    .unwrap();
    let native_lock = global_project.join("pnpm-lock.yaml");
    std::fs::write(&native_lock, b"fixture").unwrap();
    let native_lock_sha256 =
        osdk_core::pipeline::verify::hash_file(&native_lock, osdk_core::pipeline::HashAlgo::Sha256)
            .unwrap();
    std::fs::write(
        global_root.join(".osdk-npm-receipt.json"),
        format!(
            r#"{{"schema":1,"provider":"npm-package","package":"fixture-cli","installer":"pnpm","node_version":"1.0.0","build_policy":"deny","native_lock_format":"pnpm-v9","native_lock_sha256":{native_lock_sha256:?}}}"#
        ),
    )
    .unwrap();
    std::fs::write(global_root.join(".osdk-complete"), b"").unwrap();
    write_executable(
        &temporary.path().join("installs/node/1.0.0/bin/node"),
        "#!/bin/sh\nexit 0\n",
    );
    std::fs::write(
        temporary.path().join("installs/node/1.0.0/.osdk-complete"),
        b"",
    )
    .unwrap();

    let info = resolve_json(temporary.path(), &project, "fixture-cli");
    assert_eq!(info["backend"], "npm:fixture-cli");
    assert_eq!(info["selection"], "managed");
    // Validated dynamic installs canonicalize the root. macOS TempDir may
    // use /var while the selected install correctly reports /private/var.
    // Compare the actual filesystem identities, preserving the exact
    // fixture binary and installation-root checks.
    let expected_executable = dunce::canonicalize(global_root.join("bin/fixture-cli")).unwrap();
    assert_eq!(
        dunce::canonicalize(info["executable"].as_str().unwrap()).unwrap(),
        expected_executable
    );
    assert_eq!(
        Path::new(info["real_executable"].as_str().unwrap()),
        expected_executable
    );
    let expected_root = dunce::canonicalize(&global_root).unwrap();
    assert!(info["install_roots"]
        .as_array()
        .unwrap()
        .iter()
        .any(|root| {
            dunce::canonicalize(root.as_str().unwrap()).is_ok_and(|path| path == expected_root)
        }));
    assert!(!log.exists());
}

#[cfg(unix)]
fn test_dirs(root: &Path) -> osdk_core::dirs::Dirs {
    osdk_core::dirs::Dirs::resolve_from(|key| match key {
        "OSDK_DATA_DIR" => Some(root.join("data").display().to_string()),
        "OSDK_CACHE_DIR" => Some(root.join("cache").display().to_string()),
        "OSDK_CONFIG_DIR" => Some(root.join("config").display().to_string()),
        "OSDK_STORE_DIR" => Some(root.join("store").display().to_string()),
        "OSDK_INSTALL_DIR" => Some(root.join("installs").display().to_string()),
        _ => None,
    })
    .unwrap()
}

#[cfg(unix)]
fn dynamic_npm_identity(
    backend_id: &str,
    version: &str,
    scope: osdk_core::tool::InstallScope,
    options: &std::collections::BTreeMap<String, String>,
    node_version: Option<&str>,
) -> osdk_core::tool::InstallIdentity {
    let options = options.clone();
    let dependencies = node_version
        .map(|version| {
            vec![osdk_core::tool::InstallDependency {
                kind: osdk_core::tool::InstallDependencyKind::Runtime,
                id: "node".into(),
                version: version.into(),
                identity: None,
            }]
        })
        .unwrap_or_default();
    osdk_core::tool::InstallIdentity::new(
        backend_id,
        version,
        osdk_core::platform::Platform::current().to_string(),
        scope,
        &options,
        dependencies,
        std::collections::BTreeMap::new(),
    )
    .unwrap()
}
