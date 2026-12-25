use std::path::{Path, PathBuf};
use std::process::Command;

#[cfg(unix)]
use std::{
    io::{Read, Write},
    net::{TcpListener, TcpStream},
    process::Stdio,
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        Arc, Mutex,
    },
    thread::{self, JoinHandle},
    time::Duration,
};

fn shim() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_osdk-shim"))
}

fn resolve_json(root: &Path, cwd: &Path, name: &str) -> serde_json::Value {
    let output = isolated_command(root, cwd)
        .args(["--resolve-json", name])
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
    // The reserved flag is only for direct invocation; tools still receive their own flags.
    use std::os::unix::process::CommandExt;
    let ordinary = isolated_command(root, root)
        .arg0("go")
        .arg("--resolve-json")
        .output()
        .unwrap();
    assert_eq!(ordinary.status.code(), Some(7));
    assert!(touched.exists());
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
            .args(["--resolve-json", "node"])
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
        .args(["--resolve-json", "not-installed-fixture"])
        .output()
        .unwrap();
    assert!(!unknown.status.success());
    assert!(unknown.stdout.is_empty());
}

#[cfg(unix)]
#[test]
fn system_target_shim_executes_external_node_once_and_preserves_exit() {
    use std::os::unix::process::CommandExt;
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let bin = root.join("external/bin");
    let log = root.join("calls");
    write_executable(&bin.join("node"), &format!("#!/bin/sh\nif [ \"$1\" = '--version' ]; then echo v22.3.0; exit 0; fi\necho entered >> '{}'\nexit 7\n", log.display()));
    std::fs::create_dir_all(root.join("config")).unwrap();
    std::fs::write(
        root.join("config/config.toml"),
        "[settings.precedence]\ntool_order=['system']\n",
    )
    .unwrap();
    let output = isolated_command(root, root)
        .arg0("node")
        .arg("run-once")
        .env("PATH", &bin)
        .output()
        .unwrap();
    assert_eq!(
        output.status.code(),
        Some(7),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(std::fs::read_to_string(log).unwrap(), "entered\n");
    assert!(!root.join("installs/node").exists());
}

#[cfg(unix)]
#[test]
fn system_target_pnpm_shim_selects_external_node_and_keeps_native_home() {
    use std::os::unix::process::CommandExt;
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let bin = root.join("external/bin");
    write_executable(&bin.join("node"), "#!/bin/sh\nif [ \"$1\" = '--version' ]; then echo v22.3.0; else echo EXTERNAL_NODE; echo \"$PNPM_HOME\"; fi\n");
    write_executable(
        &bin.join("pnpm"),
        "#!/bin/sh\nif [ \"$1\" = '--version' ]; then echo 10.0.0; else exec node run; fi\n",
    );
    std::fs::create_dir_all(root.join("config")).unwrap();
    std::fs::write(
        root.join("config/config.toml"),
        "[settings.precedence]\ntool_order=['system']\n",
    )
    .unwrap();
    let output = isolated_command(root, root)
        .arg0("pnpm")
        .arg("run")
        .env("PATH", &bin)
        .env("PNPM_HOME", root.join("native-home"))
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("EXTERNAL_NODE"));
    assert!(stdout.contains("native-home"));
    assert!(!root.join("installs").exists());
    for original_present in [true, false] {
        let restored = isolated_command(root, root)
            .arg0("pnpm")
            .arg("run")
            .env("PATH", &bin)
            .env("PNPM_HOME", root.join("stale-osdk-home"))
            .env("OSDK_MANAGED_ENV", "PNPM_HOME")
            .env(
                "OSDK_ORIG_PNPM_HOME_PRESENT",
                if original_present { "1" } else { "0" },
            )
            .env("OSDK_ORIG_PNPM_HOME", root.join("native-home"))
            .output()
            .unwrap();
        assert!(
            restored.status.success(),
            "{}",
            String::from_utf8_lossy(&restored.stderr)
        );
        let text = String::from_utf8_lossy(&restored.stdout);
        assert!(!text.contains("stale-osdk-home"), "{text}");
        assert_eq!(text.contains("native-home"), original_present, "{text}");
    }
}

#[cfg(unix)]
#[test]
fn system_package_manager_shims_use_shared_npm_commands_with_managed_node() {
    use std::os::unix::process::CommandExt;

    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let install = root.join("installs/node/24.18.1");
    let managed = install.join("bin");
    let system = root.join("external/bin");
    let shared = root.join("data/global/npm/bin");
    write_executable(&managed.join("node"), "#!/bin/sh\necho v24.18.1\n");
    std::fs::write(install.join(".osdk-complete"), "").unwrap();
    write_executable(&managed.join("codex"), "#!/bin/sh\necho LEGACY\n");
    write_executable(&shared.join("codex"), "#!/bin/sh\necho SHARED\n");
    write_executable(&shared.join("node"), "#!/bin/sh\necho WRONG_NODE\n");
    std::fs::write(
        root.join("osdk.toml"),
        "[tools]\nnode='24.18.1'\n[settings.precedence]\ntool_order=['osdk','system']\n",
    )
    .unwrap();

    for manager in ["pnpm", "npm", "yarn"] {
        write_executable(
            &system.join(manager),
            &format!(
                "#!/bin/sh\nif [ \"$1\" = '--version' ]; then echo 10.0.0; exit 0; fi\n\
                 printf '%s\\n' '{manager}:system' \"$(node --version)\" \"$(command -v codex)\"\nexec codex\n"
            ),
        );
        let path = std::env::join_paths([&system, &shared]).unwrap();
        let output = isolated_command(root, root)
            .arg0(manager)
            .arg("run")
            .env("PATH", path)
            .output()
            .unwrap();
        assert!(output.status.success(), "{manager}: {output:?}");
        assert_eq!(
            String::from_utf8(output.stdout).unwrap(),
            format!(
                "{manager}:system\nv24.18.1\n{}\nSHARED\n",
                shared.join("codex").display()
            ),
        );
    }
    assert!(managed.join("codex").is_file());
}

fn isolated_command(root: &Path, cwd: &Path) -> Command {
    isolated_command_with(&shim(), root, cwd)
}

#[cfg(unix)]
#[test]
fn cargo_shim_passes_the_selected_rust_toolchain_to_the_proxy() {
    use std::os::unix::process::CommandExt;

    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let linked = root.join("local-sysroot");
    std::fs::create_dir_all(linked.join("bin")).unwrap();
    std::fs::create_dir_all(root.join("data/rustup/toolchains/1.98.0-local-dev")).unwrap();
    for version in ["local-dev", "1.98.0-local-dev"] {
        let marker = root.join("installs/rust").join(version);
        std::fs::create_dir_all(&marker).unwrap();
        std::fs::write(marker.join(".osdk-complete"), b"").unwrap();
    }
    std::fs::write(
        root.join("installs/rust/local-dev/.osdk-linked"),
        linked.to_str().unwrap(),
    )
    .unwrap();
    write_executable(
        &root.join("data/cargo/bin/cargo"),
        "#!/bin/sh\nprintf '%s|%s\\n' \"$RUSTUP_TOOLCHAIN\" \"$*\"\n",
    );

    for version in ["local-dev", "1.98.0-local-dev"] {
        std::fs::write(
            root.join("osdk.toml"),
            format!("[tools]\nrust = '{version}'\n"),
        )
        .unwrap();
        let output = isolated_command(root, root)
            .arg0("cargo")
            .args(["build", "--offline"])
            .env("RUSTUP_TOOLCHAIN", "stable")
            .output()
            .unwrap();
        assert!(output.status.success(), "{:?}", output);
        assert_eq!(
            String::from_utf8(output.stdout).unwrap(),
            format!("{version}|build --offline\n")
        );
    }
}

#[test]
#[cfg(unix)]
fn cargo_shim_uses_stable_rustc_when_a_local_toolchain_is_also_registered() {
    use std::os::unix::process::CommandExt;

    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let host_stable = format!(
        "stable-{}",
        osdk_core::platform::Platform::current().llvm_triple()
    );
    let toolchains = root.join("data/rustup/toolchains");
    write_executable(
        &root.join("data/cargo/bin/cargo"),
        "#!/bin/sh\nexec \"$RUSTUP_HOME/toolchains/$RUSTUP_TOOLCHAIN/bin/rustc\" \"$@\"\n",
    );
    for (name, release) in [
        ("stable", "1.97.1"),
        (&host_stable, "1.97.1"),
        ("vendor-dev", "1.98.0"),
    ] {
        write_executable(
            &toolchains.join(name).join("bin/rustc"),
            &format!("#!/bin/sh\nprintf '%s|%s\\n' 'rustc {release}' \"$*\"\n"),
        );
    }
    let installs = root.join("installs/rust");
    std::fs::create_dir_all(installs.join("vendor-dev")).unwrap();
    std::fs::write(installs.join("vendor-dev/.osdk-complete"), b"").unwrap();
    std::fs::write(
        installs.join("vendor-dev/.osdk-linked"),
        toolchains.join("vendor-dev").to_str().unwrap(),
    )
    .unwrap();
    std::fs::write(root.join("osdk.toml"), "[tools]\nrust = 'stable'\n").unwrap();

    for stable_marker in ["stable", &host_stable] {
        let marker = installs.join(stable_marker);
        std::fs::create_dir_all(&marker).unwrap();
        std::fs::write(marker.join(".osdk-complete"), b"").unwrap();
        let output = isolated_command(root, root)
            .arg0("cargo")
            .args(["build", "--offline"])
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        assert_eq!(
            String::from_utf8(output.stdout).unwrap(),
            "rustc 1.97.1|build --offline\n",
            "{stable_marker}"
        );
        std::fs::remove_dir_all(marker).unwrap();
        std::fs::remove_dir_all(toolchains.join(stable_marker)).unwrap();
    }
    let missing = isolated_command(root, root).arg0("cargo").output().unwrap();
    assert!(!missing.status.success(), "{missing:?}");
    assert!(
        String::from_utf8_lossy(&missing.stderr).contains("rust@stable` is not installed"),
        "{missing:?}"
    );
}

#[cfg(unix)]
#[test]
fn cargo_shim_honors_the_host_configured_in_the_isolated_rustup_home() {
    use std::os::unix::process::CommandExt;

    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let rustup = root.join("data/rustup");
    let configured_channel = "stable-i686-pc-windows-gnu";
    std::fs::create_dir_all(rustup.join("toolchains").join(configured_channel)).unwrap();
    std::fs::write(root.join("osdk.toml"), "[tools]\nrust = 'stable'\n").unwrap();
    write_executable(
        &root.join("data/cargo/bin/cargo"),
        "#!/bin/sh\nprintf '%s\\n' \"$RUSTUP_TOOLCHAIN\"\n",
    );

    for (version, setting) in [
        ("stable", "default_host_tuple"),
        (configured_channel, "default_host_triple"),
    ] {
        std::fs::write(
            rustup.join("settings.toml"),
            format!("{setting} = 'i686-pc-windows-gnu'\n"),
        )
        .unwrap();
        let marker = root.join("installs/rust").join(version);
        std::fs::create_dir_all(&marker).unwrap();
        std::fs::write(marker.join(".osdk-complete"), "").unwrap();
        let output = isolated_command(root, root)
            .arg0("cargo")
            .arg("--version")
            .output()
            .unwrap();
        assert!(output.status.success(), "{version}: {output:?}");
        assert_eq!(
            String::from_utf8(output.stdout).unwrap(),
            format!("{version}\n")
        );
        std::fs::remove_dir_all(marker).unwrap();
    }
}

#[cfg(unix)]
#[test]
fn cargo_shim_uses_the_rustup_directory_for_a_short_toolchain_name() {
    use std::os::unix::process::CommandExt;

    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let rustup = root.join("data/rustup");
    let full_name = "stable-x86_64-unknown-linux-gnu";
    std::fs::create_dir_all(&rustup).unwrap();
    std::fs::write(
        rustup.join("settings.toml"),
        "default_host_tuple = 'x86_64-unknown-linux-gnu'\n",
    )
    .unwrap();
    let actual = rustup.join("toolchains").join(full_name);
    write_executable(&actual.join("bin/rustc"), "#!/bin/sh\nexit 0\n");
    std::fs::create_dir_all(rustup.join("toolchains/stable-gnu-x86_64-unknown-linux-gnu/bin"))
        .unwrap();
    write_executable(
        &root.join("data/cargo/bin/rustup"),
        "#!/bin/sh\nset -eu\ncase \"$*\" in\n  'which --toolchain stable-gnu rustc'|'which --toolchain stable-x86_64-unknown-linux-gnu rustc') ;;\n  *) exit 98 ;;\nesac\n[ \"$RUSTUP_AUTO_INSTALL\" = 0 ]\nrustc=\"$RUSTUP_HOME/toolchains/stable-x86_64-unknown-linux-gnu/bin/rustc\"\n[ -f \"$rustc\" ]\nprintf '%s\\n' \"$rustc\"\n",
    );
    write_executable(
        &root.join("data/cargo/bin/cargo"),
        "#!/bin/sh\ncase \":$PATH:\" in *\":$RUSTUP_HOME/toolchains/stable-x86_64-unknown-linux-gnu/bin:\"*) printf '%s\\n' \"$RUSTUP_TOOLCHAIN\";; *) exit 99;; esac\n",
    );
    let run = || {
        isolated_command(root, root)
            .arg0("cargo")
            .arg("--version")
            .env("RUSTUP_AUTO_INSTALL", "1")
            .output()
            .unwrap()
    };
    for (registered, requested) in [
        ("stable-gnu", "stable"),
        ("stable", "stable-gnu"),
        (full_name, "stable-gnu"),
    ] {
        let marker = root.join("installs/rust").join(registered);
        std::fs::create_dir_all(&marker).unwrap();
        std::fs::write(marker.join(".osdk-complete"), "").unwrap();
        std::fs::write(
            root.join("osdk.toml"),
            format!("[tools]\nrust = '{requested}'\n"),
        )
        .unwrap();
        let installed = run();
        assert!(
            installed.status.success(),
            "{registered} <- {requested}: {installed:?}"
        );
        assert_eq!(
            installed.stdout,
            format!("{registered}\n").as_bytes(),
            "{registered} <- {requested}"
        );
        std::fs::remove_dir_all(marker).unwrap();
    }

    let linked = root.join("installs/rust/vendor-dev");
    std::fs::create_dir_all(&linked).unwrap();
    std::fs::write(linked.join(".osdk-complete"), "").unwrap();
    std::fs::write(linked.join(".osdk-linked"), actual.to_str().unwrap()).unwrap();
    std::fs::write(root.join("osdk.toml"), "[tools]\nrust = 'stable'\n").unwrap();
    let custom = run();
    assert_eq!(custom.status.code(), Some(1), "{custom:?}");
    assert!(
        String::from_utf8_lossy(&custom.stderr).contains("rust@stable` is not installed"),
        "{custom:?}"
    );
    std::fs::remove_dir_all(linked).unwrap();

    std::fs::remove_dir_all(actual).unwrap();
    let marker = root.join("installs/rust/stable-gnu");
    std::fs::create_dir_all(&marker).unwrap();
    std::fs::write(marker.join(".osdk-complete"), "").unwrap();
    std::fs::write(root.join("osdk.toml"), "[tools]\nrust = 'stable'\n").unwrap();
    let missing = run();
    assert_eq!(missing.status.code(), Some(1), "{missing:?}");
    assert!(
        String::from_utf8_lossy(&missing.stderr).contains("rust@stable` is not installed"),
        "{missing:?}"
    );
}

#[cfg(unix)]
#[test]
fn cargo_shim_does_not_start_rustup_for_a_missing_toolchain() {
    use std::os::unix::process::CommandExt;

    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let marker = root.join("installs/rust/1.98.0");
    std::fs::create_dir_all(&marker).unwrap();
    std::fs::write(marker.join(".osdk-complete"), b"").unwrap();
    std::fs::create_dir_all(root.join("data/rustup/toolchains/1.98.0-decoy")).unwrap();
    std::fs::write(root.join("osdk.toml"), "[tools]\nrust = '1.98.0'\n").unwrap();
    write_executable(
        &root.join("data/cargo/bin/cargo"),
        "#!/bin/sh\nprintf 'rustup proxy launched\\n' >&2\nexit 99\n",
    );

    let output = isolated_command(root, root)
        .arg0("cargo")
        .arg("--version")
        .env("OSDK_OFFLINE", "true")
        .env("RUSTUP_AUTO_INSTALL", "1")
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("rust@1.98.0` is not installed"), "{stderr}");
    assert!(marker.join(".osdk-complete").is_file());
}

#[test]
fn shim_honors_registry_approval_with_foreign_system_packages() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let config = root.join("osdk.toml");
    let registry =
        "[tools]\nnode = '1.0.0'\n[registries.npm]\ndefault = 'https://registry.example.test/'\n";
    std::fs::write(&config, registry).unwrap();
    osdk_core::trust::trust(&root.join("config"), &config).unwrap();

    // The CLI's existing approval survives adding a package for another OS.
    // In standalone shim builds the old hash included the entire sys table.
    let foreign_package = if cfg!(target_os = "linux") {
        "'winget:Example' = { when = { os = 'windows' } }"
    } else {
        "'apt:bubblewrap' = { when = { os = 'linux' } }"
    };
    let contents = format!("{registry}[sys.pkg]\n{foreign_package}\n");
    std::fs::write(&config, &contents).unwrap();
    let run = || {
        let output = isolated_command(root, root)
            .args(["node", "--version"])
            .env("OSDK_LANG", "en")
            .output()
            .unwrap();
        String::from_utf8(output.stderr).unwrap()
    };
    // The install directory is deliberately empty. Reaching tool lookup
    // proves the shim accepted the record before trying to launch Node.
    let message = run();
    assert!(
        message.contains("node@1.0.0` is not installed"),
        "{message}"
    );

    std::fs::write(
        &config,
        contents.replace("registry.example", "other.example"),
    )
    .unwrap();
    let message = run();
    assert!(
        message.contains("project config is not trusted"),
        "{message}"
    );
}

