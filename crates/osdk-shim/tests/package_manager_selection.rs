#![cfg(unix)]
use std::os::unix::{fs::PermissionsExt, process::CommandExt};
use std::path::{Path, PathBuf};
use std::process::Command;

fn manager(root: &Path, backend: &str, version: &str, value: &str) {
    let install = root.join("installs").join(backend).join(version);
    std::fs::create_dir_all(install.join("bin")).unwrap();
    std::fs::write(install.join(".osdk-complete"), "").unwrap();
    let executable = install.join("bin/npm");
    std::fs::write(&executable, format!("#!/bin/sh\nprintf '{value}\\n'\n")).unwrap();
    std::fs::set_permissions(executable, std::fs::Permissions::from_mode(0o755)).unwrap();
    if backend == "node" {
        let node = install.join("bin/node");
        std::fs::write(&node, format!("#!/bin/sh\nprintf 'v{version}\\n'\n")).unwrap();
        std::fs::set_permissions(node, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
}

fn invoke(root: &Path) -> std::process::Output {
    Command::new(PathBuf::from(env!("CARGO_BIN_EXE_osdk-shim")))
        .arg0("npm")
        .arg("--version")
        .current_dir(root)
        .env_clear()
        .env("HOME", root.join("home"))
        .env("PATH", "/usr/bin:/bin")
        .env("TMPDIR", root.join("tmp"))
        .env("XDG_CONFIG_HOME", root.join("xdg/config"))
        .env("XDG_DATA_HOME", root.join("xdg/data"))
        .env("XDG_CACHE_HOME", root.join("xdg/cache"))
        .env("OSDK_DATA_DIR", root.join("data"))
        .env("OSDK_CONFIG_DIR", root.join("config"))
        .env("OSDK_CACHE_DIR", root.join("cache"))
        .env("OSDK_STORE_DIR", root.join("store"))
        .env("OSDK_INSTALL_DIR", root.join("installs"))
        .env("CARGO_HOME", root.join("cargo"))
        .env("RUSTUP_HOME", root.join("rustup"))
        .env("CARGO_TARGET_DIR", root.join("target"))
        .output()
        .unwrap()
}

#[test]
fn node_bundled_and_explicit_npm_use_the_same_selection_boundary() {
    for (bundled, independent, selected, expected) in [
        ("11.16.0", "12.1.0", false, "11.16.0"),
        ("12.1.0", "11.16.0", false, "12.1.0"),
        ("11.16.0", "12.1.0", true, "12.1.0"),
    ] {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        manager(root, "node", "20.0.0", bundled);
        manager(root, "npm", independent, independent);
        std::fs::create_dir_all(root.join("config")).unwrap();
        let selection = if selected {
            format!("npm='{independent}'\n")
        } else {
            String::new()
        };
        std::fs::write(
            root.join("config/config.toml"),
            format!("[tools]\nnode='20.0.0'\n{selection}"),
        )
        .unwrap();
        let output = invoke(root);
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(String::from_utf8_lossy(&output.stdout).trim(), expected);
    }
}

#[test]
fn a_missing_explicit_npm_pin_does_not_execute_an_installed_candidate() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    manager(root, "npm", "12.1.0", "wrong-candidate");
    std::fs::create_dir_all(root.join("config")).unwrap();
    std::fs::write(root.join("config/config.toml"), "[tools]\nnpm='8.19.4'\n").unwrap();
    let output = invoke(root);
    assert!(!output.status.success());
    assert!(output.stdout.is_empty());
    assert!(String::from_utf8_lossy(&output.stderr).contains("8.19.4"));
}

#[test]
fn system_global_diagnosis_preserves_the_child_exit_code() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let native = root.join("native/bin");
    std::fs::create_dir_all(&native).unwrap();
    for (name, script) in [
        ("node", "#!/bin/sh\nprintf 'v26.15.0\\n'\n"),
        (
            "npm",
            "#!/bin/sh\nif [ \"$1\" = '--version' ]; then printf '12.1.0\\n'; exit 0; fi\nexit 7\n",
        ),
    ] {
        let path = native.join(name);
        std::fs::write(&path, script).unwrap();
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    std::fs::create_dir_all(root.join("config")).unwrap();
    std::fs::write(
        root.join("config/config.toml"),
        "[settings.precedence]\ntool_order=['system','osdk']\n",
    )
    .unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_osdk-shim"))
        .arg0("npm")
        .args(["install", "-g", "fixture"])
        .current_dir(root)
        .env_clear()
        .env("HOME", root.join("home"))
        .env("PATH", format!("{}:/usr/bin:/bin", native.display()))
        .env("OSDK_DATA_DIR", root.join("data"))
        .env("OSDK_CONFIG_DIR", root.join("config"))
        .env("OSDK_CACHE_DIR", root.join("cache"))
        .env("OSDK_STORE_DIR", root.join("store"))
        .env("OSDK_INSTALL_DIR", root.join("installs"))
        .env("TMPDIR", root.join("tmp"))
        .env("XDG_CONFIG_HOME", root.join("xdg/config"))
        .env("XDG_DATA_HOME", root.join("xdg/data"))
        .env("XDG_CACHE_HOME", root.join("xdg/cache"))
        .env("CARGO_HOME", root.join("cargo"))
        .env("RUSTUP_HOME", root.join("rustup"))
        .env("CARGO_TARGET_DIR", root.join("target"))
        .env("npm_config_offline", "true")
        .env("npm_config_prefix", root.join("native prefix"))
        .output()
        .unwrap();
    assert_eq!(
        output.status.code(),
        Some(7),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}