fn isolated_command_with(program: &Path, root: &Path, cwd: &Path) -> Command {
    let mut command = Command::new(program);
    command
        .current_dir(cwd)
        .env_clear()
        .env("HOME", root.join("home"))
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
#[test]
fn unselected_ordinary_shims_use_published_commands_without_probes() {
    use std::os::unix::ffi::OsStringExt;

    let cases: &[(&str, &str, &str, &[&str])] = &[
        (
            "python",
            "3.13.1",
            "bin",
            &["python", "python3", "pip", "pip3"],
        ),
        ("java", "21.0.2", "bin", &["java", "javac", "jar", "jlink"]),
        ("rust", "1.85.0", "", &["cargo", "rustc", "rustfmt"]),
        ("maven", "3.9.9", "bin", &["mvn"]),
        ("pnpm", "10.11.0", "bin", &["pnpm", "pnpx"]),
        ("yarn", "1.22.22", "bin", &["yarn", "yarnpkg"]),
    ];
    for (backend, version, subdir, commands) in cases {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let dirs = test_dirs(root);
        let host = root.join("host tools");
        let project = root.join("managed");
        let outside = root.join("outside");
        let pinned = root.join("uninstalled");
        for directory in [&project, &outside, &pinned] {
            std::fs::create_dir_all(directory).unwrap();
        }
        std::fs::write(
            project.join("osdk.toml"),
            format!("[tools]\n{backend}='{version}'\n"),
        )
        .unwrap();
        std::fs::write(
            pinned.join("osdk.toml"),
            format!("[tools]\n{backend}='99.99.99'\n"),
        )
        .unwrap();
        let install = dirs.install_path(backend, version);
        let managed_bin = if *backend == "rust" {
            dirs.rustup_home()
                .join("toolchains")
                .join(version)
                .join("bin")
        } else {
            install.join(subdir)
        };
        std::fs::create_dir_all(&install).unwrap();
        std::fs::write(install.join(".osdk-complete"), b"").unwrap();
        let calls = root.join("calls");
        let shims = dirs.shims();
        let path = std::env::join_paths([&shims, &managed_bin, &host]).unwrap();
        let no_host = std::env::join_paths([&shims, &managed_bin]).unwrap();
        for name in *commands {
            write_executable(&managed_bin.join(name), "#!/bin/sh\nprintf 'managed\\n'\n");
            write_executable(
                &host.join(name),
                r#"#!/bin/sh
printf '%s\n' "$1" >> "$CALLS"
[ "$1" != "--version" ] || exit 77
IFS= read -r line
printf '%s\n' "$0" "$@" "$line" "$MARKER" "$CARGO_HOME"
printf 'host stderr\n' >&2
exit 29
"#,
            );
            osdk_core::shim::generate_shim(&dirs, name, &shim()).unwrap();
            let command = |cwd: &Path, path: &std::ffi::OsStr| {
                let mut command = isolated_command_with(Path::new(name), root, cwd);
                command
                    .env("PATH", path)
                    .env("OSDK_ADDED_PATH", &managed_bin)
                    .env("CALLS", &calls)
                    .env("MARKER", "native environment");
                command
            };
            if !matches!(*name, "pnpm" | "pnpx" | "yarn" | "yarnpkg") {
                let before = command(&project, &path).output().unwrap();
                assert_eq!(before.status.code(), Some(0), "{name}: {before:?}");
                assert_eq!(before.stdout, b"managed\n", "{name}");
            }
            let mut child = command(&outside, &path)
                .args(["a b", "", "中"])
                .arg(std::ffi::OsString::from_vec(vec![b'x', 255]))
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .unwrap();
            child
                .stdin
                .take()
                .unwrap()
                .write_all(b"host stdin\n")
                .unwrap();
            let output = child.wait_with_output().unwrap();
            assert_eq!(output.status.code(), Some(29), "{name}: {output:?}");
            let expected = [
                format!("{}\na b\n\n中\nx", host.join(name).display()).into_bytes(),
                vec![255],
                format!(
                    "\nhost stdin\nnative environment\n{}\n",
                    root.join("cargo").display()
                )
                .into_bytes(),
            ]
            .concat();
            assert_eq!(output.stdout, expected, "{name}");
            assert_eq!(output.stderr, b"host stderr\n", "{name}");
            assert_eq!(std::fs::read_to_string(&calls).unwrap(), "a b\n", "{name}");
            std::fs::remove_file(&calls).unwrap();

            for (output, diagnostic) in [
                (
                    command(&pinned, &path).output().unwrap(),
                    "is not installed",
                ),
                (
                    command(&outside, &path)
                        .env("OSDK_SHIM_HOST_FALLBACK", "0")
                        .output()
                        .unwrap(),
                    "disabled by OSDK_SHIM_HOST_FALLBACK=0",
                ),
                (
                    command(&outside, &no_host).output().unwrap(),
                    "no eligible host executable",
                ),
            ] {
                assert_eq!(output.status.code(), Some(1), "{name}: {output:?}");
                let stderr = String::from_utf8_lossy(&output.stderr);
                assert!(stderr.contains(diagnostic), "{name}: {stderr}");
                if diagnostic != "is not installed" {
                    assert!(
                        stderr.contains(&format!(
                            "osdk use {backend}@<version>\x60 to install and select"
                        )),
                        "{name}: {stderr}"
                    );
                }
                assert!(!calls.exists(), "{name}: a rejected command ran");
            }
        }
        assert!(!dirs.user_config_file().exists());
    }
}

#[cfg(unix)]
#[test]
fn stale_java_and_rust_companion_shims_use_the_host_without_a_selection() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let dirs = test_dirs(root);
    let host = root.join("host");
    let outside = root.join("outside");
    std::fs::create_dir(&outside).unwrap();
    let path = std::env::join_paths([dirs.shims(), host.clone()]).unwrap();

    for (tool, version, commands) in [
        (
            "java",
            "21.0.2",
            &["javadoc", "jlink", "jshell", "jwebserver"][..],
        ),
        ("java", "11.0.2", &["jaotc"][..]),
        (
            "java",
            "8.0.482",
            &["native2ascii", "pack200", "unpack200"][..],
        ),
        (
            "rust",
            "1.85.0",
            &["rustdoc", "cargo-clippy", "cargo-miri", "rust-analyzer"][..],
        ),
    ] {
        let project = root.join(format!("{tool}-{version}"));
        std::fs::create_dir(&project).unwrap();
        std::fs::write(
            project.join("osdk.toml"),
            format!("[tools]\n{tool}='{version}'\n"),
        )
        .unwrap();
        let install = dirs.install_path(tool, version);
        let bin = if tool == "rust" {
            dirs.rustup_home()
                .join("toolchains")
                .join(version)
                .join("bin")
        } else {
            install.join("bin")
        };
        std::fs::create_dir_all(&install).unwrap();
        std::fs::write(install.join(".osdk-complete"), b"").unwrap();
        for name in commands {
            write_executable(&bin.join(name), "#!/bin/sh\necho managed\n");
            write_executable(
                &host.join(name),
                "#!/bin/sh\nprintf '%s\\n' \"$0\" \"$1\"\nexit 29\n",
            );
            osdk_core::shim::generate_shim(&dirs, name, &shim()).unwrap();
            let output = isolated_command_with(Path::new(name), root, &project)
                .env("PATH", &path)
                .output()
                .unwrap();
            assert_eq!(output.status.code(), Some(0), "{name}: {output:?}");
            assert_eq!(output.stdout, b"managed\n", "{name}");
        }
        std::fs::remove_dir_all(&bin).unwrap();
        std::fs::remove_dir_all(install).unwrap();
        for name in commands {
            let run = |cwd| {
                isolated_command_with(Path::new(name), root, cwd)
                    .env("PATH", &path)
                    .arg("one argument")
                    .output()
                    .unwrap()
            };
            let stale = run(&outside);
            assert_eq!(stale.status.code(), Some(29), "{name}: {stale:?}");
            assert_eq!(
                stale.stdout,
                format!("{}\none argument\n", host.join(name).display()).as_bytes()
            );

            let selected = run(&project);
            assert_eq!(selected.status.code(), Some(1), "{name}: {selected:?}");
            assert!(selected.stdout.is_empty(), "{name}: {selected:?}");
            assert!(
                String::from_utf8_lossy(&selected.stderr).contains("is not installed"),
                "{name}: {selected:?}"
            );
        }
    }
}

#[cfg(unix)]
#[test]
fn ordinary_shim_fallback_requires_an_unambiguous_published_owner() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let dirs = test_dirs(root);
    let host = root.join("host");
    let path = std::env::join_paths([dirs.shims(), host.clone()]).unwrap();
    for name in ["maven", "mvn", "python3"] {
        write_executable(&host.join(name), "#!/bin/sh\nprintf 'HOST\\n'\n");
        osdk_core::shim::generate_shim(&dirs, name, &shim()).unwrap();
    }
    let run = |name| {
        isolated_command_with(Path::new(name), root, root)
            .env("PATH", &path)
            .output()
            .unwrap()
    };
    // A backend ID isn't necessarily a command the backend publishes.
    assert_eq!(run("maven").status.code(), Some(1));
    assert_eq!(run("mvn").stdout, b"HOST\n");
    let plugins = dirs.config.join("plugins");
    std::fs::create_dir_all(&plugins).unwrap();
    std::fs::write(
        plugins.join("acme.toml"),
        include_str!("../../osdk-core/tests/fixtures/declarative/static-backend.toml")
            .replace("\"acmectl\"", "\"mvn\""),
    )
    .unwrap();
    let conflict = run("mvn");
    assert_eq!(conflict.status.code(), Some(1), "{conflict:?}");
    assert!(conflict.stdout.is_empty(), "{conflict:?}");

    // A redirected native global command keeps its original routing.
    write_executable(
        &dirs.go_global_bin().join("python3"),
        "#!/bin/sh\nprintf 'GLOBAL\\n'\n",
    );
    let global = run("python3");
    assert_eq!(global.status.code(), Some(0), "{global:?}");
    assert_eq!(global.stdout, b"GLOBAL\n");
}

#[cfg(windows)]
#[test]
fn unselected_windows_shim_runs_native_exe_from_path() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let dirs = test_dirs(root);
    let host = root.join("host tools");
    std::fs::create_dir_all(&host).unwrap();
    let test_exe = std::env::current_exe().unwrap();
    let built_shim = test_exe
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .join("osdk-shim.exe");
    let path = std::env::join_paths([&dirs.shims(), &host]).unwrap();
    for name in [
        "javac",
        "javadoc",
        "jaotc",
        "jwebserver",
        "native2ascii",
        "pack200",
        "unpack200",
        "rustdoc",
    ] {
        let exe = format!("{name}.exe");
        std::fs::copy(&test_exe, host.join(&exe)).unwrap();
        osdk_core::shim::generate_shim(&dirs, name, &built_shim).unwrap();
        // Windows' native PATH resolver expects an .exe suffix, while Git Bash
        // can find the generated PE launcher without one.
        std::fs::rename(dirs.shims().join(name), dirs.shims().join(&exe)).unwrap();
        let output = isolated_command_with(Path::new(&exe), root, root)
            .env("PATH", &path)
            .env("USERPROFILE", root.join("home"))
            .env("TEMP", root)
            .env("TMP", root)
            .env("OSDK_TEST_HOST_EXE", &exe)
            .args(["--exact", "host_exe_fixture", "--nocapture"])
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(29), "{exe}: {output:?}");
        assert!(
            String::from_utf8_lossy(&output.stdout).contains(&format!("{exe}; native value")),
            "{output:?}"
        );
    }
}

#[cfg(windows)]
#[test]
fn host_exe_fixture() {
    if let Ok(expected) = std::env::var("OSDK_TEST_HOST_EXE") {
        assert_eq!(
            std::env::current_exe().unwrap().file_name().unwrap(),
            expected.as_str()
        );
        println!("{expected}; native value");
        std::process::exit(29);
    }
}

#[cfg(unix)]
#[test]
fn unselected_node_npm_and_go_shims_use_the_original_host_path() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let dirs = test_dirs(root);
    let project = root.join("managed");
    let outside = root.join("outside");
    std::fs::create_dir_all(&project).unwrap();
    std::fs::create_dir_all(&outside).unwrap();
    let declaration = "[tools]\nnode='20.1.0'\ngo='1.24.1'\n";
    std::fs::write(project.join("osdk.toml"), declaration).unwrap();
    let node = dirs.install_path("node", "20.1.0");
    let go = dirs.install_path("go", "1.24.1");
    let native_runtimes = root.join("host runtimes");
    let native_managers = root.join("host managers");
    for (name, install, host_bin, flag, banner, check) in [
        ("node", &node, &native_runtimes, "--version", "v22.3.0", ":"),
        (
            "npm",
            &node,
            &native_managers,
            "--version",
            "11.2.0",
            "command -v node",
        ),
        (
            "npx",
            &node,
            &native_managers,
            "--version",
            "11.2.0",
            "command -v node",
        ),
        (
            "go",
            &go,
            &native_runtimes,
            "version",
            "go version go1.25.1 linux/amd64",
            "printf '%s\\n' \"$GOROOT\"",
        ),
        (
            "gofmt",
            &go,
            &native_runtimes,
            "",
            "",
            "printf '%s\\n' \"$GOROOT\"",
        ),
    ] {
        write_executable(
            &install.join("bin").join(name),
            "#!/bin/sh\nprintf 'managed\\n'\n",
        );
        std::fs::write(install.join(".osdk-complete"), b"").unwrap();
        write_executable(
            &host_bin.join(name),
            &format!("#!/bin/sh\nif [ \"$1\" = '{flag}' ]; then printf '%s\\n' '{banner}'; exit 0; fi\n{check}\nprintf '%s\\n' \"$0\" \"$@\"\nexit 29\n"),
        );
        osdk_core::shim::generate_shim(&dirs, name, &shim()).unwrap();
    }

    let host_path = std::env::join_paths([&native_managers, &native_runtimes]).unwrap();
    let stale = node.join("bin");
    let active_path =
        std::env::join_paths([&dirs.shims(), &stale, &native_managers, &native_runtimes]).unwrap();
    for name in ["node", "npm", "npx", "go", "gofmt"] {
        let host_bin = if matches!(name, "npm" | "npx") {
            &native_managers
        } else {
            &native_runtimes
        };
        // The actual shim entry is selected by PATH, just as in the shell.
        let program = Path::new(name);
        let before = isolated_command_with(program, root, &project)
            .env("PATH", &active_path)
            .output()
            .unwrap();
        assert_eq!(before.status.code(), Some(0), "{name}: {before:?}");
        assert_eq!(before.stdout, b"managed\n", "{name}");
        let without_shim = isolated_command_with(program, root, &outside)
            .env("PATH", &host_path)
            .env("GOROOT", "/native/go")
            .args(["a b", "", "中"])
            .output()
            .unwrap();
        let through_shim = isolated_command_with(program, root, &outside)
            .env("PATH", &active_path)
            .env("OSDK_ADDED_PATH", &stale)
            .env("GOROOT", &go)
            .env("OSDK_MANAGED_ENV", "GOROOT")
            .env("OSDK_ORIG_GOROOT_PRESENT", "1")
            .env("OSDK_ORIG_GOROOT", "/native/go")
            .args(["a b", "", "中"])
            .output()
            .unwrap();
        assert_eq!(
            through_shim.status.code(),
            Some(29),
            "{name}: {through_shim:?}"
        );
        assert_eq!(through_shim.stdout, without_shim.stdout, "{name}");
        assert!(
            String::from_utf8_lossy(&through_shim.stdout)
                .contains(&format!("{}\na b\n\n中\n", host_bin.join(name).display())),
            "{name}"
        );
    }
    // gofmt also has a known static owner when its old install is gone.
    std::fs::remove_dir_all(go).unwrap();
    let stale_gofmt = isolated_command_with(Path::new("gofmt"), root, &outside)
        .env("PATH", &active_path)
        .arg("input.go")
        .output()
        .unwrap();
    assert_eq!(stale_gofmt.status.code(), Some(29), "{stale_gofmt:?}");
    assert_eq!(
        std::fs::read_to_string(project.join("osdk.toml")).unwrap(),
        declaration
    );
    assert!(!dirs.user_config_file().exists());
}

#[cfg(unix)]
#[test]
fn redirected_npm_global_launchers_do_not_shadow_host_fallback() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let dirs = test_dirs(root);
    let host_bin = root.join("host");
    let npm_prefix = dirs.data.join("global/npm");
    let global_bin = npm_prefix.join("bin");
    std::fs::create_dir_all(&global_bin).unwrap();
    write_executable(&host_bin.join("node"), "#!/bin/sh\necho v22.1.0\n");
    let path = std::env::join_paths([dirs.shims(), global_bin.clone(), host_bin.clone()]).unwrap();
    for name in [
        "npm", "npx", "corepack", "pnpm", "pnpx", "yarn", "yarnpkg", "bun", "bunx",
    ] {
        let target = format!("lib/node_modules/fixture/bin/{name}.js");
        write_executable(&npm_prefix.join(&target), "#!/usr/bin/env node\n");
        std::os::unix::fs::symlink(format!("../{target}"), global_bin.join(name)).unwrap();
        write_executable(&host_bin.join(name), "#!/bin/sh\necho 10.9.2\n");
        osdk_core::shim::generate_shim(&dirs, name, &shim()).unwrap();

        let run = |disabled| {
            let mut command = isolated_command_with(Path::new(name), root, root);
            command.env("PATH", &path).arg("--version");
            if disabled {
                command.env("OSDK_SHIM_HOST_FALLBACK", "0");
            }
            command.output().unwrap()
        };
        let output = run(false);
        assert_eq!(output.status.code(), Some(0), "{name}: {output:?}");
        assert_eq!(output.stdout, b"10.9.2\n", "{name}");
        let output = run(true);
        assert_eq!(output.status.code(), Some(1), "{name}: {output:?}");
        assert!(output.stdout.is_empty(), "{name}: {output:?}");
        assert!(String::from_utf8_lossy(&output.stderr)
            .contains("disabled by OSDK_SHIM_HOST_FALLBACK=0"));
        std::fs::remove_file(global_bin.join(name)).unwrap();
        let output = run(false);
        assert_eq!(output.status.code(), Some(0), "{name}: {output:?}");
        assert_eq!(output.stdout, b"10.9.2\n", "{name}");
    }
}

#[cfg(unix)]
#[test]
fn redirected_npm_globals_fill_missing_launchers_for_selected_node() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let dirs = test_dirs(root);
    let project = root.join("project");
    std::fs::create_dir(&project).unwrap();
    let config = project.join("osdk.toml");
    let select = |version| std::fs::write(&config, format!("[tools]\nnode='{version}'\n")).unwrap();
    for version in ["16.8.0", "20.1.0"] {
        let install = dirs.install_path("node", version);
        write_executable(
            &install.join("bin/node"),
            &format!("#!/bin/sh\nprintf 'NODE {version}: %s\\n' \"$@\"\nexit 29\n"),
        );
        std::fs::write(install.join(".osdk-complete"), "").unwrap();
    }
    let bundled_bin = dirs.install_path("node", "20.1.0").join("bin");
    write_executable(&bundled_bin.join("corepack"), "#!/bin/sh\necho BUNDLED\n");
    let prefix = dirs.npm_global_prefix();
    let global_bin = prefix.join("bin");
    let host_bin = root.join("host");
    std::fs::create_dir_all(&global_bin).unwrap();
    let path = std::env::join_paths([dirs.shims(), global_bin.clone(), host_bin.clone()]).unwrap();
    for name in ["corepack", "pnpm", "yarn", "bun", "bunx"] {
        let target = format!("lib/node_modules/fixture/bin/{name}.js");
        let global = global_bin.join(name);
        write_executable(&prefix.join(&target), "#!/usr/bin/env node\n");
        std::os::unix::fs::symlink(format!("../{target}"), &global).unwrap();
        write_executable(&host_bin.join(name), "#!/bin/sh\necho UNEXPECTED_HOST\n");
        osdk_core::shim::generate_shim(&dirs, name, &shim()).unwrap();
        let run = || {
            isolated_command_with(Path::new(name), root, &project)
                .env("PATH", &path)
                .args(["--version", "argument with space"])
                .output()
                .unwrap()
        };

        select("16.8.0");
        let output = run();
        assert_eq!(output.status.code(), Some(29), "{name}: {output:?}");
        let expected = format!(
            "NODE 16.8.0: {}\nNODE 16.8.0: --version\nNODE 16.8.0: argument with space\n",
            global.display()
        );
        assert_eq!(output.stdout, expected.as_bytes(), "{name}");

        if name == "corepack" {
            select("20.1.0");
            let output = run();
            assert_eq!(output.status.code(), Some(0), "{name}: {output:?}");
            assert_eq!(output.stdout, b"BUNDLED\n");
        }
        if matches!(name, "pnpm" | "yarn" | "bun") {
            std::fs::write(
                &config,
                format!("[tools]\nnode='16.8.0'\n{name}='99.0.0'\n"),
            )
            .unwrap();
            let output = run();
            assert_eq!(output.status.code(), Some(1), "{name}: {output:?}");
            assert!(output.stdout.is_empty(), "{name}: {output:?}");
            assert!(
                String::from_utf8_lossy(&output.stderr)
                    .contains(&format!("{name}@99.0.0` is not installed")),
                "{output:?}"
            );
        }

        select("99.0.0");
        let output = run();
        assert_eq!(output.status.code(), Some(1), "{name}: {output:?}");
        assert!(output.stdout.is_empty(), "{name}: {output:?}");
        let expected = if name == "corepack" {
            "node@99.0.0` is not installed"
        } else {
            "selected node runtime is not installed"
        };
        assert!(
            String::from_utf8_lossy(&output.stderr).contains(expected),
            "{output:?}"
        );
    }
}

#[cfg(unix)]
#[test]
fn unconfigured_dynamic_corepack_blocks_the_shared_launcher() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    install_dynamic_npm_fixture(
        root,
        &root.join("owner"),
        "tool.collision",
        "npm:fixture-collision",
        "1.0.0",
        "corepack",
        "#!/bin/sh\necho DYNAMIC_COREPACK\n",
        "#!/bin/sh\necho MANAGED_NODE\n",
    );
    let project = root.join("node-only");
    std::fs::create_dir(&project).unwrap();
    std::fs::write(project.join("osdk.toml"), "[tools]\nnode='1.0.0'\n").unwrap();
    let prefix = test_dirs(root).npm_global_prefix();
    write_executable(
        &prefix.join("bin/corepack"),
        "#!/bin/sh\necho SHARED_COREPACK\n",
    );
    let output = isolated_command(root, &project)
        .args(["corepack", "--version"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(127), "{output:?}");
    assert!(output.stdout.is_empty(), "{output:?}");
    assert!(String::from_utf8_lossy(&output.stderr).contains("no backend provides"));
}

#[cfg(unix)]
#[test]
fn shared_corepack_runs_under_an_explicit_system_node() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let node = root.join("host/bin");
    write_executable(
        &node.join("node"),
        "#!/bin/sh\nif [ \"$1\" = '--version' ]; then echo v26.0.0; else echo SYSTEM_NODE; fi\n",
    );
    std::fs::create_dir_all(root.join("config")).unwrap();
    std::fs::write(
        root.join("config/config.toml"),
        "[settings.precedence]\ntool_order=['system']\n",
    )
    .unwrap();
    let prefix = test_dirs(root).npm_global_prefix();
    write_executable(&prefix.join("bin/corepack"), "#!/usr/bin/env node\n");
    let output = isolated_command(root, root)
        .args(["corepack", "--version"])
        .env("PATH", node)
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    assert_eq!(output.stdout, b"SYSTEM_NODE\n");
}

#[cfg(unix)]
#[test]
fn shared_managers_apply_registry_policy_only_when_fetching() {
    for (manager, version, key) in [
        ("pnpm", "10.2.0", "pnpm_config_registry"),
        ("yarn", "1.22.22", "YARN_REGISTRY"),
        ("yarnpkg", "4.1.0", "YARN_NPM_REGISTRY_SERVER"),
    ] {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let project = root.join("project");
        std::fs::create_dir_all(&project).unwrap();
        std::fs::write(project.join("osdk.toml"), "[tools]\nnode='26.0.0'\n").unwrap();
        let dirs = test_dirs(root);
        let node = dirs.install_path("node", "26.0.0");
        write_executable(&node.join("bin/node"), "#!/bin/sh\nexit 1\n");
        std::fs::write(node.join(".osdk-complete"), "").unwrap();
        let prefix = dirs.npm_global_prefix();
        std::fs::create_dir_all(prefix.join("bin")).unwrap();
        let package = if manager == "pnpm" { "pnpm" } else { "yarn" };
        let path = prefix.join("lib/node_modules").join(package);
        write_executable(
            &path.join("bin/manager"),
            &format!("#!/bin/sh\necho \"${key}\"\n"),
        );
        std::fs::write(
            path.join("package.json"),
            format!(r#"{{"name":"{package}","version":"{version}"}}"#),
        )
        .unwrap();
        std::os::unix::fs::symlink(path.join("bin/manager"), prefix.join("bin").join(manager))
            .unwrap();
        let server = ProbeServer::start("200 OK");
        configure_registry(root, server.url());
        let run = |arg| {
            isolated_command(root, &project)
                .args([manager, arg])
                .output()
                .unwrap()
        };
        let info = run("--version");
        assert!(info.status.success(), "{manager}: {info:?}");
        assert_eq!(info.stdout, b"\n");
        let install = run("install");
        assert!(install.status.success(), "{manager}: {install:?}");
        assert_eq!(
            String::from_utf8_lossy(&install.stdout).trim(),
            server.url(),
            "{manager}"
        );
        assert_eq!(server.wait_for_requests(1), 1);
        server.assert_anonymous();
    }
}

#[cfg(windows)]
#[test]
fn redirected_npm_global_cmd_launchers_follow_node_selection() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let dirs = test_dirs(root);
    let project = root.join("selected Node");
    let outside = root.join("no declaration");
    let global = dirs.npm_global_prefix();
    let host = root.join("host tools");
    let node = dirs.install_path("node", "16.8.0");
    for dir in [&project, &outside, &global, &host, &node] {
        std::fs::create_dir_all(dir).unwrap();
    }
    std::fs::write(project.join("osdk.toml"), "[tools]\nnode='16.8.0'\n").unwrap();
    std::fs::write(node.join(".osdk-complete"), "").unwrap();
    std::fs::write(
        node.join("node.cmd"),
        "@echo off\r\necho SELECTED_NODE %*\r\nexit /b 23\r\n",
    )
    .unwrap();
    let test_exe = std::env::current_exe().unwrap();
    let path = std::env::join_paths([dirs.shims(), global.clone(), host.clone()]).unwrap();
    for name in ["corepack", "pnpm"] {
        let exe = format!("{name}.exe");
        let launcher = global.join(format!("{name}.cmd"));
        std::fs::write(
            &launcher,
            "@echo off\r\ncall node.cmd %*\r\nexit /b %errorlevel%\r\n",
        )
        .unwrap();
        std::fs::copy(&test_exe, host.join(&exe)).unwrap();
        osdk_core::shim::generate_shim(&dirs, name, &shim()).unwrap();
        std::fs::rename(dirs.shims().join(name), dirs.shims().join(&exe)).unwrap();
        let run = |cwd: &Path, args: &[&str]| {
            isolated_command_with(Path::new(&exe), root, cwd)
                .env("PATH", &path)
                .env("USERPROFILE", root.join("home"))
                .env("TEMP", root)
                .env("TMP", root)
                .env("OSDK_TEST_HOST_EXE", &exe)
                .args(args)
                .output()
                .unwrap()
        };
        let output = run(&project, &["argument with space"]);
        assert_eq!(output.status.code(), Some(23), "{name}: {output:?}");
        assert!(
            String::from_utf8_lossy(&output.stdout)
                .contains("SELECTED_NODE \"argument with space\""),
            "{name}: {output:?}"
        );

        for launcher_present in [true, false] {
            if !launcher_present {
                std::fs::remove_file(&launcher).unwrap();
            }
            let output = run(&outside, &["--exact", "host_exe_fixture", "--nocapture"]);
            assert_eq!(output.status.code(), Some(29), "{name}: {output:?}");
            assert!(
                String::from_utf8_lossy(&output.stdout).contains(&format!("{exe}; native value")),
                "{name}: {output:?}"
            );
        }
    }
}

#[cfg(unix)]
#[test]
fn unselected_shim_does_not_bypass_declared_or_dynamic_owners() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let dirs = test_dirs(root);
    let bin = root.join("host");
    for name in ["node", "npm", "go", "gofmt", "custom"] {
        write_executable(
            &bin.join(name),
            "#!/bin/sh\nprintf 'UNEXPECTED_HOST_EXECUTION\\n'\n",
        );
    }
    let path = std::env::join_paths([dirs.shims(), bin]).unwrap();
    for name in ["node", "npm", "go", "gofmt", "custom"] {
        osdk_core::shim::generate_shim(&dirs, name, &shim()).unwrap();
    }
    let run = |cwd: &Path, program: &str, expected: &str| {
        let out = isolated_command_with(Path::new(program), root, cwd)
            .env("PATH", &path)
            .output()
            .unwrap();
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(!out.status.success() && out.stdout.is_empty(), "{out:?}");
        assert!(err.contains(expected), "{program}: {err}");
        assert!(!err.contains("host PATH"), "{program}: {err}");
    };
    let platform =
        osdk_core::version::lock_pin::platform_key(osdk_core::platform::Platform::current());
    let empty = root.join("empty");
    let locked = root.join("locked");
    std::fs::create_dir_all(&empty).unwrap();
    std::fs::create_dir_all(&locked).unwrap();
    std::fs::write(locked.join("osdk.toml"), "[tools]\nnode='20'\n").unwrap();
    std::fs::write(
        locked.join("osdk.lock"),
        format!("schema=4\n[platforms.{platform}.tools.node]\nrequest='20'\nversion='20.1.0'\n"),
    )
    .unwrap();
    let other = dirs.install_path("node", "20.2.0");
    write_executable(
        &other.join("bin/node"),
        "#!/bin/sh\necho unexpected unlocked version\n",
    );
    std::fs::write(other.join(".osdk-complete"), b"").unwrap();
    run(&locked, "node", "`node@20.1.0` is not installed");
    run(&locked, "npm", "`node@20.1.0` is not installed");

    for (index, (file, declaration, name, diagnostic)) in [
        (
            "osdk.toml",
            "[tools]\nnode=''\n",
            "node",
            "invalid tool declaration",
        ),
        (
            ".nvmrc",
            "23.0.1\n",
            "npm",
            "`node@23.0.1` is not installed",
        ),
        (
            ".node-version",
            "23.0.2\n",
            "node",
            "`node@23.0.2` is not installed",
        ),
        (
            ".tool-versions",
            "nodejs 23.0.3\n",
            "node",
            "`node@23.0.3` is not installed",
        ),
        (
            "package.json",
            r#"{"packageManager":"npm@11.3.1"}"#,
            "npm",
            "`npm@11.3.1` is not installed",
        ),
        (
            "go.mod",
            "module example.test/a\n\ngo 1.24.8\n",
            "gofmt",
            "`go@1.24.8` is not installed",
        ),
        (
            "osdk.toml",
            "[tools]\n'npm:node'='latest'\n",
            "node",
            "no version",
        ),
        (
            "osdk.toml",
            "[tools]\n\"tool.npm\"='npm:my-manager@1.0.0'\n",
            "npm",
            "no version",
        ),
    ]
    .into_iter()
    .enumerate()
    {
        let project = root.join(format!("case-{index}"));
        std::fs::create_dir_all(&project).unwrap();
        std::fs::write(project.join(file), declaration).unwrap();
        run(&project, name, diagnostic);
    }
    let broken = root.join("broken");
    let broken_install = dirs.install_path("node", "24.1.0");
    std::fs::create_dir_all(&broken).unwrap();
    std::fs::create_dir_all(&broken_install).unwrap();
    std::fs::write(broken.join("osdk.toml"), "[tools]\nnode='24.1.0'\n").unwrap();
    std::fs::write(broken_install.join(".osdk-complete"), b"").unwrap();
    run(&broken, "node", "`node` not found in node@24.1.0");
    run(&broken, "npm", "`npm` not found in node@24.1.0");

    install_dynamic_npm_fixture(
        root,
        &root.join("dynamic-project"),
        "tool.collision",
        "npm:fixture-collision",
        "1.0.0",
        "node",
        "#!/bin/sh\necho DYNAMIC_NODE\n",
        "#!/bin/sh\necho MANAGED_NODE\n",
    );
    run(&empty, "node", "no version");
    std::fs::create_dir_all(&dirs.config).unwrap();
    std::fs::write(dirs.user_config_file(), "[tools]\ngo='1.24.9'\n").unwrap();
    run(&empty, "go", "`go@1.24.9` is not installed");
    run(&empty, "custom", "no backend provides");
}

#[cfg(unix)]
#[test]
fn unselected_shim_skips_unusable_path_entries_and_can_be_disabled() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let dirs = test_dirs(root);
    let launcher = root.join("installed/osdk-shim");
    std::fs::create_dir_all(launcher.parent().unwrap()).unwrap();
    std::fs::copy(shim(), &launcher).unwrap();
    osdk_core::shim::generate_shim(&dirs, "node", &launcher).unwrap();
    let executable = root.join("tooling/node");
    std::fs::create_dir_all(executable.parent().unwrap()).unwrap();
    std::fs::copy(shim(), &executable).unwrap();
    let hardlink = root.join("hardlink/node");
    std::fs::create_dir_all(hardlink.parent().unwrap()).unwrap();
    std::fs::hard_link(&launcher, &hardlink).unwrap();
    let alias = root.join("alias/node");
    std::fs::create_dir_all(alias.parent().unwrap()).unwrap();
    std::os::unix::fs::symlink(&launcher, &alias).unwrap();
    let wrapper = root.join("wrapper/node");
    write_executable(
        &wrapper,
        "#!/bin/sh\n# osdk-shim wrapper\necho unexpected\n",
    );
    let non_executable = root.join("unusable/node");
    std::fs::create_dir_all(non_executable.parent().unwrap()).unwrap();
    std::fs::write(&non_executable, "#!/bin/sh\necho unexpected\n").unwrap();
    write_executable(
        &root.join("node"),
        "#!/bin/sh\necho unexpected project-local node\n",
    );
    let first = root.join("first/node");
    let second = root.join("second/node");
    write_executable(&first, "#!/bin/sh\necho v22.1.0\n");
    write_executable(&second, "#!/bin/sh\necho v23.1.0\n");
    let shims = dirs.shims();
    let missing = root.join("missing");
    let skipped = [
        shims.as_path(),
        Path::new(""),
        Path::new("."),
        executable.parent().unwrap(),
        hardlink.parent().unwrap(),
        alias.parent().unwrap(),
        wrapper.parent().unwrap(),
        non_executable.parent().unwrap(),
        missing.as_path(),
    ];
    let full = std::env::join_paths(
        skipped
            .into_iter()
            .chain([first.parent().unwrap(), second.parent().unwrap()]),
    )
    .unwrap();
    let command = |path: &std::ffi::OsStr| {
        let mut command = isolated_command_with(Path::new("node"), root, root);
        command.env("PATH", path).arg("--version");
        command
    };
    let output = command(&full).output().unwrap();
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    assert_eq!(output.stdout, b"v22.1.0\n");
    for (output, expected) in [
        (
            command(&full)
                .env("OSDK_SHIM_HOST_FALLBACK", "0")
                .output()
                .unwrap(),
            "disabled by OSDK_SHIM_HOST_FALLBACK=0",
        ),
        (
            command(&std::env::join_paths(skipped).unwrap())
                .output()
                .unwrap(),
            "no eligible host executable",
        ),
    ] {
        assert_eq!(output.status.code(), Some(1), "{output:?}");
        assert!(output.stdout.is_empty(), "{output:?}");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            stderr.contains(expected) && stderr.contains("osdk use node@"),
            "{stderr}"
        );
    }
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

#[cfg(unix)]
fn dynamic_npm_root(
    root: &Path,
    backend_id: &str,
    version: &str,
    scope: osdk_core::tool::InstallScope,
    options: &std::collections::BTreeMap<String, String>,
    node_version: Option<&str>,
) -> PathBuf {
    osdk_core::dirs::InstallLocator::new(
        &test_dirs(root),
        dynamic_npm_identity(backend_id, version, scope, options, node_version),
    )
    .unwrap()
    .install_root()
    .to_path_buf()
}

#[cfg(unix)]
fn isolated_dynamic_npm_root(root: &Path, backend_id: &str, version: &str) -> PathBuf {
    dynamic_npm_root(
        root,
        backend_id,
        version,
        osdk_core::tool::InstallScope::Isolated,
        &std::collections::BTreeMap::new(),
        Some("1.0.0"),
    )
}

#[cfg(unix)]
fn install_npm_fixture(root: &Path, project: &Path, npm_script: &str, node_script: &str) {
    std::fs::create_dir_all(project).unwrap();
    std::fs::write(
        project.join("package.json"),
        r#"{"engines":{"node":"1.0.0"},"packageManager":"npm@2.0.0"}"#,
    )
    .unwrap();
    write_executable(&root.join("installs/npm/2.0.0/bin/npm"), npm_script);
    write_executable(&root.join("installs/node/1.0.0/bin/node"), node_script);
    for marker in [
        root.join("installs/npm/2.0.0/.osdk-complete"),
        root.join("installs/node/1.0.0/.osdk-complete"),
    ] {
        std::fs::write(marker, b"").unwrap();
    }
}

#[cfg(unix)]
#[test]
fn named_global_uninstall_keeps_other_package_quiet_through_shim() {
    use osdk_core::global_scripts::load_diagnostic_state;

    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let project = root.join("project");
    install_npm_fixture(
        root,
        &project,
        r#"#!/bin/sh
printf '%s\n' "$*" >> "$HOME/manager-calls"
case "$1" in
  install)
    for name in pkg-a pkg-b; do
      package="$npm_config_prefix/lib/node_modules/$name"
      /bin/mkdir -p "$package"
      printf '{"name":"%s","version":"1.0.0","scripts":{"postinstall":"node install.js"},"bin":{"%s":"cli.js"}}' "$name" "$name" > "$package/package.json"
      printf '#!/usr/bin/env node\n' > "$package/cli.js"
    done
    ;;
  uninstall) /bin/rm -rf "$npm_config_prefix/lib/node_modules/pkg-a" ;;
  rebuild) ;;
  *) exit 9 ;;
esac
"#,
        "#!/bin/sh\nexit 0\n",
    );
    std::fs::create_dir_all(root.join("home")).unwrap();
    std::fs::write(
        root.join("installs/npm/2.0.0/package.json"),
        r#"{"name":"npm","version":"2.0.0"}"#,
    )
    .unwrap();
    let run = |arguments: &[&str]| {
        let output = isolated_command(root, &project)
            .arg("npm")
            .args(arguments)
            .env("OSDK_LANG", "en")
            .env("npm_config_ignore_scripts", "true")
            .env("npm_config_registry", "https://registry.example.test/")
            .output()
            .unwrap();
        assert_eq!(
            output.status.code(),
            Some(0),
            "{arguments:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stderr).unwrap()
    };
    let installed = run(&["install", "-g", "pkg-a", "pkg-b"]);
    for name in ["pkg-a", "pkg-b"] {
        assert!(installed.contains(name), "{installed}");
    }
    assert!(installed.contains("postinstall"), "{installed}");
    let dirs = test_dirs(root);
    let before = load_diagnostic_state(&dirs).packages;
    assert_eq!(before.len(), 2, "{before:?}");
    let b_key = format!("npm|{}|pkg-b", dirs.npm_global_prefix().display());
    let b_observation = before.get(&b_key).unwrap();
    assert!(run(&["rebuild", "-g", "pkg-b"]).is_empty());
    let removed = run(&["uninstall", "-g", "pkg-a"]);
    assert!(removed.is_empty(), "{removed}");
    let after = load_diagnostic_state(&dirs).packages;
    assert_eq!(after.len(), 1, "{after:?}");
    assert_eq!(after.get(&b_key), Some(b_observation));
    let rebuilt = run(&["rebuild", "-g", "pkg-b"]);
    assert!(rebuilt.is_empty(), "{rebuilt}");
    assert_eq!(load_diagnostic_state(&dirs).packages, after);
    assert_eq!(
        std::fs::read_to_string(root.join("home/manager-calls")).unwrap(),
        "install -g pkg-a pkg-b\nrebuild -g pkg-b\nuninstall -g pkg-a\nrebuild -g pkg-b\n"
    );
}

#[cfg(unix)]
#[allow(clippy::too_many_arguments)]
fn install_dynamic_npm_fixture(
    root: &Path,
    project: &Path,
    tool_key: &str,
    backend_id: &str,
    version: &str,
    executable_name: &str,
    executable_script: &str,
    node_script: &str,
) {
    std::fs::create_dir_all(project).unwrap();
    std::fs::write(
        project.join("osdk.toml"),
        format!(
            "[tools]\n{tool_key:?} = {{ version = \"{backend_id}@{version}\", __osdk_node_version = \"1.0.0\" }}\nnode = \"1.0.0\"\n"
        ),
    )
    .unwrap();
    let identity = dynamic_npm_identity(
        backend_id,
        version,
        osdk_core::tool::InstallScope::Isolated,
        &std::collections::BTreeMap::new(),
        Some("1.0.0"),
    );
    let install_root = osdk_core::dirs::InstallLocator::new(&test_dirs(root), identity.clone())
        .unwrap()
        .install_root()
        .to_path_buf();
    let package = backend_id.strip_prefix("npm:").unwrap();
    let project_dir = install_root.join("project");
    let package_dir = package.split_once('/').map_or_else(
        || project_dir.join("node_modules").join(package),
        |(scope, name)| project_dir.join("node_modules").join(scope).join(name),
    );
    let declared_target = package_dir.join(format!("bin/{executable_name}"));
    write_executable(&declared_target, executable_script);
    let launcher = project_dir.join(format!("node_modules/.bin/{executable_name}"));
    std::fs::create_dir_all(launcher.parent().unwrap()).unwrap();
    std::os::unix::fs::symlink(&declared_target, &launcher).unwrap();
    std::fs::write(
        project_dir.join("package.json"),
        format!(
            r#"{{"name":"osdk-dynamic-npm-tool","private":true,"dependencies":{{{package:?}:{version:?}}}}}"#
        ),
    )
    .unwrap();
    std::fs::write(
        package_dir.join("package.json"),
        format!(
            r#"{{"name":{package:?},"version":{version:?},"bin":{{{executable_name:?}:"bin/{executable_name}"}}}}"#
        ),
    )
    .unwrap();
    let integrity = "sha512-fixture";
    let tarball = format!("https://registry.example.test/{package}/-/tool-{version}.tgz");
    let lockfile = format!(
        r#"{{"name":"osdk-dynamic-npm-tool","lockfileVersion":3,"packages":{{"":{{"name":"osdk-dynamic-npm-tool"}},"node_modules/{package}":{{"version":{version:?},"resolved":{tarball:?},"integrity":{integrity:?}}}}}}}"#
    );
    std::fs::write(project_dir.join("package-lock.json"), &lockfile).unwrap();
    let mut manifest = osdk_core::inventory::DynamicToolManifest::from_identity(identity).unwrap();
    manifest.bins = vec![osdk_core::inventory::DynamicToolBin {
        name: executable_name.into(),
        path: format!("project/node_modules/.bin/{executable_name}"),
        ..Default::default()
    }];
    manifest.write_atomic(&install_root).unwrap();
    let graph_sha256 = osdk_core::pipeline::verify::hash_bytes(
        lockfile.as_bytes(),
        osdk_core::pipeline::HashAlgo::Sha256,
    );
    std::fs::write(
        install_root.join(".osdk-npm-receipt.json"),
        format!(
            r#"{{"schema":1,"provider":"npm-package","package":{package:?},"installer":"npm","node_version":"1.0.0","build_policy":"deny","graph_sha256":{graph_sha256:?},"root_integrity":{integrity:?},"root_source":{tarball:?}}}"#
        ),
    )
    .unwrap();
    std::fs::write(install_root.join(".osdk-complete"), b"").unwrap();

    write_executable(&root.join("installs/node/1.0.0/bin/node"), node_script);
    std::fs::write(root.join("installs/node/1.0.0/.osdk-complete"), b"").unwrap();
}

#[cfg(unix)]
fn install_http_fixture(root: &Path, project: &Path, script: &str) -> PathBuf {
    let backend = "http:https://downloads.example.test/tool-{version}";
    let receipt_url = "https://downloads.example.test/tool-1.2.3";
    let digest = "a".repeat(64);
    let options = std::collections::BTreeMap::from([
        ("sha256".into(), digest.clone()),
        ("kind".into(), "file".into()),
        ("rename".into(), "fixture-http".into()),
    ]);
    std::fs::create_dir_all(project).unwrap();
    std::fs::write(
        project.join("osdk.toml"),
        format!(
            "[tools.{backend:?}]\nversion = \"1.2.3\"\nsha256 = {digest:?}\nkind = \"file\"\nrename = \"fixture-http\"\n"
        ),
    )
    .unwrap();
    let mut version = osdk_core::version::ToolVersion::new(backend, "1.2.3");
    version.options = options;
    version.options.extend(std::collections::BTreeMap::from([
        (
            osdk_core::pipeline::LOCKED_ARTIFACT_URL_OPTION.into(),
            receipt_url.into(),
        ),
        (
            osdk_core::pipeline::LOCKED_ARTIFACT_FILE_OPTION.into(),
            "tool-1.2.3".into(),
        ),
        (
            osdk_core::pipeline::LOCKED_ARTIFACT_CHECKSUM_OPTION.into(),
            format!("sha256:{digest}"),
        ),
    ]));
    let locator = osdk_core::backend::http::HttpBackend::install_locator_for(
        &test_dirs(root),
        osdk_core::platform::Platform::current(),
        backend,
        &version,
    )
    .unwrap();
    let install_root = locator.install_root().to_path_buf();
    write_executable(&install_root.join("bin/fixture-http"), script);
    let mut manifest =
        osdk_core::inventory::DynamicToolManifest::from_identity(locator.identity().clone())
            .unwrap();
    manifest.bins = vec![osdk_core::inventory::DynamicToolBin {
        name: "fixture-http".into(),
        path: "bin/fixture-http".into(),
        ..Default::default()
    }];
    manifest.write_atomic(&install_root).unwrap();
    std::fs::write(
        install_root.join(".osdk-artifact.json"),
        format!(
            r#"{{"url":{receipt_url:?},"file_name":"tool-1.2.3","checksum":"sha256:{digest}"}}"#
        ),
    )
    .unwrap();
    std::fs::write(install_root.join(".osdk-complete"), b"").unwrap();
    install_root
}

#[cfg(unix)]
#[test]
fn http_shim_restarts_offline_and_rejects_tampered_receipt() {
    let temporary = tempfile::tempdir().unwrap();
    let project = temporary.path().join("project");
    let log = temporary.path().join("http.log");
    let install = install_http_fixture(
        temporary.path(),
        &project,
        &format!("#!/bin/sh\nprintf '%s' \"$1\" > {}\n", log.display()),
    );
    let output = isolated_command(temporary.path(), &project)
        .args(["fixture-http", "restarted"])
        .env("OSDK_TRUSTED_CONFIG_PATHS", &project)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(std::fs::read_to_string(&log).unwrap(), "restarted");

    let receipt_path = install.join(".osdk-artifact.json");
    let receipt = std::fs::read_to_string(&receipt_path).unwrap().replace(
        "https://downloads.example.test/tool-1.2.3",
        "https://downloads.example.test/substitute-1.2.3",
    );
    std::fs::write(&receipt_path, receipt).unwrap();
    std::fs::remove_file(&log).unwrap();
    let rejected = isolated_command(temporary.path(), &project)
        .arg("fixture-http")
        .env("OSDK_TRUSTED_CONFIG_PATHS", &project)
        .output()
        .unwrap();
    assert!(!rejected.status.success());
    assert!(String::from_utf8_lossy(&rejected.stderr).contains("receipt"));
    assert!(!log.exists());
}

#[cfg(unix)]
fn configure_registry(root: &Path, url: &str) {
    configure_registry_with_mode(root, url, None);
}

/// As [`configure_registry`], but able to pin `[sources] mode`.
///
/// `mode = "env"` is the setting under which an explicit registry environment
/// variable is obeyed as-is and nothing is probed.
#[cfg(unix)]
fn configure_registry_with_mode(root: &Path, url: &str, mode: Option<&str>) {
    let config = root.join("config/config.toml");
    std::fs::create_dir_all(config.parent().unwrap()).unwrap();
    let sources = match mode {
        Some(mode) => format!("[sources]\nmode = \"{mode}\"\n\n"),
        None => String::new(),
    };
    std::fs::write(
        config,
        format!("{sources}[registries.npm]\nurls = [{url:?}]\nprobe_timeout_ms = 2000\n"),
    )
    .unwrap();
}

#[cfg(unix)]
struct ProbeServer {
    url: String,
    requests: Arc<AtomicUsize>,
    request_headers: Arc<Mutex<Vec<String>>>,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

#[cfg(unix)]
impl ProbeServer {
    fn handle_connection(
        mut stream: TcpStream,
        status: &'static str,
        requests: &AtomicUsize,
        request_headers: &Mutex<Vec<String>>,
    ) {
        // A socket accepted from this nonblocking listener can inherit that
        // mode on macOS. Restore blocking I/O before applying a bounded read
        // timeout, otherwise the first read can race the client write and a
        // transient WouldBlock gets mistaken for a failed registry.
        stream.set_nonblocking(false).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        let mut request = Vec::new();
        let mut buffer = [0_u8; 1024];
        while !request.windows(4).any(|window| window == b"\r\n\r\n") {
            let Ok(length) = stream.read(&mut buffer) else {
                return;
            };
            if length == 0 {
                return;
            }
            request.extend_from_slice(&buffer[..length]);
            if request.len() >= 32 * 1024 {
                return;
            }
        }
        request_headers
            .lock()
            .unwrap()
            .push(String::from_utf8_lossy(&request).into_owned());
        requests.fetch_add(1, Ordering::SeqCst);
        let body = if status.starts_with("200") {
            r#"{"name":"npm","version":"11.0.0"}"#
        } else {
            ""
        };
        let response = format!(
            "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        // A probe may time out or be cancelled after sending its request. That
        // connection is finished, but the mock server must remain available to
        // the other concurrent or subsequent probes.
        let _ = stream.write_all(response.as_bytes());
    }

    fn start(status: &'static str) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let url = format!("http://{}/", listener.local_addr().unwrap());
        let requests = Arc::new(AtomicUsize::new(0));
        let request_headers = Arc::new(Mutex::new(Vec::new()));
        let stop = Arc::new(AtomicBool::new(false));
        let thread_requests = requests.clone();
        let thread_request_headers = request_headers.clone();
        let thread_stop = stop.clone();
        let thread = thread::spawn(move || {
            while !thread_stop.load(Ordering::SeqCst) {
                match listener.accept() {
                    Ok((stream, _)) => {
                        let requests = thread_requests.clone();
                        let request_headers = thread_request_headers.clone();
                        thread::spawn(move || {
                            Self::handle_connection(
                                stream,
                                status,
                                requests.as_ref(),
                                request_headers.as_ref(),
                            );
                        });
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(5));
                    }
                    Err(error) => panic!("accepting registry probe failed: {error}"),
                }
            }
        });
        Self {
            url,
            requests,
            request_headers,
            stop,
            thread: Some(thread),
        }
    }

    fn url(&self) -> &str {
        &self.url
    }

    fn request_count(&self) -> usize {
        self.requests.load(Ordering::SeqCst)
    }

    fn assert_anonymous(&self) {
        for request in self.request_headers.lock().unwrap().iter() {
            let lower = request.to_ascii_lowercase();
            assert!(!lower.contains("\nauthorization:"), "{request}");
            assert!(!lower.contains("\ncookie:"), "{request}");
        }
    }

    fn wait_for_requests(&self, expected: usize) -> usize {
        for _ in 0..100 {
            let requests = self.request_count();
            if requests >= expected {
                return requests;
            }
            thread::sleep(Duration::from_millis(5));
        }
        self.request_count()
    }
}

#[cfg(unix)]
impl Drop for ProbeServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(thread) = self.thread.take() {
            thread.join().unwrap();
        }
    }
}

#[cfg(unix)]
#[test]
fn probe_server_restores_blocking_io_before_reading_request() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let mut client = TcpStream::connect(address).unwrap();
    client
        .set_read_timeout(Some(Duration::from_millis(500)))
        .unwrap();
    let (server, _) = listener.accept().unwrap();
    // Reproduce the mode an accepted socket can inherit from ProbeServer's
    // nonblocking listener on macOS.
    server.set_nonblocking(true).unwrap();
    let requests = AtomicUsize::new(0);
    let request_headers = Mutex::new(Vec::new());

    thread::scope(|scope| {
        scope.spawn(|| {
            ProbeServer::handle_connection(server, "200 OK", &requests, &request_headers);
        });
        thread::sleep(Duration::from_millis(25));
        client
            .write_all(b"GET /-/ping HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n")
            .unwrap();
        let mut response = String::new();
        client.read_to_string(&mut response).unwrap();
        assert!(response.starts_with("HTTP/1.1 200 OK"), "{response}");
    });

    assert_eq!(requests.load(Ordering::SeqCst), 1);
    assert!(request_headers.lock().unwrap()[0].starts_with("GET /-/ping HTTP/1.1"));
}

#[cfg(unix)]
#[test]
fn probe_server_serves_a_request_while_an_earlier_connection_is_idle() {
    let server = ProbeServer::start("200 OK");
    let address = server
        .url()
        .strip_prefix("http://")
        .and_then(|url| url.strip_suffix('/'))
        .unwrap();
    let idle = TcpStream::connect(address).unwrap();
    thread::sleep(Duration::from_millis(25));

    let mut probe = TcpStream::connect(address).unwrap();
    probe
        .set_read_timeout(Some(Duration::from_millis(500)))
        .unwrap();
    probe
        .write_all(b"GET /-/ping HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n")
        .unwrap();
    let mut response = String::new();
    probe.read_to_string(&mut response).unwrap();

    assert!(response.starts_with("HTTP/1.1 200 OK"), "{response}");
    assert_eq!(server.wait_for_requests(1), 1);
    drop(idle);
}

#[cfg(unix)]
#[test]
fn forwards_stdio_arguments_environment_and_exit_code() {
    use std::os::unix::fs::PermissionsExt;

    let temporary = tempfile::tempdir().unwrap();
    let project = temporary.path().join("project");
    std::fs::create_dir_all(&project).unwrap();
    std::fs::write(project.join("osdk.toml"), "[tools]\nnode = \"1.0.0\"\n").unwrap();
    let bin = temporary.path().join("installs/node/1.0.0/bin");
    std::fs::create_dir_all(&bin).unwrap();
    let node = bin.join("node");
    std::fs::write(
        &node,
        "#!/bin/sh\nread line\nprintf 'out:%s:%s\\n' \"$1\" \"$line\"\nprintf 'err:%s\\n' \"$2\" >&2\nexit 23\n",
    )
    .unwrap();
    std::fs::set_permissions(&node, std::fs::Permissions::from_mode(0o755)).unwrap();
    std::fs::write(
        temporary.path().join("installs/node/1.0.0/.osdk-complete"),
        b"",
    )
    .unwrap();

    let mut child = isolated_command(temporary.path(), &project)
        .args(["node", "first", "second"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(b"input\n").unwrap();
    let output = child.wait_with_output().unwrap();
    assert_eq!(output.status.code(), Some(23));
    assert_eq!(
        String::from_utf8(output.stdout).unwrap(),
        "out:first:input\n"
    );
    assert_eq!(String::from_utf8(output.stderr).unwrap(), "err:second\n");
}

#[test]
fn inherited_same_tool_marker_does_not_block_resolution() {
    for name in ["node", "go"] {
        let temporary = tempfile::tempdir().unwrap();
        let output = isolated_command(temporary.path(), temporary.path())
            .arg(name)
            .env("OSDK_SHIM_ACTIVE", name)
            .output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_ne!(output.status.code(), Some(126), "{name}: {stderr}");
        assert!(!stderr.contains("recursive shim invocation"), "{stderr}");
    }
}

#[cfg(unix)]
#[test]
fn same_tool_child_can_reenter_shim_in_another_project() {
    let temporary = tempfile::tempdir().unwrap();
    let root = temporary.path();
    let parent = root.join("parent");
    let child = root.join("child");
    let shims = root.join("data/shims");
    std::fs::create_dir_all(&shims).unwrap();
    std::os::unix::fs::symlink(shim(), shims.join("node")).unwrap();
    for (project, version) in [(&parent, "1.0.0"), (&child, "2.0.0")] {
        std::fs::create_dir_all(project).unwrap();
        std::fs::write(
            project.join("package.json"),
            format!(r#"{{"engines":{{"node":"{version}"}}}}"#),
        )
        .unwrap();
        let script = if version == "1.0.0" {
            format!("#!/bin/sh\nprintf 'parent:1\\n'\ncd '{}' || exit 1\nPATH='{}' exec /usr/bin/env node leaf\n", child.display(), shims.display())
        } else {
            "#!/bin/sh\nprintf 'child:2:%s\\n' \"$1\"\n/usr/bin/env\n".into()
        };
        write_executable(
            &root.join(format!("installs/node/{version}/bin/node")),
            &script,
        );
        std::fs::write(
            root.join(format!("installs/node/{version}/.osdk-complete")),
            b"",
        )
        .unwrap();
    }
    let output = isolated_command(root, &parent)
        .arg("node")
        .env("OSDK_SHIM_ACTIVE", "outer")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.starts_with("parent:1\nchild:2:leaf\n"), "{stdout}");
    assert!(!stdout.contains("OSDK_SHIM_ACTIVE="), "{stdout}");
}

#[test]
fn resolved_dispatcher_targets_are_refused_without_inherited_marker() {
    for copy in [false, true] {
        // The dispatcher runs from a copy inside the fixture. A hard link
        // cannot cross volumes, and the system temp directory is often not on
        // the build directory's (Windows CI keeps the workspace on D: and
        // TEMP on C:). The fixture itself must stay out of the repository,
        // whose own osdk.toml would otherwise apply as an ancestor config.
        let temporary = tempfile::tempdir().unwrap();
        let root = temporary.path();
        let dispatcher = root
            .join("osdk-bin")
            .join(format!("osdk-shim{}", std::env::consts::EXE_SUFFIX));
        std::fs::create_dir_all(dispatcher.parent().unwrap()).unwrap();
        std::fs::copy(shim(), &dispatcher).unwrap();
        std::fs::write(root.join("package.json"), r#"{"engines":{"node":"1.0.0"}}"#).unwrap();
        let install = root.join("installs/node/1.0.0");
        let bin = if cfg!(windows) {
            install.clone()
        } else {
            install.join("bin")
        };
        std::fs::create_dir_all(&bin).unwrap();
        let target = bin.join(format!("node{}", std::env::consts::EXE_SUFFIX));
        if copy {
            std::fs::copy(&dispatcher, &target).unwrap();
        } else {
            std::fs::hard_link(&dispatcher, &target).unwrap();
        }
        std::fs::write(install.join(".osdk-complete"), b"").unwrap();
        let mut command = isolated_command_with(&dispatcher, root, root);
        command
            .arg("node")
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped());
        // A concurrent fork can hold a writable descriptor to the fresh
        // copy until exec. Retry only that transient spawn error.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(1);
        let mut child = loop {
            match command.spawn() {
                Ok(child) => break child,
                Err(e)
                    if e.kind() == std::io::ErrorKind::ExecutableFileBusy
                        && std::time::Instant::now() < deadline =>
                {
                    std::thread::sleep(std::time::Duration::from_millis(10));
                }
                Err(e) => panic!("spawning dispatcher (copy={copy}): {e}"),
            }
        };
        // A recursion never ends; the bound only has to outlast a slow first
        // run (macOS scans a freshly copied, unsigned binary before it starts).
        let start = std::time::Instant::now();
        while child.try_wait().unwrap().is_none()
            && start.elapsed() < std::time::Duration::from_secs(30)
        {
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        if child.try_wait().unwrap().is_none() {
            #[cfg(windows)]
            let _ = Command::new("taskkill")
                .args(["/PID", &child.id().to_string(), "/T", "/F"])
                .status();
            child.kill().unwrap();
            let _ = child.wait();
            panic!("dispatcher target was executed recursively (copy={copy})");
        }
        let output = child.wait_with_output().unwrap();
        assert_eq!(
            output.status.code(),
            Some(126),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(String::from_utf8_lossy(&output.stderr).contains("recursive shim target"));
    }
}

#[cfg(unix)]
#[test]
fn generated_wrapper_target_is_refused_before_execution() {
    let temporary = tempfile::tempdir().unwrap();
    let root = temporary.path();
    let project = root.join("project");
    install_npm_fixture(
        root,
        &project,
        "#!/bin/sh\nexit 0\n",
        "#!/bin/sh\n# osdk-shim generated wrapper\nexit 42\n",
    );
    let output = isolated_command(root, &project)
        .arg("node")
        .output()
        .unwrap();
    assert_eq!(
        output.status.code(),
        Some(126),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(String::from_utf8_lossy(&output.stderr).contains("recursive shim target"));
}

#[cfg(unix)]
#[test]
fn npm_shim_uses_the_selected_node_bundled_npm_over_an_unselected_standalone_npm() {
    // `osdk doctor` and the shim must agree on which npm owns the command. A
    // newer standalone npm that is installed but never selected must not take
    // the route from the npm bundled with the selected Node.
    let temporary = tempfile::tempdir().unwrap();
    let root = temporary.path();
    let project = root.join("project");
    std::fs::create_dir_all(&project).unwrap();
    std::fs::write(project.join("package.json"), "{}").unwrap();
    std::fs::create_dir_all(root.join("config")).unwrap();
    std::fs::write(
        root.join("config/config.toml"),
        "[tools]\nnode = \"20.0.0\"\n",
    )
    .unwrap();
    let log = root.join("calls");
    write_executable(
        &root.join("installs/node/20.0.0/bin/npm"),
        &format!(
            "#!/bin/sh\nprintf '%s\\n' node-bundled >> '{}'\n",
            log.display()
        ),
    );
    write_executable(
        &root.join("installs/node/20.0.0/bin/node"),
        "#!/bin/sh\nexit 0\n",
    );
    std::fs::write(root.join("installs/node/20.0.0/.osdk-complete"), b"").unwrap();
    std::fs::create_dir_all(root.join("installs/node/20.0.0/node_modules/npm")).unwrap();
    std::fs::write(
        root.join("installs/node/20.0.0/node_modules/npm/package.json"),
        r#"{"name":"npm","version":"10.9.9"}"#,
    )
    .unwrap();
    write_executable(
        &root.join("installs/npm/12.1.0/bin/npm"),
        &format!(
            "#!/bin/sh\nprintf '%s\\n' standalone >> '{}'\n",
            log.display()
        ),
    );
    std::fs::write(root.join("installs/npm/12.1.0/.osdk-complete"), b"").unwrap();
    std::fs::write(
        root.join("installs/npm/12.1.0/package.json"),
        r#"{"name":"npm","version":"12.1.0"}"#,
    )
    .unwrap();

    let output = isolated_command(root, &project)
        .args(["npm", "--version"])
        .output()
        .unwrap();
    assert_eq!(
        output.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(std::fs::read_to_string(&log).unwrap(), "node-bundled\n");
}

/// The shim directory must survive into the launched tool's PATH.
///
/// It used to be stripped unconditionally, which is invisible for a leaf tool but
/// breaks any tool that orchestrates others: `make` is a shim, so once the entry
/// was gone its recipes could not resolve `go`, `node` or `gofmt`, and no PATH the
/// user set could restore them because the removal happened afterwards.
///
/// Assert on the environment the shim hands to the child rather than on a real
/// build: `osdk-shim` execs its target with the PATH under test, so a fixture that
/// simply prints its own PATH observes exactly what a recipe would see. Sibling
/// reachability is the contract; that this tool's own name still resolves to its
/// real binary is covered by `lifecycle_path_uses_real_manager_instead_of_reentering_shims`.
#[cfg(unix)]
#[test]
fn launched_tool_keeps_sibling_shims_reachable_on_path() {
    let temporary = tempfile::tempdir().unwrap();
    let project = temporary.path().join("project");
    let log = temporary.path().join("path.log");
    install_npm_fixture(
        temporary.path(),
        &project,
        &format!(
            "#!/bin/sh\nprintf '%s\n' \"$PATH\" > {}\nexit 0\n",
            log.display()
        ),
        "#!/bin/sh\nexit 0\n",
    );
    let shims = temporary.path().join("data/shims");
    std::fs::create_dir_all(&shims).unwrap();
    std::os::unix::fs::symlink(shim(), shims.join("npm")).unwrap();
    // A sibling tool the launched process must still be able to find.
    std::os::unix::fs::symlink(shim(), shims.join("go")).unwrap();

    let output = isolated_command(temporary.path(), &project)
        .args(["npm", "--version"])
        .env("PATH", &shims)
        .output()
        .unwrap();

    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let observed = std::fs::read_to_string(log).unwrap();
    let entries = observed.trim().split(':').collect::<Vec<_>>();
    assert!(
        entries.contains(&shims.display().to_string().as_str()),
        "shim directory was stripped from the launched tool's PATH: {observed}"
    );
}

/// A *different* tool inside an active shim is not recursion.
///
/// The guard was a bare presence check on `OSDK_SHIM_ACTIVE`, so any nested
/// shim call inherited it and was refused with 126 regardless of tool name. The
/// practical damage was that `make` (a shim itself) could not reach `go` or
/// `gofmt` from a recipe: it looked like a PATH problem but no PATH change could
/// fix it. Assert the sibling case is *not* refused, and pick a tool that is not
/// installed here so the run stops at resolution -- the point is only that it
/// gets past the guard.
#[test]
fn sibling_tool_inside_active_shim_is_not_treated_as_recursion() {
    let temporary = tempfile::tempdir().unwrap();
    let output = isolated_command(temporary.path(), temporary.path())
        .args(["go"])
        .env("OSDK_SHIM_ACTIVE", "make")
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        !stderr.contains("recursive shim invocation"),
        "sibling tool refused as recursion: {stderr}"
    );
    assert_ne!(output.status.code(), Some(126), "{stderr}");
}
#[cfg(unix)]
#[test]
fn dependency_fetch_selects_registry_and_executes_manager_once() {
    let temporary = tempfile::tempdir().unwrap();
    let project = temporary.path().join("project");
    let log = temporary.path().join("manager.log");
    install_npm_fixture(
        temporary.path(),
        &project,
        &format!(
            "#!/bin/sh\nprintf '%s|%s|%s\n' \"$npm_config_registry\" \"$*\" \"$(command -v npm)\" >> {}\nexit 0\n",
            log.display()
        ),
        "#!/bin/sh\nexit 0\n",
    );
    let server = ProbeServer::start("200 OK");
    configure_registry(temporary.path(), server.url());
    let output = isolated_command(temporary.path(), &project)
        .args(["npm", "install", "fixture-package"])
        .output()
        .unwrap();

    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(server.wait_for_requests(1), 1);
    server.assert_anonymous();
    assert_eq!(
        std::fs::read_to_string(&log).unwrap(),
        format!(
            "{}|install fixture-package|{}\n",
            server.url(),
            temporary
                .path()
                .join("installs/npm/2.0.0/bin/npm")
                .display()
        )
    );
}

#[cfg(unix)]
#[test]
fn npx_alias_preflights_and_uses_the_npm_backend_version() {
    let temporary = tempfile::tempdir().unwrap();
    let project = temporary.path().join("project");
    let log = temporary.path().join("manager.log");
    install_npm_fixture(
        temporary.path(),
        &project,
        "#!/bin/sh\nexit 99\n",
        "#!/bin/sh\nexit 0\n",
    );
    write_executable(
        &temporary.path().join("installs/npm/2.0.0/bin/npx"),
        &format!(
            "#!/bin/sh\nprintf '%s|%s\n' \"$npm_config_registry\" \"$*\" >> {}\nexit 0\n",
            log.display()
        ),
    );
    let server = ProbeServer::start("200 OK");
    configure_registry(temporary.path(), server.url());
    let output = isolated_command(temporary.path(), &project)
        .args(["npx", "fixture-package"])
        .output()
        .unwrap();

    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(server.wait_for_requests(1), 1);
    server.assert_anonymous();
    assert_eq!(
        std::fs::read_to_string(&log).unwrap(),
        format!("{}|fixture-package\n", server.url())
    );
}

#[cfg(unix)]
#[test]
fn dynamic_npm_shim_injects_managed_node_and_uses_inventory_owned_bin() {
    let temporary = tempfile::tempdir().unwrap();
    let project = temporary.path().join("project");
    let log = temporary.path().join("dynamic.log");
    install_dynamic_npm_fixture(
        temporary.path(),
        &project,
        "tool.ni",
        "npm:@antfu/ni",
        "1.0.0",
        "ni",
        &format!(
            "#!/bin/sh\nprintf '%s|%s|%s|%s\n' \"$npm_config_registry\" \"$*\" \"$(command -v node)\" \"$(command -v ni)\" > {}\nexit 0\n",
            log.display()
        ),
        "#!/bin/sh\nexit 0\n",
    );
    std::fs::write(
        project.join("osdk.toml"),
        "[tools]\n\"tool.ni\" = { version = \"npm:@antfu/ni@1.0.0\", __osdk_node_version = \"1.0.0\" }\nnode = \"2.0.0\"\n",
    )
    .unwrap();
    write_executable(
        &temporary.path().join("installs/node/2.0.0/bin/node"),
        "#!/bin/sh\nexit 0\n",
    );
    std::fs::write(
        temporary.path().join("installs/node/2.0.0/.osdk-complete"),
        b"",
    )
    .unwrap();
    write_executable(
        &isolated_dynamic_npm_root(temporary.path(), "npm:@antfu/ni", "1.0.0")
            .join("project/node_modules/.bin/node"),
        "#!/bin/sh\nexit 99\n",
    );
    let server = ProbeServer::start("200 OK");
    configure_registry(temporary.path(), server.url());
    let output = isolated_command(temporary.path(), &project)
        .args(["ni", "install", "fixture-package"])
        .env("OSDK_TRUSTED_CONFIG_PATHS", &project)
        .output()
        .unwrap();

    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(server.request_count(), 0);
    let line = std::fs::read_to_string(&log).unwrap();
    assert_eq!(
        line,
        format!(
            "|install fixture-package|{}|{}\n",
            temporary
                .path()
                .join("installs/node/1.0.0/bin/node")
                .display(),
            std::fs::canonicalize(
                isolated_dynamic_npm_root(temporary.path(), "npm:@antfu/ni", "1.0.0")
                    .join("project/node_modules/@antfu/ni/bin/ni"),
            )
            .unwrap()
            .display()
        )
    );
}

/// A damaged install elsewhere in the tree must not take the whole shim down.
///
/// This used to assert the opposite -- that any unreadable manifest made the
/// shim refuse everything. That fail-closed scan was removed on purpose
/// (docs/bugs/007): one conda install carrying an unknown option bricked
/// `cargo`, `node` and `osdk-shim --version` at once, and rebuilding the shim
/// needs cargo, so the failure locked the user out of its own fix.
///
/// Nothing is weakened by the tolerant scan, because it only answers "which
/// backend owns this name". Whatever is about to run still goes through
/// `validated_dynamic_install`, which re-reads the manifest and re-checks
/// identity, completion marker and provider evidence -- the neighbouring tests
/// here cover exactly those refusals.
#[cfg(unix)]
#[test]
fn dynamic_shim_skips_a_corrupt_neighbour_and_still_runs_the_configured_tool() {
    let temporary = tempfile::tempdir().unwrap();
    let project = temporary.path().join("project");
    let log = temporary.path().join("dynamic.log");
    install_dynamic_npm_fixture(
        temporary.path(),
        &project,
        "tool.ni",
        "npm:@antfu/ni",
        "1.0.0",
        "ni",
        &format!("#!/bin/sh\nprintf ran > {}\n", log.display()),
        "#!/bin/sh\nexit 0\n",
    );
    let corrupt_root = temporary.path().join("installs/github/corrupt/tool/1.0.0");
    std::fs::create_dir_all(&corrupt_root).unwrap();
    std::fs::write(
        osdk_core::inventory::DynamicToolManifest::manifest_path(&corrupt_root),
        b"{not valid json",
    )
    .unwrap();

    let output = isolated_command(temporary.path(), &project)
        .arg("ni")
        .env("OSDK_TRUSTED_CONFIG_PATHS", &project)
        .output()
        .unwrap();

    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(0), "{stderr}");
    assert!(
        log.exists(),
        "a corrupt neighbour blocked an unrelated, correctly installed tool: {stderr}"
    );
    // The corrupt tree must not be silently adopted either: it provides no
    // command, so asking for one from it still fails.
    let missing = isolated_command(temporary.path(), &project)
        .arg("tool")
        .env("OSDK_TRUSTED_CONFIG_PATHS", &project)
        .output()
        .unwrap();
    assert_ne!(
        missing.status.code(),
        Some(0),
        "the corrupt install was treated as usable"
    );
}

#[cfg(unix)]
fn assert_dynamic_identity_rejected(root: &Path, project: &Path, log: &Path, expected: &str) {
    let output = isolated_command(root, project)
        .arg("ni")
        .env("OSDK_TRUSTED_CONFIG_PATHS", project)
        .output()
        .unwrap();

    assert_eq!(output.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains(expected), "{stderr}");
    assert!(stderr.contains("reinstall"), "{stderr}");
    assert!(!log.exists(), "configured dynamic tool unexpectedly ran");
}

#[cfg(unix)]
#[test]
fn configured_dynamic_shim_rejects_missing_inventory() {
    let temporary = tempfile::tempdir().unwrap();
    let project = temporary.path().join("project");
    let log = temporary.path().join("dynamic.log");
    install_dynamic_npm_fixture(
        temporary.path(),
        &project,
        "tool.ni",
        "npm:@antfu/ni",
        "1.0.0",
        "ni",
        &format!("#!/bin/sh\nprintf ran > {}\n", log.display()),
        "#!/bin/sh\nexit 0\n",
    );
    let install_root = isolated_dynamic_npm_root(temporary.path(), "npm:@antfu/ni", "1.0.0");
    std::fs::remove_file(osdk_core::inventory::DynamicToolManifest::manifest_path(
        &install_root,
    ))
    .unwrap();

    assert_dynamic_identity_rejected(
        temporary.path(),
        &project,
        &log,
        "missing or invalid install identity",
    );
}

#[cfg(unix)]
#[test]
fn configured_dynamic_shim_rejects_missing_completion_marker() {
    let temporary = tempfile::tempdir().unwrap();
    let project = temporary.path().join("project");
    let log = temporary.path().join("dynamic.log");
    install_dynamic_npm_fixture(
        temporary.path(),
        &project,
        "tool.ni",
        "npm:@antfu/ni",
        "1.0.0",
        "ni",
        &format!("#!/bin/sh\nprintf ran > {}\n", log.display()),
        "#!/bin/sh\nexit 0\n",
    );
    let install_root = isolated_dynamic_npm_root(temporary.path(), "npm:@antfu/ni", "1.0.0");
    std::fs::remove_file(install_root.join(".osdk-complete")).unwrap();

    assert_dynamic_identity_rejected(
        temporary.path(),
        &project,
        &log,
        "no complete selected install",
    );
}

#[cfg(unix)]
#[test]
fn configured_dynamic_shim_rejects_legacy_inventory() {
    let temporary = tempfile::tempdir().unwrap();
    let project = temporary.path().join("project");
    let log = temporary.path().join("dynamic.log");
    install_dynamic_npm_fixture(
        temporary.path(),
        &project,
        "tool.ni",
        "npm:@antfu/ni",
        "1.0.0",
        "ni",
        &format!("#!/bin/sh\nprintf ran > {}\n", log.display()),
        "#!/bin/sh\nexit 0\n",
    );
    let install_root = isolated_dynamic_npm_root(temporary.path(), "npm:@antfu/ni", "1.0.0");
    std::fs::remove_file(osdk_core::inventory::DynamicToolManifest::manifest_path(
        &install_root,
    ))
    .unwrap();
    std::fs::write(
        install_root.join(osdk_core::inventory::LEGACY_INVENTORY_FILE),
        r#"{"schema":1,"id":"npm:@antfu/ni","version":"1.0.0","config_keys":["tool.ni"],"bins":[{"name":"ni","path":"node_modules/.bin/ni"}],"metadata":{"node_version":"1.0.0"}}"#,
    )
    .unwrap();

    assert_dynamic_identity_rejected(
        temporary.path(),
        &project,
        &log,
        "missing or invalid install identity",
    );
}

#[cfg(unix)]
#[test]
fn configured_dynamic_shim_rejects_option_identity_mismatch() {
    let temporary = tempfile::tempdir().unwrap();
    let project = temporary.path().join("project");
    let log = temporary.path().join("dynamic.log");
    install_dynamic_npm_fixture(
        temporary.path(),
        &project,
        "npm:fixture-cli",
        "npm:fixture-cli",
        "1.2.3",
        "ni",
        &format!("#!/bin/sh\nprintf ran > {}\n", log.display()),
        "#!/bin/sh\nexit 0\n",
    );
    std::fs::write(
        project.join("osdk.toml"),
        // A valid installer that differs from the manifest's `npm` below, so the
        // rejection comes from the option-identity mismatch under test rather
        // than from failing to parse the installer name at all.
        "[tools]\n\"npm:fixture-cli\" = { version = \"1.2.3\", installer = \"pnpm\", __osdk_node_version = \"1.0.0\" }\nnode = \"1.0.0\"\n",
    )
    .unwrap();
    let install_root = isolated_dynamic_npm_root(temporary.path(), "npm:fixture-cli", "1.2.3");
    let old_manifest = osdk_core::inventory::DynamicToolManifest::load(&install_root).unwrap();
    let identity = dynamic_npm_identity(
        &old_manifest.identity.tool,
        &old_manifest.identity.version,
        old_manifest.identity.scope,
        &std::collections::BTreeMap::from([("installer".into(), "npm".into())]),
        Some("1.0.0"),
    );
    let mut manifest = osdk_core::inventory::DynamicToolManifest::from_identity(identity).unwrap();
    manifest.bins = old_manifest.bins;
    let mismatch_root = osdk_core::dirs::InstallLocator::new(
        &test_dirs(temporary.path()),
        manifest.identity.clone(),
    )
    .unwrap()
    .install_root()
    .to_path_buf();
    write_executable(
        &mismatch_root.join("project/node_modules/.bin/ni"),
        &format!("#!/bin/sh\nprintf ran > {}\n", log.display()),
    );
    manifest.write_atomic(&mismatch_root).unwrap();
    std::fs::write(mismatch_root.join(".osdk-complete"), b"").unwrap();

    assert_dynamic_identity_rejected(
        temporary.path(),
        &project,
        &log,
        "no complete selected install",
    );
}

#[cfg(unix)]
#[test]
fn dynamic_npm_shim_restarts_from_global_only_canonical_root() {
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
    assert_eq!(
        info["executable"],
        global_root.join("bin/fixture-cli").to_str().unwrap()
    );
    assert!(info["install_roots"]
        .as_array()
        .unwrap()
        .contains(&serde_json::json!(global_root)));
    assert!(!log.exists());

    let output = isolated_command(temporary.path(), &project)
        .arg("fixture-cli")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        std::fs::read_to_string(log).unwrap(),
        format!(
            "{}|{}\n",
            temporary
                .path()
                .join("installs/node/1.0.0/bin/node")
                .display(),
            std::fs::canonicalize(global_root.join("bin/fixture-cli"))
                .unwrap()
                .display()
        )
    );
}

#[cfg(unix)]
#[test]
fn dynamic_npm_shim_does_not_fall_back_when_recorded_node_is_missing() {
    let temporary = tempfile::tempdir().unwrap();
    let project = temporary.path().join("project");
    let log = temporary.path().join("dynamic.log");
    install_dynamic_npm_fixture(
        temporary.path(),
        &project,
        "tool.ni",
        "npm:@antfu/ni",
        "1.0.0",
        "ni",
        &format!("#!/bin/sh\nprintf ran > {}\n", log.display()),
        "#!/bin/sh\nexit 0\n",
    );
    std::fs::remove_dir_all(temporary.path().join("installs/node/1.0.0")).unwrap();
    write_executable(
        &temporary.path().join("installs/node/2.0.0/bin/node"),
        "#!/bin/sh\nexit 0\n",
    );
    std::fs::write(
        temporary.path().join("installs/node/2.0.0/.osdk-complete"),
        b"",
    )
    .unwrap();
    std::fs::write(
        project.join("osdk.toml"),
        "[tools]\n\"tool.ni\" = { version = \"npm:@antfu/ni@1.0.0\", __osdk_node_version = \"1.0.0\" }\nnode = \"2.0.0\"\n",
    )
    .unwrap();

    let output = isolated_command(temporary.path(), &project)
        .arg("ni")
        .env("OSDK_TRUSTED_CONFIG_PATHS", &project)
        .output()
        .unwrap();

    assert!(!output.status.success());
    assert!(
        String::from_utf8_lossy(&output.stderr)
            .contains("`npm:@antfu/ni` requires a managed Node installation"),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(!log.exists(), "dynamic npm CLI ran with a fallback Node");
}

#[cfg(unix)]
#[test]
fn dynamic_npm_shim_rejects_identity_without_node_dependency() {
    let temporary = tempfile::tempdir().unwrap();
    let project = temporary.path().join("project");
    let log = temporary.path().join("dynamic.log");
    install_dynamic_npm_fixture(
        temporary.path(),
        &project,
        "tool.ni",
        "npm:@antfu/ni",
        "1.0.0",
        "ni",
        &format!("#!/bin/sh\nprintf ran > {}\n", log.display()),
        "#!/bin/sh\nexit 0\n",
    );
    let old_root = isolated_dynamic_npm_root(temporary.path(), "npm:@antfu/ni", "1.0.0");
    let old_manifest = osdk_core::inventory::DynamicToolManifest::load(&old_root).unwrap();
    let identity = dynamic_npm_identity(
        "npm:@antfu/ni",
        "1.0.0",
        osdk_core::tool::InstallScope::Isolated,
        &std::collections::BTreeMap::new(),
        None,
    );
    let install_root =
        osdk_core::dirs::InstallLocator::new(&test_dirs(temporary.path()), identity.clone())
            .unwrap()
            .install_root()
            .to_path_buf();
    write_executable(
        &install_root.join("project/node_modules/.bin/ni"),
        &format!("#!/bin/sh\nprintf ran > {}\n", log.display()),
    );
    let mut manifest = osdk_core::inventory::DynamicToolManifest::from_identity(identity).unwrap();
    manifest.bins = old_manifest.bins;
    manifest.write_atomic(&install_root).unwrap();
    std::fs::write(install_root.join(".osdk-complete"), b"").unwrap();
    // The healthy install from the fixture lives under its own identity
    // directory and would still be a valid candidate, so the shim would select
    // it and succeed -- proving nothing about the defective one. Drop it.
    std::fs::remove_dir_all(&old_root).unwrap();

    let output = isolated_command(temporary.path(), &project)
        .arg("ni")
        .output()
        .unwrap();

    assert!(
        !output.status.success(),
        "exit={:?}\nstdout:\n{}\nstderr:\n{}",
        output.status.code(),
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        !log.exists(),
        "manifest without a Node dependency unexpectedly launched the CLI"
    );
}

#[cfg(unix)]
#[test]
fn dynamic_npm_shim_rejects_non_exact_manifest_node_identity() {
    for recorded in ["latest", "1", "definitely-not-semver"] {
        let temporary = tempfile::tempdir().unwrap();
        let project = temporary.path().join("project");
        let log = temporary.path().join("dynamic.log");
        install_dynamic_npm_fixture(
            temporary.path(),
            &project,
            "tool.ni",
            "npm:@antfu/ni",
            "1.0.0",
            "ni",
            &format!("#!/bin/sh\nprintf ran > {}\n", log.display()),
            "#!/bin/sh\nexit 0\n",
        );
        let old_root = isolated_dynamic_npm_root(temporary.path(), "npm:@antfu/ni", "1.0.0");
        let old_manifest = osdk_core::inventory::DynamicToolManifest::load(&old_root).unwrap();
        let identity = dynamic_npm_identity(
            "npm:@antfu/ni",
            "1.0.0",
            osdk_core::tool::InstallScope::Isolated,
            &std::collections::BTreeMap::new(),
            Some(recorded),
        );
        let install_root =
            osdk_core::dirs::InstallLocator::new(&test_dirs(temporary.path()), identity.clone())
                .unwrap();
        let install_root = install_root.install_root().to_path_buf();
        write_executable(
            &install_root.join("project/node_modules/.bin/ni"),
            &format!("#!/bin/sh\nprintf ran > {}\n", log.display()),
        );
        let mut manifest =
            osdk_core::inventory::DynamicToolManifest::from_identity(identity).unwrap();
        manifest.bins = old_manifest.bins;
        manifest.write_atomic(&install_root).unwrap();
        std::fs::write(install_root.join(".osdk-complete"), b"").unwrap();
        // Same reason as above: without this the healthy install is still a
        // valid candidate and the shim rightly runs it.
        std::fs::remove_dir_all(&old_root).unwrap();

        let output = isolated_command(temporary.path(), &project)
            .arg("ni")
            .output()
            .unwrap();

        assert!(
            !output.status.success(),
            "accepted node_version={recorded:?}"
        );
        assert!(
            !log.exists(),
            "CLI ran with invalid node_version={recorded:?}"
        );
    }
}

#[cfg(unix)]
#[test]
fn dynamic_npm_shim_rejects_recorded_node_without_executable() {
    let temporary = tempfile::tempdir().unwrap();
    let project = temporary.path().join("project");
    let log = temporary.path().join("dynamic.log");
    install_dynamic_npm_fixture(
        temporary.path(),
        &project,
        "tool.ni",
        "npm:@antfu/ni",
        "1.0.0",
        "ni",
        &format!("#!/bin/sh\nprintf ran > {}\n", log.display()),
        "#!/bin/sh\nexit 0\n",
    );
    std::fs::remove_file(temporary.path().join("installs/node/1.0.0/bin/node")).unwrap();

    let output = isolated_command(temporary.path(), &project)
        .arg("ni")
        .output()
        .unwrap();

    assert!(!output.status.success());
    assert!(
        !log.exists(),
        "dynamic npm CLI ran without its recorded Node executable"
    );
}

#[cfg(unix)]
#[test]
fn dynamic_npm_shim_localizes_missing_managed_node_from_environment() {
    let temporary = tempfile::tempdir().unwrap();
    let project = temporary.path().join("project");
    install_dynamic_npm_fixture(
        temporary.path(),
        &project,
        "tool.ni",
        "npm:@antfu/ni",
        "1.0.0",
        "ni",
        "#!/bin/sh\nexit 0\n",
        "#!/bin/sh\nexit 0\n",
    );
    std::fs::remove_dir_all(temporary.path().join("installs/node")).unwrap();

    let output = isolated_command(temporary.path(), &project)
        .args(["ni"])
        .env("OSDK_TRUSTED_CONFIG_PATHS", &project)
        .env("OSDK_LANG", "zh")
        .output()
        .unwrap();

    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("`npm:@antfu/ni` 需要受管的 Node 安装"),
        "{stderr}"
    );
}

#[cfg(unix)]
#[test]
fn dynamic_npm_shim_localizes_missing_managed_node_from_config() {
    let temporary = tempfile::tempdir().unwrap();
    let project = temporary.path().join("project");
    install_dynamic_npm_fixture(
        temporary.path(),
        &project,
        "tool.ni",
        "npm:@antfu/ni",
        "1.0.0",
        "ni",
        "#!/bin/sh\nexit 0\n",
        "#!/bin/sh\nexit 0\n",
    );
    std::fs::remove_dir_all(temporary.path().join("installs/node")).unwrap();
    let config = temporary.path().join("config/config.toml");
    std::fs::create_dir_all(config.parent().unwrap()).unwrap();
    std::fs::write(config, "[settings]\nlang = \"zh\"\n").unwrap();

    let output = isolated_command(temporary.path(), &project)
        .args(["ni"])
        .env("OSDK_TRUSTED_CONFIG_PATHS", &project)
        .output()
        .unwrap();

    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("`npm:@antfu/ni` 需要受管的 Node 安装"),
        "{stderr}"
    );
}

#[cfg(unix)]
#[test]
fn launcher_aliases_use_managed_canonical_binaries_once() {
    for (backend, version, alias, canonical, subcommand, registry_key) in [
        (
            "pnpm",
            "10.0.0",
            "pnpx",
            "pnpm",
            "dlx",
            "pnpm_config_registry",
        ),
        ("bun", "1.2.3", "bunx", "bun", "x", "BUN_CONFIG_REGISTRY"),
    ] {
        let temporary = tempfile::tempdir().unwrap();
        let project = temporary.path().join("project");
        std::fs::create_dir_all(&project).unwrap();
        let tools = if backend == "pnpm" {
            format!("[tools]\n{backend} = \"{version}\"\nnode = \"1.0.0\"\n")
        } else {
            format!("[tools]\n{backend} = \"{version}\"\n")
        };
        std::fs::write(project.join("osdk.toml"), tools).unwrap();

        let managed_log = temporary.path().join("managed.log");
        let managed = temporary
            .path()
            .join(format!("installs/{backend}/{version}/bin/{canonical}"));
        write_executable(
            &managed,
            &format!(
                "#!/bin/sh\nprintf '%s|%s\n' \"${{{registry_key}-unset}}\" \"$*\" >> {}\n",
                managed_log.display()
            ),
        );
        std::fs::write(
            temporary
                .path()
                .join(format!("installs/{backend}/{version}/.osdk-complete")),
            b"",
        )
        .unwrap();
        if backend == "pnpm" {
            write_executable(
                &temporary.path().join("installs/node/1.0.0/bin/node"),
                "#!/bin/sh\nexit 0\n",
            );
            std::fs::write(
                temporary.path().join("installs/node/1.0.0/.osdk-complete"),
                b"",
            )
            .unwrap();
        }

        let global_log = temporary.path().join("global.log");
        let global_bin = temporary.path().join("global-bin");
        write_executable(
            &global_bin.join(alias),
            &format!(
                "#!/bin/sh\nprintf 'global\n' >> {}\nexit 88\n",
                global_log.display()
            ),
        );
        let server = ProbeServer::start("200 OK");
        configure_registry(temporary.path(), server.url());

        let output = isolated_command(temporary.path(), &project)
            .args([alias, "fixture-package", "--registry", "child-value"])
            .env("PATH", &global_bin)
            .output()
            .unwrap();

        assert!(
            output.status.success(),
            "{alias}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(server.wait_for_requests(1), 1, "{alias}");
        server.assert_anonymous();
        assert_eq!(
            std::fs::read_to_string(&managed_log).unwrap(),
            format!(
                "{}|{subcommand} fixture-package --registry child-value\n",
                server.url()
            ),
            "{alias}"
        );
        assert!(!global_log.exists(), "{alias} escaped to the user PATH");
    }
}

#[cfg(unix)]
#[test]
fn node_only_activation_routes_bundled_npm_and_npx_through_preflight() {
    let temporary = tempfile::tempdir().unwrap();
    let project = temporary.path().join("project");
    std::fs::create_dir_all(&project).unwrap();
    std::fs::write(
        project.join("package.json"),
        r#"{"engines":{"node":"1.0.0"}}"#,
    )
    .unwrap();

    let node_bin = temporary.path().join("installs/node/1.0.0/bin");
    write_executable(&node_bin.join("node"), "#!/bin/sh\nexit 0\n");
    for alias in ["npm", "npx"] {
        let log = temporary.path().join(format!("{alias}.log"));
        write_executable(
            &node_bin.join(alias),
            &format!(
                "#!/bin/sh\nprintf '%s|%s\n' \"$npm_config_registry\" \"$*\" > {}\nexit 0\n",
                log.display()
            ),
        );
    }
    std::fs::write(
        temporary.path().join("installs/node/1.0.0/.osdk-complete"),
        b"",
    )
    .unwrap();

    let server = ProbeServer::start("200 OK");
    configure_registry(temporary.path(), server.url());

    let dirs = osdk_core::dirs::Dirs::resolve_from(|key| match key {
        "OSDK_DATA_DIR" => Some(temporary.path().join("data").display().to_string()),
        "OSDK_CACHE_DIR" => Some(temporary.path().join("cache").display().to_string()),
        "OSDK_CONFIG_DIR" => Some(temporary.path().join("config").display().to_string()),
        "OSDK_STORE_DIR" => Some(temporary.path().join("store").display().to_string()),
        "OSDK_INSTALL_DIR" => Some(temporary.path().join("installs").display().to_string()),
        _ => None,
    })
    .unwrap();
    dirs.ensure().unwrap();
    let config = osdk_core::config::Config::load(&dirs.user_config_file(), &project).unwrap();
    let context = osdk_core::backend::Ctx {
        cas: Arc::new(osdk_core::store::Cas::new(dirs.store.clone())),
        dirs: dirs.clone(),
        platform: osdk_core::platform::Platform::current(),
        config,
        client: osdk_core::http::client().unwrap(),
        show_progress: false,
    };
    let registry = osdk_core::backend::registry::Registry::new();
    let node_backend = registry.get("node").unwrap();
    let version = osdk_core::version::ToolVersion::new("node", "1.0.0");
    let routed =
        osdk_core::shim::routed_bin_names(&context, node_backend.as_ref(), &version).unwrap();
    assert!(routed.contains(&"npm".to_string()));
    assert!(routed.contains(&"npx".to_string()));
    for alias in routed {
        osdk_core::shim::generate_shim(&dirs, &alias, &shim()).unwrap();
    }

    let activation = osdk_core::activate::compute_env_delta(&context, &registry, &project).unwrap();
    assert_eq!(activation.path_prepend, vec![dirs.shims(), node_bin]);
    let activation_path = std::env::join_paths(activation.path_prepend).unwrap();

    for (alias, args) in [
        ("npm", vec!["install", "fixture-package"]),
        ("npx", vec!["fixture-package"]),
    ] {
        let output = Command::new(alias)
            .args(&args)
            .current_dir(&project)
            .env_clear()
            .env("HOME", temporary.path().join("home"))
            .env("PATH", &activation_path)
            .env("OSDK_DATA_DIR", temporary.path().join("data"))
            .env("OSDK_CACHE_DIR", temporary.path().join("cache"))
            .env("OSDK_CONFIG_DIR", temporary.path().join("config"))
            .env("OSDK_STORE_DIR", temporary.path().join("store"))
            .env("OSDK_INSTALL_DIR", temporary.path().join("installs"))
            .env("CARGO_HOME", temporary.path().join("cargo"))
            .env("RUSTUP_HOME", temporary.path().join("rustup"))
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{alias}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(
            std::fs::read_to_string(temporary.path().join(format!("{alias}.log"))).unwrap(),
            format!("{}|{}\n", server.url(), args.join(" "))
        );
    }

    assert_eq!(server.wait_for_requests(2), 2);
    server.assert_anonymous();
}

#[cfg(unix)]
#[test]
fn yarn_registry_env_follows_the_owning_backend_major() {
    let temporary = tempfile::tempdir().unwrap();
    let project = temporary.path().join("project");
    std::fs::create_dir_all(&project).unwrap();
    let node = temporary.path().join("installs/node/1.0.0/bin/node");
    write_executable(&node, "#!/bin/sh\nexit 0\n");
    std::fs::write(
        temporary.path().join("installs/node/1.0.0/.osdk-complete"),
        b"",
    )
    .unwrap();
    let server = ProbeServer::start("200 OK");
    configure_registry(temporary.path(), server.url());

    for (version, expected_key, unexpected_key) in [
        ("1.22.22", "YARN_REGISTRY", "YARN_NPM_REGISTRY_SERVER"),
        ("4.10.3", "YARN_NPM_REGISTRY_SERVER", "YARN_REGISTRY"),
    ] {
        std::fs::write(
            project.join("package.json"),
            format!(r#"{{"engines":{{"node":"1.0.0"}},"packageManager":"yarn@{version}"}}"#),
        )
        .unwrap();
        let install = temporary.path().join(format!("installs/yarn/{version}"));
        let log = temporary.path().join(format!("yarn-{version}.log"));
        write_executable(
            &install.join("bin/yarn"),
            &format!(
                "#!/bin/sh\nprintf '%s|%s|%s\n' \"${{{expected_key}-unset}}\" \"${{{unexpected_key}-unset}}\" \"$*\" > {}\nexit 0\n",
                log.display()
            ),
        );
        std::fs::write(install.join(".osdk-complete"), b"").unwrap();

        let output = isolated_command(temporary.path(), &project)
            .args(["yarn", "add", "fixture-package"])
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{version}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(
            std::fs::read_to_string(log).unwrap(),
            format!("{}|unset|add fixture-package\n", server.url())
        );
    }
    assert_eq!(server.wait_for_requests(2), 2);
    server.assert_anonymous();
}

#[cfg(unix)]
#[test]
fn explicit_registry_is_passed_through_without_probe() {
    let temporary = tempfile::tempdir().unwrap();
    let project = temporary.path().join("project");
    let log = temporary.path().join("manager.log");
    install_npm_fixture(
        temporary.path(),
        &project,
        &format!(
            "#!/bin/sh\nprintf '%s|%s\n' \"${{npm_config_registry-unset}}\" \"$*\" >> {}\nexit 0\n",
            log.display()
        ),
        "#!/bin/sh\nexit 0\n",
    );
    let server = ProbeServer::start("200 OK");
    configure_registry(temporary.path(), server.url());

    let explicit = "https://explicit.example.test/";
    let output = isolated_command(temporary.path(), &project)
        .args(["npm", "install", "--registry", explicit, "fixture-package"])
        .output()
        .unwrap();

    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(server.request_count(), 0);
    assert_eq!(
        std::fs::read_to_string(&log).unwrap(),
        format!("unset|install --registry {explicit} fixture-package\n")
    );

    let output = isolated_command(temporary.path(), &project)
        .args([
            "npm",
            "install",
            "--registry=https://equals.example.test/",
            "fixture-package",
        ])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(server.request_count(), 0);
    assert_eq!(
        std::fs::read_to_string(&log).unwrap(),
        format!(
            "unset|install --registry {explicit} fixture-package\nunset|install --registry=https://equals.example.test/ fixture-package\n"
        )
    );
}

#[cfg(unix)]
#[test]
fn explicit_registry_environment_is_preserved_without_probe() {
    let temporary = tempfile::tempdir().unwrap();
    let project = temporary.path().join("project");
    let log = temporary.path().join("manager.log");
    install_npm_fixture(
        temporary.path(),
        &project,
        &format!(
            "#!/bin/sh\nprintf '%s|%s\n' \"$npm_config_registry\" \"$*\" >> {}\nexit 0\n",
            log.display()
        ),
        "#!/bin/sh\nexit 0\n",
    );
    let server = ProbeServer::start("200 OK");
    // Under the default mode the ambient variable is only a candidate and the
    // configured registry is still probed; `env` mode is what promises the
    // variable is honoured without any probe, which is what this test is about.
    configure_registry_with_mode(temporary.path(), server.url(), Some("env"));

    let explicit = "https://environment.example.test/";
    let output = isolated_command(temporary.path(), &project)
        .args(["npm", "install", "fixture-package"])
        .env("npm_config_registry", explicit)
        .output()
        .unwrap();

    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(server.request_count(), 0);
    assert_eq!(
        std::fs::read_to_string(log).unwrap(),
        format!("{explicit}|install fixture-package\n")
    );
}

#[cfg(unix)]
#[test]
fn unavailable_registry_does_not_execute_manager() {
    let temporary = tempfile::tempdir().unwrap();
    let project = temporary.path().join("project");
    let log = temporary.path().join("manager.log");
    install_npm_fixture(
        temporary.path(),
        &project,
        &format!(
            "#!/bin/sh\nprintf 'executed\n' >> {}\nexit 0\n",
            log.display()
        ),
        "#!/bin/sh\nexit 0\n",
    );
    let server = ProbeServer::start("503 Service Unavailable");
    configure_registry(temporary.path(), server.url());

    let output = isolated_command(temporary.path(), &project)
        .args(["npm", "install", "fixture-package"])
        .output()
        .unwrap();

    assert_eq!(output.status.code(), Some(1));
    assert_eq!(server.wait_for_requests(1), 1);
    server.assert_anonymous();
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("no reachable package registry"),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(!log.exists(), "unavailable registry still ran npm");
}

#[cfg(unix)]
#[test]
fn non_fetching_manager_command_does_not_probe() {
    let temporary = tempfile::tempdir().unwrap();
    let project = temporary.path().join("project");
    let log = temporary.path().join("manager.log");
    install_npm_fixture(
        temporary.path(),
        &project,
        &format!(
            "#!/bin/sh\nprintf '%s\n' \"$*\" >> {}\nexit 0\n",
            log.display()
        ),
        "#!/bin/sh\nexit 0\n",
    );
    let server = ProbeServer::start("200 OK");
    configure_registry(temporary.path(), server.url());

    let output = isolated_command(temporary.path(), &project)
        .args(["npm", "--version"])
        .output()
        .unwrap();

    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(server.request_count(), 0);
    assert_eq!(std::fs::read_to_string(log).unwrap(), "--version\n");
}

#[cfg(unix)]
#[test]
fn non_manager_shim_does_not_probe() {
    use std::os::unix::fs::PermissionsExt;

    let temporary = tempfile::tempdir().unwrap();
    let project = temporary.path().join("project");
    std::fs::create_dir_all(&project).unwrap();
    std::fs::write(project.join("osdk.toml"), "[tools]\nnode = \"1.0.0\"\n").unwrap();
    let node = temporary.path().join("installs/node/1.0.0/bin/node");
    std::fs::create_dir_all(node.parent().unwrap()).unwrap();
    std::fs::write(&node, "#!/bin/sh\nprintf 'node\n'\n").unwrap();
    std::fs::set_permissions(&node, std::fs::Permissions::from_mode(0o755)).unwrap();
    std::fs::write(
        temporary.path().join("installs/node/1.0.0/.osdk-complete"),
        b"",
    )
    .unwrap();
    let server = ProbeServer::start("200 OK");
    configure_registry(temporary.path(), server.url());

    let output = isolated_command(temporary.path(), &project)
        .arg("node")
        .output()
        .unwrap();

    assert!(output.status.success());
    assert_eq!(server.request_count(), 0);
    assert_eq!(String::from_utf8(output.stdout).unwrap(), "node\n");
}

#[cfg(unix)]
#[test]
fn lifecycle_path_uses_real_manager_instead_of_reentering_shims() {
    let temporary = tempfile::tempdir().unwrap();
    let project = temporary.path().join("project");
    let log = temporary.path().join("manager.log");
    install_npm_fixture(
        temporary.path(),
        &project,
        &format!(
            "#!/bin/sh\nprintf '%s\n' \"$(command -v npm)\" > {}\nexit 0\n",
            log.display()
        ),
        "#!/bin/sh\nexit 0\n",
    );
    let shims = temporary.path().join("data/shims");
    std::fs::create_dir_all(&shims).unwrap();
    std::os::unix::fs::symlink(shim(), shims.join("npm")).unwrap();

    let output = isolated_command(temporary.path(), &project)
        .args(["npm", "--version"])
        .env("PATH", &shims)
        .output()
        .unwrap();

    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        std::fs::read_to_string(log).unwrap().trim(),
        temporary
            .path()
            .join("installs/npm/2.0.0/bin/npm")
            .display()
            .to_string()
    );
}

#[cfg(unix)]
#[test]
fn untrusted_project_registry_is_rejected_but_safe_pins_still_run() {
    let temporary = tempfile::tempdir().unwrap();
    let project = temporary.path().join("project");
    let log = temporary.path().join("manager.log");
    install_npm_fixture(
        temporary.path(),
        &project,
        &format!(
            "#!/bin/sh\nprintf 'executed\n' >> {}\nexit 0\n",
            log.display()
        ),
        "#!/bin/sh\nexit 0\n",
    );
    let safe = isolated_command(temporary.path(), &project)
        .args(["npm", "--version"])
        .output()
        .unwrap();
    assert!(safe.status.success());

    std::fs::write(
        project.join("osdk.toml"),
        "[tools]\nnpm = \"2.0.0\"\nnode = \"1.0.0\"\n[registries.npm]\nurls = [\"https://registry.example.test/\"]\n",
    )
    .unwrap();
    let rejected = isolated_command(temporary.path(), &project)
        .args(["npm", "install", "fixture-package"])
        .output()
        .unwrap();
    assert_eq!(rejected.status.code(), Some(1));
    assert!(
        String::from_utf8_lossy(&rejected.stderr).contains("is not trusted"),
        "{}",
        String::from_utf8_lossy(&rejected.stderr)
    );
    assert_eq!(std::fs::read_to_string(log).unwrap(), "executed\n");
}

#[cfg(unix)]
#[test]
fn malformed_registry_configuration_fails_closed() {
    let temporary = tempfile::tempdir().unwrap();
    let project = temporary.path().join("project");
    let log = temporary.path().join("manager.log");
    install_npm_fixture(
        temporary.path(),
        &project,
        &format!(
            "#!/bin/sh\nprintf 'executed\n' >> {}\nexit 0\n",
            log.display()
        ),
        "#!/bin/sh\nexit 0\n",
    );
    let config = temporary.path().join("config/config.toml");
    std::fs::create_dir_all(config.parent().unwrap()).unwrap();
    std::fs::write(
        config,
        "[registries.npm]\nurls = [\"not a registry URL\"]\n",
    )
    .unwrap();

    let output = isolated_command(temporary.path(), &project)
        .args(["npm", "install", "fixture-package"])
        .output()
        .unwrap();

    assert_eq!(output.status.code(), Some(1));
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("invalid registry URL"),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(!log.exists(), "manager must not run with discarded policy");
}

#[cfg(unix)]
#[test]
fn independent_npm_backend_wins_over_bundled_node_npm() {
    use std::os::unix::fs::PermissionsExt;

    let temporary = tempfile::tempdir().unwrap();
    let project = temporary.path().join("project");
    std::fs::create_dir_all(&project).unwrap();
    std::fs::write(
        project.join("package.json"),
        r#"{"engines":{"node":"1.0.0"},"packageManager":"npm@2.0.0"}"#,
    )
    .unwrap();
    for (path, output) in [
        ("installs/node/1.0.0/bin/node", "node"),
        ("installs/node/1.0.0/bin/npm", "bundled"),
        ("installs/npm/2.0.0/bin/npm", "independent"),
    ] {
        let executable = temporary.path().join(path);
        std::fs::create_dir_all(executable.parent().unwrap()).unwrap();
        std::fs::write(&executable, format!("#!/bin/sh\nprintf '{output}\\n'\n")).unwrap();
        std::fs::set_permissions(&executable, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    for marker in [
        temporary.path().join("installs/node/1.0.0/.osdk-complete"),
        temporary.path().join("installs/npm/2.0.0/.osdk-complete"),
    ] {
        std::fs::write(marker, b"").unwrap();
    }

    let output = isolated_command(temporary.path(), &project)
        .args(["npm"])
        .output()
        .unwrap();
    assert!(output.status.success());
    assert_eq!(String::from_utf8(output.stdout).unwrap(), "independent\n");
}

#[cfg(unix)]
#[test]
fn direct_shims_use_versioned_manager_native_caches_and_preserve_overrides() {
    use std::os::unix::fs::PermissionsExt;

    let temporary = tempfile::tempdir().unwrap();
    let project = temporary.path().join("project");
    std::fs::create_dir_all(&project).unwrap();
    let node = temporary.path().join("installs/node/1.0.0/bin/node");
    std::fs::create_dir_all(node.parent().unwrap()).unwrap();
    std::fs::write(&node, "#!/bin/sh\nexit 0\n").unwrap();
    std::fs::set_permissions(&node, std::fs::Permissions::from_mode(0o755)).unwrap();
    std::fs::write(
        temporary.path().join("installs/node/1.0.0/.osdk-complete"),
        b"",
    )
    .unwrap();

    let cases = [
        (
            "npm",
            "11.5.2",
            "bin/npm",
            "${npm_config_cache-unset}",
            "npm",
            "npm_config_cache",
        ),
        (
            "pnpm",
            "10.15.0",
            "bin/pnpm",
            "${PNPM_HOME-unset}|${npm_config_store_dir-unset}|${pnpm_config_store_dir-unset}",
            "pnpm|pnpm-store|unset",
            "npm_config_store_dir",
        ),
        (
            "pnpm",
            "11.0.0",
            "bin/pnpm",
            "${PNPM_HOME-unset}|${npm_config_store_dir-unset}|${pnpm_config_store_dir-unset}",
            "pnpm|unset|pnpm-store",
            "pnpm_config_store_dir",
        ),
        (
            "yarn",
            "1.22.22",
            "bin/yarn",
            "${YARN_CACHE_FOLDER-unset}|${YARN_GLOBAL_FOLDER-unset}|${YARN_ENABLE_GLOBAL_CACHE-unset}",
            "yarn-classic|yarn|unset",
            "YARN_CACHE_FOLDER",
        ),
        (
            "yarn",
            "4.10.3",
            "bin/yarn",
            "${YARN_CACHE_FOLDER-unset}|${YARN_GLOBAL_FOLDER-unset}|${YARN_ENABLE_GLOBAL_CACHE-unset}",
            "unset|yarn|unset",
            "YARN_ENABLE_GLOBAL_CACHE",
        ),
    ];

    for (manager, version, relative_executable, shell_value, expected_suffix, override_key) in cases
    {
        std::fs::write(
            project.join("package.json"),
            format!(r#"{{"engines":{{"node":"1.0.0"}},"packageManager":"{manager}@{version}"}}"#),
        )
        .unwrap();
        let install = temporary
            .path()
            .join(format!("installs/{manager}/{version}"));
        let executable = install.join(relative_executable);
        std::fs::create_dir_all(executable.parent().unwrap()).unwrap();
        std::fs::write(
            &executable,
            format!("#!/bin/sh\nprintf '%s\n' \"{shell_value}\"\n"),
        )
        .unwrap();
        std::fs::set_permissions(&executable, std::fs::Permissions::from_mode(0o755)).unwrap();
        std::fs::write(install.join(".osdk-complete"), b"").unwrap();

        let output = isolated_command(temporary.path(), &project)
            .arg(manager)
            .arg("--version")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{manager}@{version}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let expected = expected_suffix
            .split('|')
            .enumerate()
            .map(|(i, part)| {
                if part == "unset" {
                    part.to_string()
                } else if (manager == "pnpm" && i == 0) || (manager == "yarn" && i == 1) {
                    // PNPM_HOME / YARN_GLOBAL_FOLDER are redirected to the
                    // controlled global home.
                    temporary
                        .path()
                        .join("data/global")
                        .join(part)
                        .display()
                        .to_string()
                } else {
                    temporary
                        .path()
                        .join("cache/pkg")
                        .join(part)
                        .display()
                        .to_string()
                }
            })
            .collect::<Vec<_>>()
            .join("|");
        assert_eq!(String::from_utf8(output.stdout).unwrap().trim(), expected);

        let custom = format!("/custom/{manager}-{version}");
        let output = isolated_command(temporary.path(), &project)
            .arg(manager)
            .arg("--version")
            .env(override_key, &custom)
            .output()
            .unwrap();
        assert!(output.status.success());
        assert!(
            String::from_utf8_lossy(&output.stdout).contains(&custom),
            "{manager}@{version} did not preserve {override_key}: {}",
            String::from_utf8_lossy(&output.stdout)
        );

        let forced_global = match manager {
            // PNPM_HOME / YARN_GLOBAL_FOLDER are forced location variables: a
            // pre-existing user value is overridden by the controlled global
            // home so a direct global install lands under osdk rather than the
            // user's old setup.
            "pnpm" => Some(("PNPM_HOME", "pnpm")),
            "yarn" => Some(("YARN_GLOBAL_FOLDER", "yarn")),
            _ => None,
        };
        if let Some((forced_key, global_dir)) = forced_global {
            let output = isolated_command(temporary.path(), &project)
                .arg(manager)
                .arg("--version")
                .env(forced_key, "/custom/forced-home")
                .output()
                .unwrap();
            assert!(output.status.success());
            let stdout = String::from_utf8_lossy(&output.stdout);
            let managed_home = temporary
                .path()
                .join(format!("data/global/{global_dir}"))
                .display()
                .to_string();
            assert!(
                stdout.contains(&managed_home),
                "did not use managed {forced_key}: {stdout}"
            );
            assert!(
                !stdout.contains("/custom/forced-home"),
                "kept pre-existing {forced_key}: {stdout}"
            );
        }
    }
}

#[cfg(unix)]
#[test]
fn native_global_js_uses_selected_node_without_a_package_manager_install() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    for version in ["20.1.0", "22.1.0"] {
        let install = root.join("installs/node").join(version);
        write_executable(
            &install.join("bin/node"),
            &format!("#!/bin/sh\necho NODE_{version}\n"),
        );
        std::fs::write(install.join(".osdk-complete"), "").unwrap();
    }
    for directory in ["npm/bin", "pnpm/bin", "yarn/node_modules/.bin"] {
        let launcher = root
            .join("data/global")
            .join(directory)
            .join("global-probe");
        write_executable(&launcher, "#!/usr/bin/env node\n");
        for version in ["20.1.0", "22.1.0"] {
            std::fs::write(
                root.join("osdk.toml"),
                format!("[tools]\nnode='{version}'\n"),
            )
            .unwrap();
            let output = isolated_command(root, root)
                .arg("global-probe")
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "{directory}: {}",
                String::from_utf8_lossy(&output.stderr)
            );
            assert_eq!(
                String::from_utf8_lossy(&output.stdout).trim(),
                format!("NODE_{version}")
            );
        }
        // A missing pin and an absent selection must never pick another install.
        std::fs::write(root.join("osdk.toml"), "[tools]\nnode='99.0.0'\n").unwrap();
        let output = isolated_command(root, root)
            .arg("global-probe")
            .output()
            .unwrap();
        assert!(!output.status.success());
        assert!(String::from_utf8_lossy(&output.stderr).contains("not installed"));
        std::fs::remove_file(root.join("osdk.toml")).unwrap();
        let output = isolated_command(root, root)
            .arg("global-probe")
            .output()
            .unwrap();
        assert!(!output.status.success());
        assert!(String::from_utf8_lossy(&output.stderr).contains("osdk use --global node@"));
        assert!(output.stdout.is_empty());
        std::fs::remove_file(launcher).unwrap();
    }
}

/// An unmigrated Node directory still holds launchers from legacy `npm i -g`
/// runs. Subprocesses of Node, of shared globals and of dynamic npm tools must
/// reach the shared copy first while `node` stays each project's selection.
#[cfg(unix)]
#[test]
fn unmigrated_node_children_prefer_shared_npm_commands_but_keep_node() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let child = root.join("child.sh");
    std::fs::write(
        &child,
        "printf '%s|%s|%s|%s|%s|%s|%s\\n' \"$(node --version)\" \"$(node -p process.execPath)\" \"$(npm)\" \"$(npx)\" \"$(corepack)\" \"$(command -v probe-cmd)\" \"$(probe-cmd)\"\n",
    )
    .unwrap();
    let shared = root.join("data/global/npm/bin");
    let write_shared = || {
        write_executable(
            &shared.join("probe-cmd"),
            "#!/usr/bin/env node\necho SHARED\n",
        );
        write_executable(
            &shared.join("parent-probe"),
            &format!("#!/usr/bin/env node\nexec /bin/sh '{}'\n", child.display()),
        );
    };
    let mut projects = Vec::new();
    for version in ["20.1.0", "22.1.0"] {
        let install = root.join("installs/node").join(version);
        write_executable(
            &install.join("bin/node"),
            &format!(
                "#!/bin/sh\ncase \"$1\" in\n--version) echo v{version};;\n-p) echo '{}';;\n*) exec /bin/sh \"$@\";;\nesac\n",
                install.join("bin/node").display()
            ),
        );
        write_executable(
            &install.join("bin/probe-cmd"),
            &format!("#!/bin/sh\necho LEGACY_{version}\n"),
        );
        for command in ["npm", "npx", "corepack"] {
            write_executable(
                &install.join("bin").join(command),
                &format!("#!/bin/sh\necho {command}_{version}\n"),
            );
        }
        std::fs::write(install.join(".osdk-complete"), "").unwrap();
        let project = root.join(format!("project-{version}"));
        std::fs::create_dir_all(&project).unwrap();
        std::fs::write(
            project.join("osdk.toml"),
            format!("[tools]\nnode='{version}'\n"),
        )
        .unwrap();
        projects.push((version, install.join("bin/node"), project));
    }
    let run = |project: &Path, args: &[&std::ffi::OsStr]| {
        let output = isolated_command(root, project)
            .args(args)
            .env("OSDK_TRUSTED_CONFIG_PATHS", project)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap()
    };
    let node_child = [std::ffi::OsStr::new("node"), child.as_os_str()];
    let global_child = [std::ffi::OsStr::new("parent-probe")];
    let expected = |version: &str, node: &Path, probe: &Path, marker: &str| {
        format!(
            "v{version}|{}|npm_{version}|npx_{version}|corepack_{version}|{}|{marker}\n",
            node.display(),
            probe.display()
        )
    };

    write_shared();
    for (version, node, project) in &projects {
        let expected = expected(version, node, &shared.join("probe-cmd"), "SHARED");
        assert_eq!(run(project, &node_child), expected, "node shim");
        assert_eq!(run(project, &global_child), expected, "shared global");
    }

    // The same child must use the selected Node and the shared ordinary tool
    // when any of the runtime names is also present in the shared prefix.
    for reserved in ["node", "npm", "npx", "corepack"] {
        let collision = shared.join(reserved);
        write_executable(&collision, "#!/bin/sh\necho HIJACKED\n");
        for (version, node, project) in &projects {
            let expected = expected(version, node, &shared.join("probe-cmd"), "SHARED");
            assert_eq!(
                run(project, &node_child),
                expected,
                "node shim with {reserved}"
            );
            assert_eq!(
                run(project, &global_child),
                expected,
                "shared global with {reserved}"
            );
        }
        std::fs::remove_file(collision).unwrap();
    }

    // An empty or absent shared prefix leaves the legacy copies reachable.
    for entry in std::fs::read_dir(&shared).unwrap() {
        std::fs::remove_file(entry.unwrap().path()).unwrap();
    }
    let (version, node, project) = &projects[0];
    let expected = expected(
        version,
        node,
        &node.with_file_name("probe-cmd"),
        &format!("LEGACY_{version}"),
    );
    assert_eq!(run(project, &node_child), expected);
    std::fs::remove_dir_all(root.join("data/global")).unwrap();
    assert_eq!(run(project, &node_child), expected);
    // Legacy launchers were never touched.
    for (version, _, _) in &projects {
        let legacy = root.join(format!("installs/node/{version}/bin/probe-cmd"));
        assert_eq!(
            std::fs::read_to_string(legacy).unwrap(),
            format!("#!/bin/sh\necho LEGACY_{version}\n")
        );
    }
}

/// A dynamic npm tool keeps its own bins first, then the shared npm prefix,
/// ahead of legacy launchers beside the Node its manifest recorded.
#[cfg(unix)]
#[test]
fn dynamic_npm_tool_children_prefer_own_and_shared_bins_over_legacy_node_launchers() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let project = root.join("project");
    install_dynamic_npm_fixture(
        root,
        &project,
        "tool.probe",
        "npm:probe-tool",
        "1.0.0",
        "probe-tool",
        "#!/bin/sh\nprintf '%s|%s|%s\\n' \"$(command -v node)\" \"$(probe-cmd)\" \"$(own-cmd)\"\n",
        "#!/bin/sh\nexec /bin/sh \"$@\"\n",
    );
    let node_bin = root.join("installs/node/1.0.0/bin");
    write_executable(&node_bin.join("probe-cmd"), "#!/bin/sh\necho LEGACY\n");
    write_executable(&node_bin.join("own-cmd"), "#!/bin/sh\necho LEGACY\n");
    let shared = root.join("data/global/npm/bin");
    write_executable(
        &shared.join("probe-cmd"),
        "#!/usr/bin/env node\necho SHARED\n",
    );
    write_executable(
        &shared.join("own-cmd"),
        "#!/usr/bin/env node\necho SHARED\n",
    );
    write_executable(
        &isolated_dynamic_npm_root(root, "npm:probe-tool", "1.0.0")
            .join("project/node_modules/probe-tool/bin/own-cmd"),
        "#!/bin/sh\necho TOOL\n",
    );
    let output = isolated_command(root, &project)
        .arg("probe-tool")
        .env("OSDK_TRUSTED_CONFIG_PATHS", &project)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        format!("{}|SHARED|TOOL\n", node_bin.join("node").display())
    );
}

#[cfg(unix)]
#[test]
fn native_global_system_node_restores_original_prefix() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let bin = root.join("external/bin");
    write_executable(&bin.join("node"), "#!/bin/sh\nif [ \"$1\" = '--version' ]; then echo v22.1.0; else echo \"$npm_config_prefix\"; fi\n");
    write_executable(
        &root.join("data/global/npm/bin/global-probe"),
        "#!/usr/bin/env node\n",
    );
    std::fs::write(
        root.join("osdk.toml"),
        "[settings.precedence]\ntool_order=['system']\n",
    )
    .unwrap();
    let output = isolated_command(root, root)
        .arg("global-probe")
        .env("PATH", bin)
        .env("npm_config_prefix", "stale-osdk-prefix")
        .env("OSDK_MANAGED_ENV", "npm_config_prefix")
        .env("OSDK_ORIG_npm_config_prefix_PRESENT", "1")
        .env("OSDK_ORIG_npm_config_prefix", "native-prefix")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout).trim(),
        "native-prefix"
    );
}

#[cfg(unix)]
#[test]
fn native_global_bun_and_deno_do_not_resolve_unrelated_node() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    for owner in ["bun", "deno"] {
        let install = root.join("installs").join(owner).join("1.2.3");
        let host_path = if owner == "deno" {
            install.join(owner)
        } else {
            install.join("bin").join(owner)
        };
        write_executable(&host_path, &format!("#!/bin/sh\necho HOST_{owner}\n"));
        std::fs::write(install.join(".osdk-complete"), "").unwrap();
        let launcher = root
            .join("data/global")
            .join(owner)
            .join("bin/global-probe");
        write_executable(&launcher, &format!("#!/usr/bin/env {owner}\n"));
        std::fs::write(
            root.join("osdk.toml"),
            format!("[tools]\n{owner}='1.2.3'\n"),
        )
        .unwrap();
        std::fs::write(root.join(".nvmrc"), "https://invalid.example/node\n").unwrap();
        let output = isolated_command(root, root)
            .arg("global-probe")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{owner}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(
            String::from_utf8_lossy(&output.stdout).trim(),
            format!("HOST_{owner}")
        );
        std::fs::remove_file(launcher).unwrap();
    }
}

#[cfg(unix)]
#[test]
fn native_global_cargo_and_go_commands_do_not_need_compiler_selection() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    for directory in ["data/cargo/bin", "data/global/go/bin"] {
        let launcher = root.join(directory).join("global-probe");
        write_executable(&launcher, "#!/bin/sh\necho STANDALONE\n");
        let output = isolated_command(root, root)
            .arg("global-probe")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{directory}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(String::from_utf8_lossy(&output.stdout).trim(), "STANDALONE");
        std::fs::remove_file(launcher).unwrap();
    }
}

#[test]
fn npm_without_selection_explains_bundled_node_and_global_default() {
    let temp = tempfile::tempdir().unwrap();
    let output = isolated_command(temp.path(), temp.path())
        .args(["npm", "i", "-g", "example"])
        .output()
        .unwrap();
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("bundled npm"), "{stderr}");
    assert!(stderr.contains("osdk use --global node@"), "{stderr}");
}

#[cfg(unix)]
#[test]
fn native_global_binary_needs_no_node_and_rustup_alias_stays_a_tool() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let launcher = root.join("data/global/npm/bin/native-probe");
    std::fs::create_dir_all(launcher.parent().unwrap()).unwrap();
    // macOS can kill a relocated copy of a system binary, so link to the original
    // instead. It must be a program that ignores the name it runs under: on
    // uutils coreutils (Ubuntu runners now) /bin/echo is a multi-call binary
    // that refuses to run as `native-probe`. /bin/sh (dash, bash, the macOS
    // launcher) is native and does not dispatch on its name.
    std::os::unix::fs::symlink("/bin/sh", &launcher).unwrap();
    let output = isolated_command(root, root)
        .args(["native-probe", "-c", "echo NATIVE_OK"])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&output.stdout).trim(), "NATIVE_OK");
    let cargo_bin = root.join("data/cargo/bin");
    write_executable(&cargo_bin.join("rustup"), "#!/bin/sh\necho MUST_NOT_RUN\n");
    std::fs::hard_link(cargo_bin.join("rustup"), cargo_bin.join("proxy-alias")).unwrap();
    let output = isolated_command(root, root)
        .arg("proxy-alias")
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(output.stdout.is_empty());
}

#[cfg(windows)]
#[test]
fn unmigrated_windows_node_children_prefer_shared_npm_commands_but_keep_node() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("Node packages 中文");
    let install = root.join("installs/node/22.1.0");
    let shared = root.join("data/global/npm");
    std::fs::create_dir_all(&install).unwrap();
    std::fs::create_dir_all(&shared).unwrap();
    std::fs::write(root.join("osdk.toml"), "[tools]\nnode='22.1.0'\n").unwrap();
    std::fs::write(install.join(".osdk-complete"), "").unwrap();
    std::fs::write(install.join("runtime-version"), "v22.1.0\r\n").unwrap();
    std::fs::write(
        install.join("node.cmd"),
        "@echo off\r\nif \"%~1\"==\"--version\" goto version\r\ncall \"%~1\"\r\nexit /b %errorlevel%\r\n:version\r\ntype \"%~dp0runtime-version\"\r\nexit /b %errorlevel%\r\n",
    )
    .unwrap();
    std::fs::write(install.join("probe-cmd.cmd"), "@echo LEGACY\r\n").unwrap();
    std::fs::write(shared.join("node.cmd"), "@echo HIJACKED\r\n").unwrap();
    std::fs::write(
        shared.join("probe-cmd.cmd"),
        "@echo off\r\necho SHARED\r\necho %~dp0\r\nexit /b 0\r\n",
    )
    .unwrap();
    std::fs::write(
        shared.join("parent-probe.cmd"),
        "@echo off\r\ncall \"%~1\"\r\n",
    )
    .unwrap();
    let child = root.join("child.cmd");
    std::fs::write(
        &child,
        "@echo off\r\ncall node.cmd --version\r\nif errorlevel 1 exit /b %errorlevel%\r\ncall probe-cmd.cmd\r\n",
    )
    .unwrap();
    for entry in ["node", "parent-probe"] {
        let output = isolated_command(&root, &root)
            .arg(entry)
            .arg(&child)
            .env("OSDK_TRUSTED_CONFIG_PATHS", &root)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{entry} exited {}\n{}\n{}",
            output.status,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        let stdout = String::from_utf8_lossy(&output.stdout);
        let lines: Vec<_> = stdout.lines().map(str::trim_end).collect();
        assert_eq!(lines.len(), 3, "{entry}: {stdout}");
        assert_eq!(lines[0], "v22.1.0", "{entry}");
        assert_eq!(lines[1], "SHARED", "{entry}");
        assert!(
            lines[2].ends_with("data\\global\\npm\\"),
            "{entry}: {stdout}"
        );
    }
}

#[cfg(windows)]
#[test]
fn native_global_windows_launchers_use_selected_node_and_standalone_cargo() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("global packages with spaces");
    std::fs::create_dir_all(&root).unwrap();
    let install = root.join("installs/node/22.1.0");
    std::fs::create_dir_all(&install).unwrap();
    std::fs::write(
        install.join("node.cmd"),
        "@echo off\r\necho SELECTED_NODE\r\n",
    )
    .unwrap();
    std::fs::write(install.join(".osdk-complete"), "").unwrap();
    std::fs::write(root.join("osdk.toml"), "[tools]\nnode='22.1.0'\n").unwrap();
    for directory in ["data/global/npm", "data/global/yarn/node_modules/.bin"] {
        let bin = root.join(directory);
        std::fs::create_dir_all(&bin).unwrap();
        std::fs::write(
            bin.join("global-probe.cmd"),
            "@echo off\r\ncall node.cmd\r\n",
        )
        .unwrap();
        let output = isolated_command(&root, &root)
            .arg("global-probe")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(String::from_utf8_lossy(&output.stdout).contains("SELECTED_NODE"));
        std::fs::remove_file(bin.join("global-probe.cmd")).unwrap();
    }
    std::fs::remove_file(root.join("osdk.toml")).unwrap();
    for directory in ["data/cargo/bin", "data/global/go/bin"] {
        let bin = root.join(directory);
        std::fs::create_dir_all(&bin).unwrap();
        std::fs::write(
            bin.join("native-probe.cmd"),
            "@echo off\r\necho STANDALONE\r\n",
        )
        .unwrap();
        let output = isolated_command(&root, &root)
            .arg("native-probe")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(String::from_utf8_lossy(&output.stdout).contains("STANDALONE"));
        std::fs::remove_file(bin.join("native-probe.cmd")).unwrap();
    }
}

#[cfg(unix)]
#[test]
fn native_global_broken_selected_host_never_escapes_to_ambient_path() {
    use std::os::unix::fs::PermissionsExt;
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let install = root.join("installs/node/22.1.0");
    std::fs::create_dir_all(&install).unwrap();
    std::fs::write(install.join(".osdk-complete"), "").unwrap();
    std::fs::write(root.join("osdk.toml"), "[tools]\nnode='22.1.0'\n").unwrap();
    write_executable(&root.join("ambient/node"), "#!/bin/sh\necho WRONG_HOST\n");
    write_executable(
        &root.join("data/global/npm/bin/global-probe"),
        "#!/usr/bin/env node\n",
    );
    for non_executable in [false, true] {
        if non_executable {
            write_executable(
                &install.join("bin/node"),
                "#!/bin/sh\necho NON_EXECUTABLE\n",
            );
            std::fs::set_permissions(
                install.join("bin/node"),
                std::fs::Permissions::from_mode(0o644),
            )
            .unwrap();
        }
        let output = isolated_command(root, root)
            .arg("global-probe")
            .env("PATH", root.join("ambient"))
            .output()
            .unwrap();
        assert!(!output.status.success());
        assert!(output.stdout.is_empty());
        assert!(String::from_utf8_lossy(&output.stderr).contains("missing or not executable"));
    }
}

/// The shim runs the version `osdk.lock` recorded for the declaration, the
/// one `osdk install` put there -- not the newest install that also matches.
#[cfg(unix)]
#[test]
fn shim_runs_the_locked_version_of_a_project_declaration() {
    let temporary = tempfile::tempdir().unwrap();
    let root = temporary.path();
    let project = root.join("project");
    std::fs::create_dir_all(&project).unwrap();
    std::fs::write(project.join("osdk.toml"), "[tools]\nnode = \"1.0\"\n").unwrap();
    let key = osdk_core::version::lock_pin::platform_key(osdk_core::platform::Platform::current());
    std::fs::write(
        project.join("osdk.lock"),
        format!(
            "schema = 4\n[platforms.{key}.tools.node]\nrequest = \"1.0\"\nversion = \"1.0.0\"\n"
        ),
    )
    .unwrap();
    for version in ["1.0.0", "1.0.5"] {
        write_executable(
            &root.join(format!("installs/node/{version}/bin/node")),
            &format!("#!/bin/sh\nprintf '{version}\n'\n"),
        );
        std::fs::write(
            root.join(format!("installs/node/{version}/.osdk-complete")),
            b"",
        )
        .unwrap();
    }
    let output = isolated_command(root, &project)
        .arg("node")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&output.stdout), "1.0.0\n");
}
