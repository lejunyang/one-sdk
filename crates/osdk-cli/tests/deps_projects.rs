use std::path::{Path, PathBuf};
use std::process::{Command, Output};
fn run(root: &Path, cwd: &Path, args: &[&str]) -> Output {
    run_with_env(root, cwd, args, &[])
}

/// `run` with extra variables in osdk's own environment, the inherited layer
/// under `[deps].env`.
fn run_with_env(root: &Path, cwd: &Path, args: &[&str], extra: &[(&str, &str)]) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_osdk"));
    command
        .args(args)
        .current_dir(cwd)
        .env("OSDK_CONFIG_DIR", root.join("state/config"))
        .env("OSDK_DATA_DIR", root.join("state/data"))
        .env("OSDK_CACHE_DIR", root.join("state/cache"))
        .env("OSDK_INSTALL_DIR", root.join("state/installs"))
        .env("OSDK_STORE_DIR", root.join("state/store"));
    // The npm install policy reads these from the process environment. Clear any
    // inherited value so a developer's exported NODE_ENV cannot change what a
    // fixture install or verify decides.
    for name in [
        "NODE_ENV",
        "npm_config_workspace",
        "NPM_CONFIG_WORKSPACE",
        "npm_config_workspaces",
        "NPM_CONFIG_WORKSPACES",
        "npm_config_userconfig",
        "NPM_CONFIG_USERCONFIG",
        "npm_config_globalconfig",
        "NPM_CONFIG_GLOBALCONFIG",
        "npm_config_omit",
        "NPM_CONFIG_OMIT",
        "npm_config_production",
        "NPM_CONFIG_PRODUCTION",
        "npm_config_include",
        "NPM_CONFIG_INCLUDE",
        "npm_config_only",
        "NPM_CONFIG_ONLY",
        "npm_config_also",
        "NPM_CONFIG_ALSO",
        "npm_config_dev",
        "NPM_CONFIG_DEV",
        "npm_config_optional",
        "NPM_CONFIG_OPTIONAL",
    ] {
        command.env_remove(name);
    }
    command.envs(extra.iter().copied()).output().unwrap()
}
fn write(root: &Path, path: &str, text: &str) {
    let path = root.join(path);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
}

fn sha256_file(path: &Path) -> String {
    use sha2::{Digest, Sha256};
    let digest = Sha256::digest(std::fs::read(path).unwrap());
    digest.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn native_test_cargo() -> PathBuf {
    let cargo = std::env::var_os("OSDK_TEST_CARGO")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(env!("CARGO")));
    assert!(
        cargo.is_absolute() && cargo.is_file() && matching_rustc(&cargo).is_file(),
        "set OSDK_TEST_CARGO to the absolute path of a native Cargo next to rustc: {}",
        cargo.display()
    );
    cargo
}

fn matching_rustc(cargo: &Path) -> PathBuf {
    cargo.with_file_name(format!("rustc{}", std::env::consts::EXE_SUFFIX))
}

struct CargoWorkspace {
    temp: tempfile::TempDir,
    cargo: PathBuf,
}

impl CargoWorkspace {
    fn new(cargo: PathBuf) -> Self {
        let temp = tempfile::Builder::new()
            .prefix("osdk Cargo 工作区 ")
            .tempdir()
            .unwrap();
        let root = temp.path();
        std::fs::create_dir_all(root.join("state/home")).unwrap();
        write(
            root,
            "Cargo.toml",
            "[workspace]\nmembers = ['crates/demo', 'crates/other']\nresolver = '3'\n",
        );
        write(
            root,
            "osdk.toml",
            "[tools]\nrust = '=trial-rust'\n[deps]\nroots = ['crates/demo']\n[deps.cargo]\n",
        );
        write(root, "crates/demo/src/lib.rs", "");
        write(root, "crates/other/src/lib.rs", "");
        write(
            root,
            "crates/demo/Cargo.toml",
            "[package]\nname = 'demo'\nversion = '0.1.0'\nedition = '2024'\n",
        );
        write(
            root,
            "crates/other/Cargo.toml",
            "[package]\nname = 'other'\nversion = '0.1.0'\nedition = '2024'\n",
        );
        Self { temp, cargo }
    }

    fn standalone(cargo: PathBuf) -> Self {
        let fixture = Self::new(cargo);
        let root = fixture.temp.path();
        write(
            root,
            "Cargo.toml",
            "[package]\nname = 'standalone'\nversion = '0.1.0'\nedition = '2024'\n",
        );
        write(root, "src/lib.rs", "");
        write(
            root,
            "osdk.toml",
            "[tools]\nrust = '=trial-rust'\n[deps.cargo]\n",
        );
        fixture
    }

    fn command(&self, program: &Path) -> Command {
        let root = self.temp.path();
        let mut command = Command::new(program);
        command
            .current_dir(root)
            .env("HOME", root.join("state/home"))
            .env("USERPROFILE", root.join("state/home"))
            .env("CARGO_HOME", root.join("state/cargo"))
            .env_remove("CARGO_RESOLVER_LOCKFILE_PATH")
            .env("RUSTUP_HOME", root.join("state/rustup"))
            .env("RUSTC", matching_rustc(&self.cargo))
            .env("CARGO_TARGET_DIR", root.join("state/target"))
            .env("CARGO_NET_OFFLINE", "true");
        command
    }

    fn link_rust(&self) {
        let root = self.temp.path();
        let toolchain = self.cargo.parent().unwrap().parent().unwrap();
        write(root, "state/installs/rust/trial-rust/.osdk-complete", "");
        write(
            root,
            "state/installs/rust/trial-rust/.osdk-linked",
            toolchain.to_str().unwrap(),
        );
    }

    fn link_rust_with_shared_cargo(&self) -> PathBuf {
        let root = self.temp.path();
        let rustc = matching_rustc(&self.cargo);
        let linked = root.join("local-rust");
        std::fs::create_dir_all(linked.join("bin")).unwrap();
        // The linked sysroot contributes rustc, while the shared bin owns Cargo.
        std::fs::copy(&rustc, linked.join("bin").join(rustc.file_name().unwrap())).unwrap();
        write(root, "state/installs/rust/trial-rust/.osdk-complete", "");
        write(
            root,
            "state/installs/rust/trial-rust/.osdk-linked",
            linked.to_str().unwrap(),
        );
        let bin = root.join("state/data/cargo/bin");
        std::fs::create_dir_all(&bin).unwrap();
        bin.join(self.cargo.file_name().unwrap())
    }

    fn native(&self, args: &[&str]) -> Output {
        self.command(&self.cargo).args(args).output().unwrap()
    }

    fn osdk(&self) -> Command {
        let root = self.temp.path();
        let mut command = self.command(Path::new(env!("CARGO_BIN_EXE_osdk")));
        command
            .env("OSDK_OFFLINE", "true")
            .env("OSDK_CONFIG_DIR", root.join("state/config"))
            .env("OSDK_DATA_DIR", root.join("state/data"))
            .env("OSDK_CACHE_DIR", root.join("state/cache"))
            .env("OSDK_INSTALL_DIR", root.join("state/installs"))
            .env("OSDK_STORE_DIR", root.join("state/store"));
        command
    }

    fn run(&self, provider: &str, extra: &[&str]) -> Output {
        self.osdk()
            .args(["deps", provider, "--frozen", "--no-install-tools"])
            .args(extra)
            .output()
            .unwrap()
    }

    fn member(&self, extra: &[&str]) -> Output {
        self.run("//crates/demo:cargo", extra)
    }

    fn generate_lock(&self) -> Vec<u8> {
        let output = self.native(&["generate-lockfile", "--offline"]);
        assert!(output.status.success(), "{output:?}");
        std::fs::read(self.temp.path().join("Cargo.lock")).unwrap()
    }

    fn assert_locks(&self, expected: Option<&[u8]>) {
        let root = self.temp.path();
        match expected {
            Some(bytes) => assert_eq!(std::fs::read(root.join("Cargo.lock")).unwrap(), bytes),
            None => assert!(!root.join("Cargo.lock").exists()),
        }
        assert!(!root.join("crates/demo/Cargo.lock").exists());
    }
}

#[test]
fn cargo_metadata_unavailable_explains_why_a_member_cannot_freeze() {
    let fixture = CargoWorkspace::new(PathBuf::from(env!("CARGO")));
    let output = fixture.member(&["--dry-run"]);
    assert!(!output.status.success(), "{output:?}");
    let error = String::from_utf8_lossy(&output.stderr);
    assert!(
        error.contains("without an installed or linked Cargo"),
        "{error}"
    );
    assert!(error.contains("osdk install rust"), "{error}");
    fixture.assert_locks(None);
}

#[test]
#[cfg_attr(
    all(windows, target_env = "gnu"),
    ignore = "run with Windows Cargo and rustc via OSDK_TEST_CARGO"
)]
fn cargo_standalone_frozen_uses_cargo_from_the_shared_bin() {
    let fixture = CargoWorkspace::standalone(native_test_cargo());
    let lock = fixture.generate_lock();
    let shared = fixture.link_rust_with_shared_cargo();
    std::fs::copy(&fixture.cargo, shared).unwrap();

    let preview = fixture.run("cargo", &["--dry-run"]);
    assert!(preview.status.success(), "{preview:?}");
    assert!(String::from_utf8_lossy(&preview.stdout).contains("cargo fetch --locked"));
    let actual = fixture.run("cargo", &["--explain"]);
    assert!(actual.status.success(), "{actual:?}");
    let stdout = String::from_utf8_lossy(&actual.stdout);
    assert!(stdout.contains("Cargo workspace query:"), "{stdout}");
    assert!(stdout.contains("cargo fetch --locked"), "{stdout}");
    fixture.assert_locks(Some(&lock));
}

#[test]
#[cfg(unix)]
fn cargo_standalone_frozen_selects_linked_rust_for_the_real_proxy() {
    use std::os::unix::fs::symlink;

    let fixture = CargoWorkspace::standalone(native_test_cargo());
    let lock = fixture.generate_lock();
    let root = fixture.temp.path();
    let rustup_home = root.join("state/data/rustup");
    let toolchains = rustup_home.join("toolchains");
    std::fs::create_dir_all(&toolchains).unwrap();
    let host = osdk_core::platform::Platform::current().llvm_triple();
    let native_toolchain = fixture.cargo.parent().unwrap().parent().unwrap();
    symlink(native_toolchain, toolchains.join(format!("stable-{host}"))).unwrap();

    let shared_bin = root.join("state/data/cargo/bin");
    std::fs::create_dir_all(&shared_bin).unwrap();
    let cargo_bin = std::env::var_os("CARGO_HOME").map(|home| PathBuf::from(home).join("bin"));
    let path = std::env::var_os("PATH").unwrap_or_default();
    // In an activated osdk environment, PATH may put dispatch shims first.
    let rustup = cargo_bin
        .into_iter()
        .chain(std::env::split_paths(&path))
        .map(|dir| dir.join("rustup"))
        .find(|program| program.is_file())
        .expect("the real Cargo proxy test requires rustup in CARGO_HOME/bin or on PATH")
        .canonicalize()
        .unwrap();
    // Homebrew's cargo and rustup launchers dispatch to different entry points.
    // Renaming its rustup launcher to cargo still runs the rustup CLI.
    symlink(&rustup, shared_bin.join("rustup")).unwrap();
    let proxy = shared_bin.join("cargo");
    symlink(rustup.with_file_name("cargo"), &proxy).unwrap();

    let linked = root.join("local-rust");
    std::fs::create_dir_all(linked.join("bin")).unwrap();
    symlink(native_toolchain.join("lib"), linked.join("lib")).unwrap();
    symlink(matching_rustc(&fixture.cargo), linked.join("bin/rustc")).unwrap();
    let registration = fixture
        .osdk()
        .env_remove("RUSTUP_TOOLCHAIN")
        .args(["rust", "toolchain", "link", "trial-rust"])
        .arg(&linked)
        .output()
        .unwrap();
    assert!(registration.status.success(), "{registration:?}");

    // A distributor may supply a system-wide default even with a fresh RUSTUP_HOME.
    // Bare Cargo must fail here; only osdk's explicit selection can override this file.
    write(root, "rust-toolchain", "missing-control-toolchain\n");
    let unselected = fixture
        .command(&proxy)
        .env("RUSTUP_HOME", &rustup_home)
        .env("CARGO_HOME", shared_bin.parent().unwrap())
        .env("RUSTUP_AUTO_INSTALL", "0")
        .env_remove("RUSTUP_TOOLCHAIN")
        .args(["fetch", "--locked", "--offline"])
        .output()
        .unwrap();
    assert!(!unselected.status.success(), "{unselected:?}");
    assert!(
        String::from_utf8_lossy(&unselected.stderr).contains("missing-control-toolchain"),
        "{unselected:?}"
    );

    let actual = fixture
        .osdk()
        .env_remove("RUSTUP_TOOLCHAIN")
        .env_remove("RUSTC")
        .args([
            "deps",
            "cargo",
            "--frozen",
            "--no-install-tools",
            "--explain",
        ])
        .output()
        .unwrap();
    assert!(actual.status.success(), "{actual:?}");
    let stdout = String::from_utf8_lossy(&actual.stdout);
    assert!(stdout.contains("Cargo workspace root:"), "{stdout}");
    assert!(
        stdout.contains("cargo fetch --locked --offline"),
        "{stdout}"
    );
    fixture.assert_locks(Some(&lock));
}

#[test]
#[cfg(unix)]
fn cargo_standalone_frozen_rechecks_shared_proxy_when_metadata_fails() {
    use std::os::unix::fs::PermissionsExt;

    let fixture = CargoWorkspace::standalone(native_test_cargo());
    let lock = fixture.generate_lock();
    let proxy = fixture.link_rust_with_shared_cargo();
    for metadata in ["exit 1", "echo 'proxy banner'; exit 0"] {
        std::fs::write(
            &proxy,
            format!(
                "#!/bin/sh\n[ \"$RUSTUP_AUTO_INSTALL\" = '0' ] || exit 2\nif [ \"$1\" = metadata ]; then\n{metadata}\nfi\nexec \"$(dirname \"$RUSTC\")/cargo\" \"$@\"\n"
            ),
        )
        .unwrap();
        std::fs::set_permissions(&proxy, std::fs::Permissions::from_mode(0o755)).unwrap();
        for _ in 0..2 {
            let actual = fixture
                .osdk()
                .env("RUSTUP_AUTO_INSTALL", "1")
                .args(["deps", "cargo", "--frozen", "--no-install-tools"])
                .output()
                .unwrap();
            assert!(actual.status.success(), "{metadata}: {actual:?}");
            assert!(String::from_utf8_lossy(&actual.stdout).contains("cargo fetch --locked"));
        }
    }
    fixture.assert_locks(Some(&lock));
}

#[test]
#[cfg_attr(
    all(windows, target_env = "gnu"),
    ignore = "run with Windows Cargo and rustc via OSDK_TEST_CARGO"
)]
fn cargo_standalone_preserves_lock_when_config_cannot_be_parsed() {
    let fixture = CargoWorkspace::standalone(native_test_cargo());
    fixture.link_rust();
    let root = fixture.temp.path();
    let lock = fixture.generate_lock();
    write(
        root,
        ".cargo/config.toml",
        "term = {\n    progress.when = 'never',\n}\n",
    );
    let native = fixture.native(&["fetch", "--locked", "--offline"]);
    assert!(native.status.success(), "{native:?}");
    let run = || {
        fixture
            .osdk()
            .args(["deps", "cargo", "--no-install-tools"])
            .output()
            .unwrap()
    };
    for _ in 0..2 {
        let actual = run();
        assert!(actual.status.success(), "{actual:?}");
        assert!(String::from_utf8_lossy(&actual.stdout).contains("cargo fetch --locked"));
    }
    let manifest = std::fs::read_to_string(root.join("Cargo.toml")).unwrap();
    write(root, "Cargo.toml", &manifest.replace("0.1.0", "0.2.0"));
    let actual = run();
    let bytes = std::fs::read(root.join("Cargo.lock")).unwrap();
    assert!(
        !actual.status.success() && bytes == lock,
        "expected stale-lock rejection and identical bytes, got {actual:?}, unchanged={}",
        bytes == lock
    );
    assert!(String::from_utf8_lossy(&actual.stdout).contains("cargo fetch --locked"));
}

#[test]
#[cfg_attr(
    all(windows, target_env = "gnu"),
    ignore = "run with Windows Cargo and rustc via OSDK_TEST_CARGO"
)]
fn cargo_standalone_does_not_record_an_unconfirmed_lock() {
    let fixture = CargoWorkspace::standalone(native_test_cargo());
    fixture.link_rust();
    let root = fixture.temp.path();
    let local_lock = fixture.generate_lock();
    let manifest = std::fs::read_to_string(root.join("Cargo.toml")).unwrap();
    write(root, "Cargo.toml", &manifest.replace("0.1.0", "0.2.0"));
    let alternate = root.join("alternate/Cargo.lock");
    std::fs::create_dir(alternate.parent().unwrap()).unwrap();
    let generated = fixture
        .command(&fixture.cargo)
        .env("CARGO_RESOLVER_LOCKFILE_PATH", &alternate)
        .args(["generate-lockfile", "--offline"])
        .output()
        .unwrap();
    assert!(generated.status.success(), "{generated:?}");
    let alternate_lock = std::fs::read(&alternate).unwrap();
    assert_ne!(local_lock, alternate_lock);
    write(
        root,
        ".cargo/config.toml",
        "term = {\n    progress.when = 'never',\n}\n[resolver]\nlockfile-path = 'alternate/Cargo.lock'\n",
    );

    let actual = fixture
        .osdk()
        .args(["deps", "cargo", "--no-install-tools"])
        .output()
        .unwrap();
    assert!(actual.status.success(), "{actual:?}");
    assert!(String::from_utf8_lossy(&actual.stdout).contains("cargo fetch --locked"));
    fixture.assert_locks(Some(&local_lock));
    assert_eq!(std::fs::read(&alternate).unwrap(), alternate_lock);

    let saved: toml::Value =
        toml::from_str(&std::fs::read_to_string(root.join("osdk.lock")).unwrap()).unwrap();
    let cargo = saved["deps"]["cargo"].as_table().unwrap();
    assert!(!cargo.contains_key("native_lock"), "{cargo:?}");
    std::fs::remove_file(root.join("Cargo.lock")).unwrap();
    let verified = fixture
        .osdk()
        .args(["deps", "cargo", "--verify"])
        .output()
        .unwrap();
    assert!(verified.status.success(), "{verified:?}");
    fixture.assert_locks(None);
    assert_eq!(std::fs::read(alternate).unwrap(), alternate_lock);
}

#[test]
#[cfg_attr(
    all(windows, target_env = "gnu"),
    ignore = "run with Windows Cargo and rustc via OSDK_TEST_CARGO"
)]
fn cargo_frozen_prepares_rust_before_accepting_a_local_lock() {
    let cargo = native_test_cargo();
    for workspace_member in [false, true] {
        let fixture = CargoWorkspace::new(cargo.clone());
        let root = fixture.temp.path();
        let config = root.join("osdk.toml");
        let mut config_text = std::fs::read_to_string(&config).unwrap();
        let provider = if workspace_member {
            let lock = fixture.generate_lock();
            std::fs::write(root.join("crates/demo/Cargo.lock"), lock).unwrap();
            std::fs::remove_file(root.join("Cargo.lock")).unwrap();
            "//crates/demo:cargo"
        } else {
            write(
                root,
                "Cargo.toml",
                "[package]\nname = 'standalone'\nversion = '0.1.0'\nedition = '2024'\n",
            );
            write(root, "src/lib.rs", "");
            fixture.generate_lock();
            config_text = config_text.replace("[deps]\nroots = ['crates/demo']\n", "");
            "cargo"
        };
        // Cached native binaries, without the marker used by osdk to select Rust.
        // Preseed the rustup bootstrap as well so tool preparation stays offline.
        write(
            root,
            &format!(
                "state/data/cargo/bin/rustup{}",
                std::env::consts::EXE_SUFFIX
            ),
            "",
        );
        let bin = root.join("state/data/rustup/toolchains/trial-rust/bin");
        std::fs::create_dir_all(&bin).unwrap();
        for binary in [&cargo, &matching_rustc(&cargo)] {
            std::fs::copy(binary, bin.join(binary.file_name().unwrap())).unwrap();
        }
        std::fs::write(config, config_text).unwrap();
        let marker = root.join("state/installs/rust/trial-rust/.osdk-complete");
        let local_lock = root.join(if workspace_member {
            "crates/demo/Cargo.lock"
        } else {
            "Cargo.lock"
        });
        let bytes = std::fs::read(&local_lock).unwrap();

        let preview = fixture.run(provider, &["--dry-run"]);
        assert!(preview.status.success(), "{preview:?}");
        assert!(String::from_utf8_lossy(&preview.stdout).contains("cargo fetch --locked"));
        assert!(!marker.exists());

        let forbidden = fixture.run(provider, &[]);
        assert!(!forbidden.status.success(), "{forbidden:?}");
        assert!(String::from_utf8_lossy(&forbidden.stderr).contains("--no-install-tools"));
        assert!(!marker.exists());

        let actual = fixture
            .osdk()
            .env("OSDK_TRUSTED_CONFIG_PATHS", root.join("osdk.toml"))
            .args(["deps", provider, "--frozen"])
            .output()
            .unwrap();
        assert!(marker.is_file(), "{actual:?}");
        if workspace_member {
            assert!(!actual.status.success(), "{actual:?}");
            assert!(
                String::from_utf8_lossy(&actual.stderr)
                    .contains("no Cargo.lock in Cargo workspace root"),
                "{actual:?}"
            );
            assert!(!root.join("Cargo.lock").exists());
        } else {
            assert!(actual.status.success(), "{actual:?}");
            assert!(String::from_utf8_lossy(&actual.stdout).contains("cargo fetch --locked"));
        }
        assert_eq!(std::fs::read(local_lock).unwrap(), bytes);
    }
}

#[test]
#[cfg_attr(
    all(windows, target_env = "gnu"),
    ignore = "run with Windows Cargo and rustc via OSDK_TEST_CARGO"
)]
fn cargo_workspace_member_frozen_uses_the_native_root_lock() {
    let cargo = native_test_cargo();
    for scenario in ["valid", "missing", "stale", "excluded", "unlisted"] {
        let fixture = CargoWorkspace::new(cargo.clone());
        fixture.link_rust();
        let root = fixture.temp.path();
        if scenario == "excluded" || scenario == "unlisted" {
            let exclude = if scenario == "excluded" {
                "exclude = ['crates/demo']\n"
            } else {
                ""
            };
            write(
                root,
                "Cargo.toml",
                &format!("[workspace]\nmembers = ['crates/other']\nresolver = '3'\n{exclude}"),
            );
        }
        let lock = (scenario != "missing").then(|| fixture.generate_lock());
        if scenario == "stale" {
            let first = fixture.member(&[]);
            assert!(first.status.success(), "{first:?}");
            let unchanged = fixture.member(&[]);
            assert!(unchanged.status.success(), "{unchanged:?}");
            assert!(String::from_utf8_lossy(&unchanged.stdout).contains("is up to date"));
            eprintln!("unchanged member: successful frozen fetch reused the cache");
            write(
                root,
                "crates/other/Cargo.toml",
                "[package]\nname = 'other'\nversion = '0.2.0'\nedition = '2024'\n",
            );
            let native = fixture.native(&[
                "fetch",
                "--locked",
                "--offline",
                "--manifest-path",
                "crates/demo/Cargo.toml",
            ]);
            assert!(!native.status.success(), "{native:?}");
            let stderr = String::from_utf8_lossy(&native.stderr);
            assert!(
                stderr.contains("lock file") && stderr.contains("--locked"),
                "{stderr}"
            );
        }

        let preview = fixture.member(&["--dry-run"]);
        fixture.assert_locks(lock.as_deref());
        let actual = fixture.member(&[]);
        fixture.assert_locks(lock.as_deref());
        let statuses = (preview.status.code(), actual.status.code());
        if scenario == "valid" || scenario == "stale" {
            let expected = "cargo fetch --locked --offline";
            assert!(preview.status.success(), "{scenario}: {preview:?}");
            let stdout = String::from_utf8_lossy(&preview.stdout);
            assert!(
                stdout.contains("would run in") && stdout.contains(expected),
                "{stdout}"
            );
            assert!(
                String::from_utf8_lossy(&actual.stdout).contains(expected),
                "{actual:?}"
            );
            if scenario == "valid" {
                assert!(actual.status.success(), "{actual:?}");
                let explain = fixture.member(&["--list", "--explain"]);
                assert!(explain.status.success(), "{explain:?}");
                let text = String::from_utf8_lossy(&explain.stdout);
                assert!(text.contains("Cargo workspace query: "), "{text}");
                assert!(text.contains("Cargo workspace root: "), "{text}");
                assert!(
                    text.contains("native lock: ") && text.contains("Cargo.lock"),
                    "{text}"
                );
                assert!(text.contains(expected), "{text}");
                let root_plan = fixture.run("//:cargo", &["--dry-run"]);
                assert!(root_plan.status.success(), "{root_plan:?}");
                assert!(
                    String::from_utf8_lossy(&root_plan.stdout).contains(expected),
                    "{root_plan:?}"
                );
            } else {
                assert!(!actual.status.success(), "{actual:?}");
                let stderr = String::from_utf8_lossy(&actual.stderr);
                assert!(
                    stderr.contains("lock file") && stderr.contains("--locked"),
                    "{stderr}"
                );
            }
        } else {
            let reason = match scenario {
                "missing" => "no Cargo.lock in Cargo workspace root ",
                "excluded" => "Cargo uses this directory as its workspace root",
                "unlisted" => "current package believes it's in a workspace when it's not",
                _ => unreachable!(),
            };
            for output in [preview, actual] {
                assert!(!output.status.success(), "{scenario}: {output:?}");
                let stderr = String::from_utf8_lossy(&output.stderr);
                assert!(stderr.contains(reason), "{scenario}: {stderr}");
                assert!(!String::from_utf8_lossy(&output.stdout).contains("cargo fetch"));
            }
        }
        eprintln!("{scenario}: preview/actual exit {statuses:?}; lock bytes and presence checked");
    }
}

#[test]
#[cfg_attr(
    all(windows, target_env = "gnu"),
    ignore = "run with Windows Cargo and rustc via OSDK_TEST_CARGO"
)]
fn cargo_workspace_member_ignores_a_leftover_local_lock() {
    let cargo = native_test_cargo();
    for remove_root_lock in [true, false] {
        let fixture = CargoWorkspace::new(cargo.clone());
        let root = fixture.temp.path();
        let member_lock = root.join("crates/demo/Cargo.lock");
        fixture.link_rust();
        let lock = fixture.generate_lock();
        std::fs::write(&member_lock, &lock).unwrap();
        let first = fixture.member(&[]);
        assert!(first.status.success(), "{first:?}");
        let unchanged = fixture.member(&[]);
        assert!(unchanged.status.success(), "{unchanged:?}");
        assert!(String::from_utf8_lossy(&unchanged.stdout).contains("is up to date"));

        let root_lock = root.join("Cargo.lock");
        let reason = if remove_root_lock {
            std::fs::remove_file(&root_lock).unwrap();
            let preview = fixture.member(&["--dry-run"]);
            assert!(!preview.status.success(), "{preview:?}");
            "no Cargo.lock in Cargo workspace root"
        } else {
            write(
                root,
                "crates/other/Cargo.toml",
                "[package]\nname = 'other'\nversion = '0.2.0'\nedition = '2024'\n",
            );
            "lock file"
        };
        let actual = fixture.member(&[]);
        assert!(!actual.status.success(), "{actual:?}");
        let stderr = String::from_utf8_lossy(&actual.stderr);
        assert!(
            stderr.contains(reason) && stderr.contains("--locked"),
            "{stderr}"
        );
        if remove_root_lock {
            assert!(!root_lock.exists());
        } else {
            assert_eq!(std::fs::read(&root_lock).unwrap(), lock);
        }
        assert_eq!(std::fs::read(&member_lock).unwrap(), lock);
    }
}

#[test]
#[cfg_attr(
    all(windows, target_env = "gnu"),
    ignore = "run with Windows Cargo and rustc via OSDK_TEST_CARGO"
)]
fn cargo_requires_native_membership_even_with_a_local_lock() {
    let cargo = native_test_cargo();
    let fixture = CargoWorkspace::new(cargo);
    fixture.link_rust();
    let root = fixture.temp.path();
    let workspace = "[workspace]\nmembers = ['crates/other']\nresolver = '3'\n";
    write(
        root,
        "Cargo.toml",
        &format!("{workspace}exclude = ['crates/demo']\n"),
    );
    let root_lock = fixture.generate_lock();
    let native = fixture.native(&[
        "generate-lockfile",
        "--offline",
        "--manifest-path",
        "crates/demo/Cargo.toml",
    ]);
    assert!(native.status.success(), "{native:?}");
    let member_lock = root.join("crates/demo/Cargo.lock");
    let local = std::fs::read(&member_lock).unwrap();
    let excluded = fixture.member(&[]);
    assert!(excluded.status.success(), "{excluded:?}");
    assert!(String::from_utf8_lossy(&excluded.stdout).contains("cargo fetch --locked"));

    write(root, "Cargo.toml", workspace);
    for extra in [&[][..], &["--dry-run"][..]] {
        let unlisted = fixture.member(extra);
        assert!(!unlisted.status.success(), "{unlisted:?}");
        let stderr = String::from_utf8_lossy(&unlisted.stderr);
        assert!(
            stderr.contains("current package believes it's in a workspace"),
            "{stderr}"
        );
    }
    assert_eq!(std::fs::read(root.join("Cargo.lock")).unwrap(), root_lock);
    assert_eq!(std::fs::read(member_lock).unwrap(), local);
}

#[test]
#[cfg_attr(
    all(windows, target_env = "gnu"),
    ignore = "run with Windows Cargo and rustc via OSDK_TEST_CARGO"
)]
fn cargo_workspace_frozen_tracks_the_effective_lock_path() {
    let cargo = native_test_cargo();
    for source in ["provider environment", "nested Cargo config"] {
        let fixture = CargoWorkspace::new(cargo.clone());
        fixture.link_rust();
        let root = fixture.temp.path();
        let lock = fixture.generate_lock();
        let configured = root.join("alternate/Cargo.lock");
        std::fs::create_dir_all(configured.parent().unwrap()).unwrap();
        std::fs::write(&configured, &lock).unwrap();
        if source == "provider environment" {
            let config = root.join("osdk.toml");
            let mut text = std::fs::read_to_string(&config).unwrap();
            text.push_str(
                "[deps.cargo.env]\nCARGO_RESOLVER_LOCKFILE_PATH = '../../alternate/Cargo.lock'\n",
            );
            std::fs::write(config, text).unwrap();
        } else {
            write(
                root,
                ".cargo/config.toml",
                "include = ['rules/lock.toml']\n",
            );
            write(
                root,
                ".cargo/rules/lock.toml",
                "include = ['../resolver.toml']\n",
            );
            write(
                root,
                ".cargo/resolver.toml",
                "[resolver]\nlockfile-path = 'alternate/Cargo.lock'\n",
            );
            let native = fixture.native(&[
                "fetch",
                "--locked",
                "--offline",
                "--manifest-path",
                "crates/demo/Cargo.toml",
            ]);
            assert!(native.status.success(), "{native:?}");
        }

        let first = fixture.member(&[]);
        assert!(first.status.success(), "{source}: {first:?}");
        let unchanged = fixture.member(&[]);
        assert!(unchanged.status.success(), "{source}: {unchanged:?}");
        assert!(String::from_utf8_lossy(&unchanged.stdout).contains("is up to date"));
        let stale = String::from_utf8(lock.clone())
            .unwrap()
            .replace("version = \"0.1.0\"", "version = \"0.9.0\"");
        std::fs::write(&configured, &stale).unwrap();
        let rejected = fixture.member(&[]);
        assert!(!rejected.status.success(), "{source}: {rejected:?}");
        assert!(String::from_utf8_lossy(&rejected.stdout).contains("cargo fetch --locked"));
        assert_eq!(std::fs::read(&configured).unwrap(), stale.as_bytes());
        std::fs::remove_file(&configured).unwrap();
        for extra in [&[][..], &["--dry-run"][..]] {
            let missing = fixture.member(extra);
            assert!(!missing.status.success(), "{source}: {missing:?}");
            let stderr = String::from_utf8_lossy(&missing.stderr);
            assert!(
                stderr.contains("alternate") && stderr.contains("Cargo.lock"),
                "{stderr}"
            );
            assert!(!configured.exists());
        }
        fixture.assert_locks(Some(&lock));

        std::fs::write(&configured, &lock).unwrap();
        std::fs::remove_file(root.join("Cargo.lock")).unwrap();
        let preview = fixture.member(&["--dry-run", "--force"]);
        assert!(preview.status.success(), "{source}: {preview:?}");
        assert!(String::from_utf8_lossy(&preview.stdout).contains("cargo fetch --locked"));
        let actual = fixture.member(&["--force"]);
        assert!(actual.status.success(), "{source}: {actual:?}");
        assert_eq!(std::fs::read(configured).unwrap(), lock);
        fixture.assert_locks(None);
    }
}

#[test]
#[cfg(windows)]
#[cfg_attr(
    target_env = "gnu",
    ignore = "run with Windows Cargo and rustc via OSDK_TEST_CARGO"
)]
fn cargo_workspace_frozen_uses_exact_lockfile_environment_key() {
    let fixture = CargoWorkspace::new(native_test_cargo());
    fixture.link_rust();
    let root = fixture.temp.path();
    let lock = fixture.generate_lock();
    let alternate = root.join("alternate/Cargo.lock");
    std::fs::create_dir(alternate.parent().unwrap()).unwrap();
    std::fs::write(&alternate, &lock).unwrap();
    let config_path = root.join("osdk.toml");
    let config = std::fs::read_to_string(&config_path).unwrap();
    std::fs::write(
        config_path,
        format!(
            "{config}[deps.cargo.env]\ncargo_resolver_lockfile_path = '../../alternate/Cargo.lock'\n"
        ),
    )
    .unwrap();

    let first = fixture.member(&[]);
    assert!(first.status.success(), "{first:?}");
    let unchanged = fixture.member(&[]);
    assert!(unchanged.status.success(), "{unchanged:?}");
    assert!(String::from_utf8_lossy(&unchanged.stdout).contains("is up to date"));

    std::fs::remove_file(root.join("Cargo.lock")).unwrap();
    let missing = fixture.member(&[]);
    assert!(!missing.status.success(), "{missing:?}");
    assert!(
        String::from_utf8_lossy(&missing.stderr).contains("no Cargo.lock in Cargo workspace root")
    );
    fixture.assert_locks(None);
    assert_eq!(std::fs::read(alternate).unwrap(), lock);
}

#[test]
#[cfg_attr(
    all(windows, target_env = "gnu"),
    ignore = "run with Windows Cargo and rustc via OSDK_TEST_CARGO"
)]
fn cargo_workspace_frozen_tracks_lock_under_provider_home() {
    let fixture = CargoWorkspace::new(native_test_cargo());
    fixture.link_rust();
    let root = fixture.temp.path();
    let lock = fixture.generate_lock();
    let home = root.join("provider-home");
    let home_key = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
    let config = root.join("osdk.toml");
    let text = std::fs::read_to_string(&config).unwrap();
    let home_value = toml::Value::String(home.to_str().unwrap().into());
    std::fs::write(
        config,
        format!("{text}[deps.cargo.env]\nCARGO_HOME = ''\n{home_key} = {home_value}\n"),
    )
    .unwrap();
    write(
        root,
        "provider-home/.cargo/config.toml",
        "[resolver]\nlockfile-path = 'alternate/Cargo.lock/'\n",
    );
    let configured_lock = home.join("alternate/Cargo.lock");
    std::fs::create_dir_all(configured_lock.parent().unwrap()).unwrap();
    std::fs::write(&configured_lock, &lock).unwrap();
    let native = || {
        fixture
            .command(&fixture.cargo)
            .current_dir(root.join("crates/demo"))
            .env("CARGO_HOME", "")
            .env(home_key, &home)
            .args(["fetch", "--locked", "--offline"])
            .output()
            .unwrap()
    };
    let native_first = native();
    assert!(native_first.status.success(), "{native_first:?}");

    let preview = fixture.member(&["--dry-run"]);
    assert!(preview.status.success(), "{preview:?}");
    assert!(String::from_utf8_lossy(&preview.stdout).contains("cargo fetch --locked"));

    let first = fixture.member(&[]);
    assert!(first.status.success(), "{first:?}");
    assert!(String::from_utf8_lossy(&first.stdout).contains("cargo fetch --locked"));
    let unchanged = fixture.member(&[]);
    assert!(unchanged.status.success(), "{unchanged:?}");
    assert!(String::from_utf8_lossy(&unchanged.stdout).contains("is up to date"));
    assert_eq!(std::fs::read(&configured_lock).unwrap(), lock);
    std::fs::remove_file(&configured_lock).unwrap();
    let native_missing = native();
    assert!(!native_missing.status.success(), "{native_missing:?}");
    assert!(String::from_utf8_lossy(&native_missing.stderr).contains("alternate"));

    let missing = fixture.member(&[]);
    assert!(!missing.status.success(), "{missing:?}");
    let error = String::from_utf8_lossy(&missing.stderr);
    assert!(
        error.contains("provider-home") && error.contains("alternate"),
        "{error}"
    );
    assert!(!configured_lock.exists());
    fixture.assert_locks(Some(&lock));
}

#[test]
#[cfg(unix)]
fn cargo_workspace_frozen_deduplicates_cargo_home_by_directory() {
    let fixture = CargoWorkspace::new(native_test_cargo());
    fixture.link_rust();
    let root = fixture.temp.path();
    let lock = fixture.generate_lock();
    let shared = root.join("shared/cargo");
    write(
        root,
        "shared/cargo/config.toml",
        "include = [{ path = '../profile.toml', optional = true }]\n",
    );
    // This include would only be found through the CARGO_HOME spelling.
    write(
        root,
        "shared/profile.toml",
        "[resolver]\nlockfile-path = 'alternate/Cargo.lock'\n",
    );
    let alternate = root.join("alternate/Cargo.lock");
    std::fs::create_dir(alternate.parent().unwrap()).unwrap();
    std::fs::write(&alternate, &lock).unwrap();
    std::os::unix::fs::symlink(&shared, root.join(".cargo")).unwrap();
    let config_path = root.join("osdk.toml");
    let config = std::fs::read_to_string(&config_path).unwrap();
    let home = toml::Value::String(shared.to_str().unwrap().into());
    std::fs::write(
        config_path,
        format!("{config}[deps.cargo.env]\nCARGO_HOME = {home}\n"),
    )
    .unwrap();

    let first = fixture.member(&[]);
    assert!(first.status.success(), "{first:?}");
    assert!(String::from_utf8_lossy(&first.stdout).contains("cargo fetch --locked"));
    let unchanged = fixture.member(&[]);
    assert!(unchanged.status.success(), "{unchanged:?}");
    assert!(String::from_utf8_lossy(&unchanged.stdout).contains("is up to date"));

    std::fs::remove_file(root.join("Cargo.lock")).unwrap();
    let native = fixture
        .command(&fixture.cargo)
        .current_dir(root.join("crates/demo"))
        .env("CARGO_HOME", shared)
        .args(["fetch", "--locked", "--offline"])
        .output()
        .unwrap();
    assert!(!native.status.success(), "{native:?}");
    let missing = fixture.member(&[]);
    assert!(!missing.status.success(), "{missing:?}");
    assert!(
        String::from_utf8_lossy(&missing.stderr).contains("no Cargo.lock in Cargo workspace root")
    );
    fixture.assert_locks(None);
    assert_eq!(std::fs::read(alternate).unwrap(), lock);
}

#[test]
#[cfg_attr(
    all(windows, target_env = "gnu"),
    ignore = "run with Windows Cargo and rustc via OSDK_TEST_CARGO"
)]
fn cargo_workspace_frozen_rechecks_nonmember_path_dependencies() {
    let cargo = native_test_cargo();
    let fixture = CargoWorkspace::new(cargo);
    fixture.link_rust();
    let root = fixture.temp.path();
    write(
        root,
        "Cargo.toml",
        "[workspace]\nmembers = ['crates/demo', 'crates/other']\nexclude = ['vendor/helper']\nresolver = '3'\n",
    );
    write(
        root,
        "crates/demo/Cargo.toml",
        "[package]\nname = 'demo'\nversion = '0.1.0'\nedition = '2024'\n[dependencies]\nhelper = { path = '../../vendor/helper' }\n",
    );
    write(root, "vendor/helper/src/lib.rs", "");
    let helper = |version: &str| {
        write(
            root,
            "vendor/helper/Cargo.toml",
            &format!("[package]\nname = 'helper'\nversion = '{version}'\nedition = '2024'\n"),
        );
    };
    helper("0.1.0");
    let lock = fixture.generate_lock();
    let first = fixture.member(&[]);
    assert!(first.status.success(), "{first:?}");
    helper("0.2.0");

    let native = fixture.native(&[
        "fetch",
        "--locked",
        "--offline",
        "--manifest-path",
        "crates/demo/Cargo.toml",
    ]);
    assert!(!native.status.success(), "{native:?}");
    let actual = fixture.member(&[]);
    assert!(!actual.status.success(), "{actual:?}");
    assert!(String::from_utf8_lossy(&actual.stdout).contains("cargo fetch --locked"));
    let stderr = String::from_utf8_lossy(&actual.stderr);
    assert!(
        stderr.contains("lock file") && stderr.contains("--locked"),
        "{stderr}"
    );
    fixture.assert_locks(Some(&lock));
}

#[test]
fn removed_installer_is_rejected_in_root_project_and_inherited_configuration() {
    for config in [
        "[deps.npm]\ninstaller='npm'\n",
        "[deps.projects.'apps/web'.npm]\ninstaller='npm'\n",
        "[deps]\nroots=['apps/*']\n[deps.npm]\n",
    ] {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        write(root, "package.json", "{}");
        write(root, "apps/web/package.json", "{}");
        write(root, "osdk.toml", config);
        let inherited = !config.contains("installer");
        if inherited {
            write(
                root,
                "apps/web/osdk.toml",
                "extends='../../osdk.toml'\n[deps.npm]\ninstaller='npm'\n",
            );
        }
        for cwd in [root.to_path_buf(), root.join("apps/web")] {
            let output = run(root, &cwd, &["deps", "--list", "--all"]);
            assert!(!output.status.success(), "{output:?}");
            let error = String::from_utf8_lossy(&output.stderr);
            assert!(error.contains("unknown field `installer`"), "{error}");
            assert!(!String::from_utf8_lossy(&output.stdout).contains("would run in"));
        }
    }
}
#[test]
fn filters_route_and_deduplicate_root_and_children_from_either_cwd() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    write(root, "package.json", r#"{"packageManager":"npm@11.0.0"}"#);
    write(
        root,
        "apps/api/package.json",
        r#"{"packageManager":"pnpm@10.0.0"}"#,
    );
    write(
        root,
        "apps/web/package.json",
        r#"{"packageManager":"npm@11.0.0"}"#,
    );
    write(root,"osdk.toml","[deps]\nroots=['apps/*','apps/api']\n[deps.npm]\n[deps.pnpm]\n[deps.projects.'apps/web'.npm]\nauto=false\n");
    for cwd in [root.to_path_buf(), root.join("apps/api")] {
        let output = run(
            root,
            &cwd,
            &["deps", "--list", "--all", "--filter", "apps/*", "--explain"],
        );
        assert!(output.status.success(), "{output:?}");
        let text = String::from_utf8_lossy(&output.stdout);
        assert_eq!(text.matches("//apps/api:pnpm").count(), 1, "{text}");
        assert_eq!(text.matches("//apps/web:npm").count(), 1, "{text}");
        assert!(!text.contains("//:npm"), "root must be filtered: {text}");
    }
    let output = run(root, root, &["deps", "--list", "--all", "--filter", "."]);
    assert!(output.status.success(), "{output:?}");
    assert!(String::from_utf8_lossy(&output.stdout).contains("//:npm"));
    write(root, "apps/api/package-lock.json", "{}");
    assert!(
        !run(root, root, &["deps", "--list", "--filter", "apps/web"])
            .status
            .success()
    );
}
#[test]
fn nested_project_commands_and_indexes_require_trust() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    write(root, "apps/api/requirements.txt", "");
    write(
        root,
        "osdk.toml",
        "[deps.projects.'apps/api'.pip-requirements]\nrun=['custom','one argument']\n",
    );
    let output = run(root, root, &["deps", "--dry-run"]);
    assert!(!output.status.success(), "{output:?}");
    assert!(String::from_utf8_lossy(&output.stderr)
        .contains("deps.projects.apps/api.pip-requirements.run"));
}

#[test]
fn workspace_member_selection_expands_to_one_shared_installation() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    write(
        root,
        "js/package.json",
        r#"{"name":"root","private":true,"packageManager":"pnpm@10.0.0"}"#,
    );
    write(
        root,
        "js/pnpm-workspace.yaml",
        "packages: ['packages/*', '!packages/excluded']",
    );
    write(root, "js/packages/a/package.json", r#"{"name":"a"}"#);
    write(root, "js/packages/b/package.json", r#"{"name":"b"}"#);
    write(root, "js/packages/excluded/package.json", "broken");
    write(
        root,
        "osdk.toml",
        "[deps.projects.'js'.pnpm]
",
    );
    let output = run(
        root,
        root,
        &["deps", "--dry-run", "--filter", "js/packages/a"],
    );
    assert!(output.status.success(), "{output:?}");
    let text = String::from_utf8_lossy(&output.stdout);
    assert!(text.contains("coverage expands"), "{text}");
    assert_eq!(text.matches("would run in").count(), 1, "{text}");
    assert!(text.contains("pnpm install"), "{text}");
    let output = run(root, &root.join("js/packages/a"), &["deps", "--dry-run"]);
    assert!(output.status.success(), "{output:?}");
    assert_eq!(
        String::from_utf8_lossy(&output.stdout)
            .matches("would run in")
            .count(),
        1
    );
    write(
        root,
        "osdk.toml",
        "[deps.projects.'js'.pnpm]
[deps.projects.'js/packages/a'.pnpm]
auto=false",
    );
    let output = run(root, root, &["deps", "--dry-run"]);
    assert!(!output.status.success(), "{output:?}");
    assert!(String::from_utf8_lossy(&output.stderr).contains("identical provider options"));
}
#[test]
fn a_member_lockfile_kept_for_a_separate_npm_deployment_does_not_block_the_pnpm_workspace() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    write(
        root,
        "osdk.toml",
        "[tools]
pnpm = \"11\"

[deps.pnpm]
",
    );
    write(
        root,
        "package.json",
        r#"{"name":"dev-flow","private":true}"#,
    );
    write(
        root,
        "pnpm-workspace.yaml",
        "packages:
  - packages/*
",
    );
    write(
        root,
        "pnpm-lock.yaml",
        "lockfileVersion: '9.0'

importers:

  .: {}

  packages/dev-flow: {}

  packages/figma-service: {}
",
    );
    write(
        root,
        "packages/dev-flow/package.json",
        r#"{"name":"dev-flow-app"}"#,
    );
    write(
        root,
        "packages/figma-service/package.json",
        r#"{"name":"figma-service"}"#,
    );
    let npm_lock = r#"{"name":"figma-service","lockfileVersion":3,"packages":{}}"#;
    write(root, "packages/figma-service/package-lock.json", npm_lock);

    for cwd in [root.to_path_buf(), root.join("packages/figma-service")] {
        let output = run(root, &cwd, &["deps", "--dry-run"]);
        assert!(output.status.success(), "{output:?}");
        let text = String::from_utf8_lossy(&output.stdout);
        assert_eq!(text.matches("would run in").count(), 1, "{text}");
        assert!(
            text.contains("pnpm install --frozen-lockfile --ignore-scripts"),
            "{text}"
        );
        let planned = text
            .lines()
            .find(|line| line.starts_with("would run in"))
            .unwrap();
        assert!(
            !planned.contains("figma-service"),
            "planned at the root: {text}"
        );
    }

    let output = run(root, root, &["deps", "--list", "--explain"]);
    assert!(output.status.success(), "{output:?}");
    let text = String::from_utf8_lossy(&output.stdout);
    assert!(
        text.contains("note: ")
            && text.contains("package-lock.json belongs to `npm` and is ignored"),
        "{text}"
    );
    assert_eq!(
        std::fs::read_to_string(root.join("packages/figma-service/package-lock.json")).unwrap(),
        npm_lock
    );

    // Enabling npm for a separate project does not make the members ambiguous:
    // they stay with the shared pnpm installation.
    write(
        root,
        "osdk.toml",
        "[tools]
pnpm = \"11\"

[deps]
roots = [\"tools/deploy\"]

[deps.pnpm]

[deps.npm]
",
    );
    write(root, "tools/deploy/package.json", r#"{"name":"deploy"}"#);
    write(root, "tools/deploy/package-lock.json", npm_lock);
    let output = run(root, root, &["deps", "--dry-run"]);
    assert!(output.status.success(), "{output:?}");
    let text = String::from_utf8_lossy(&output.stdout);
    let planned: Vec<_> = text
        .lines()
        .filter(|line| line.starts_with("would run in"))
        .collect();
    assert_eq!(planned.len(), 2, "{text}");
    assert!(
        planned
            .iter()
            .any(|line| line.contains("pnpm install --frozen-lockfile")
                && !line.contains("packages")),
        "{text}"
    );
    assert!(
        planned
            .iter()
            .any(|line| line.contains("deploy") && line.contains("npm ci")),
        "{text}"
    );
}
#[test]
fn npm_shrinkwrap_takes_precedence_in_the_owner_and_its_members() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    write(root, "osdk.toml", "[deps]\nroots=['apps/*']\n[deps.npm]\n");
    write(root, "package.json", r#"{"workspaces":["apps/*"]}"#);
    write(root, "apps/local/package.json", r#"{"name":"local"}"#);
    write(root, "apps/shared/package.json", r#"{"name":"shared"}"#);
    for dir in [root.to_path_buf(), root.join("apps/local")] {
        write(&dir, "package-lock.json", r#"{"lockfileVersion":2}"#);
        write(&dir, "npm-shrinkwrap.json", r#"{"lockfileVersion":3}"#);
    }
    for (project, expected) in [
        ("//:npm", "/npm-shrinkwrap.json"),
        ("//apps/shared:npm", "/npm-shrinkwrap.json"),
        ("//apps/local:npm", "/apps/local/npm-shrinkwrap.json"),
    ] {
        let output = run(
            root,
            root,
            &["deps", project, "--frozen", "--dry-run", "--explain"],
        );
        assert!(output.status.success(), "{output:?}");
        let text = String::from_utf8_lossy(&output.stdout).replace('\\', "/");
        let root = dunce::canonicalize(root)
            .unwrap()
            .to_string_lossy()
            .replace('\\', "/");
        assert!(
            text.lines().any(|line| line.contains("native lock:")
                && line.ends_with(&format!("{root}{expected}"))),
            "{text}"
        );
    }

    // A relative record must not let the old package-lock hide a new shrinkwrap.
    write(
        root,
        "apps/shared/osdk.lock",
        &format!(
            "schema = 4\n[deps.npm]\ninstaller='npm'\nmanifest='package.json'\n\
             manifest_sha256='{}'\nrun='npm ci'\n[deps.npm.native_lock]\n\
             kind='package-lock'\npath='../../package-lock.json'\nsha256='{}'\n",
            sha256_file(&root.join("apps/shared/package.json")),
            sha256_file(&root.join("package-lock.json")),
        ),
    );
    write(
        root,
        "node_modules/.package-lock.json",
        r#"{"lockfileVersion":3,"packages":{}}"#,
    );
    let output = run(root, root, &["deps", "//apps/shared:npm", "--verify"]);
    assert!(!output.status.success(), "{output:?}");
    let text = String::from_utf8_lossy(&output.stdout);
    assert!(
        text.lines()
            .any(|line| line.contains("L1") && line.contains("npm-shrinkwrap.json")),
        "{text}"
    );

    for dir in [root.to_path_buf(), root.join("apps/local")] {
        write(&dir, "npm-shrinkwrap.json", "");
    }
    for project in ["//:npm", "//apps/shared:npm", "//apps/local:npm"] {
        let args = ["deps", project, "--frozen", "--dry-run", "--explain"];
        let output = run(root, root, &args);
        assert!(output.status.success(), "{output:?}");
        let text = String::from_utf8_lossy(&output.stdout);
        assert!(
            text.lines()
                .any(|line| line.contains("native lock:") && line.ends_with("package-lock.json")),
            "{text}"
        );
    }
    for dir in [root.to_path_buf(), root.join("apps/local")] {
        write(&dir, "package-lock.json", "");
    }
    for project in ["//:npm", "//apps/shared:npm", "//apps/local:npm"] {
        let output = run(root, root, &["deps", project, "--frozen", "--dry-run"]);
        assert!(!output.status.success(), "{output:?}");
    }

    // Same kind, different owner. The old relative record still resolves
    // to a matching digest, but npm would now use the new member lock.
    write(root, "package-lock.json", r#"{"lockfileVersion":2}"#);
    write(root, "package.json", "{}");
    let output = run(root, root, &["deps", "//apps/shared:npm", "--verify"]);
    let text = String::from_utf8_lossy(&output.stdout);
    assert!(text.contains("L1 package-lock.json is missing"), "{text}");
    write(
        root,
        "apps/shared/package-lock.json",
        r#"{"lockfileVersion":3}"#,
    );
    let output = run(root, root, &["deps", "//apps/shared:npm", "--verify"]);
    let text = String::from_utf8_lossy(&output.stdout);
    assert!(text.contains("L1 package-lock.json has changed"), "{text}");
}

#[test]
fn npm_independent_members_are_isolated_from_shared_installs() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    write(root, "osdk.toml", "[deps]\nroots=['apps/*']\n[deps.npm]\n");
    write(root, "package.json", r#"{"workspaces":["apps/*"]}"#);
    write(root, "apps/a/package.json", r#"{"name":"a"}"#);
    write(root, "apps/a/package-lock.json", "{}");
    write(root, "apps/b/package.json", r#"{"name":"b"}"#);
    write(root, "apps/c/package.json", r#"{"name":"c"}"#);
    write(root, "apps/c/npm-shrinkwrap.json", "{}");
    let preview = |targets: &[&str]| {
        let mut args = vec!["deps", "--frozen", "--dry-run", "--no-install-tools"];
        args.extend(targets);
        run(root, root, &args)
    };
    let a = "//apps/a:npm";
    let b = "//apps/b:npm";
    let both = preview(&[a, "//apps/c:npm"]);
    assert!(both.status.success(), "{both:?}");
    let text = String::from_utf8_lossy(&both.stdout);
    assert_eq!(text.matches("--workspaces=false").count(), 2, "{text}");
    assert!(!text.contains("--workspace="), "{text}");
    write(root, "package-lock.json", "{}");
    for overlapping in ["//:npm", b] {
        for targets in [[a, overlapping], [overlapping, a]] {
            let output = preview(&targets);
            assert!(!output.status.success(), "{output:?}");
            assert!(
                String::from_utf8_lossy(&output.stderr).contains("independent npm"),
                "{output:?}"
            );
        }
        let single = preview(&[overlapping]);
        assert!(single.status.success(), "{single:?}");
    }
    write(root, "apps/a/node_modules/.package-lock.json", "{}");
    for target in ["//:npm", b] {
        let output = preview(&[target]);
        assert!(!output.status.success(), "{output:?}");
        assert!(
            String::from_utf8_lossy(&output.stderr).contains("node_modules"),
            "{output:?}"
        );
    }
    assert!(run(root, root, &["deps", "--list", "--all"])
        .status
        .success());
    assert!(preview(&[a]).status.success());
    assert!(!root.join("apps/a/osdk.lock").exists());
    assert!(!root.join("state/cache/deps-install-locks").exists());
    // The local config is also the ceiling, so parent detection cannot
    // be used to decide whether npm needs an explicit local scope.
    write(root, "apps/a/osdk.toml", "[deps.npm]\n");
    let local = run(
        root,
        &root.join("apps/a"),
        &["deps", "--dry-run", "--frozen"],
    );
    assert!(local.status.success(), "{local:?}");
    assert!(
        String::from_utf8_lossy(&local.stdout).contains("--workspaces=false"),
        "{local:?}"
    );
}

#[test]
fn npm_nested_groups_keep_the_inner_installation_scope() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    write(
        root,
        "osdk.toml",
        "[deps]\nroots=['apps/*','apps/x/libs/*']\n[deps.npm]\n",
    );
    write(root, "package.json", r#"{"workspaces":["apps/*"]}"#);
    write(root, "package-lock.json", "{}");
    write(
        root,
        "apps/x/package.json",
        r#"{"name":"x","workspaces":["libs/*"]}"#,
    );
    write(root, "apps/x/package-lock.json", "{}");
    write(root, "apps/x/libs/u/package.json", r#"{"name":"u"}"#);
    write(root, "apps/x/libs/v/package.json", r#"{"name":"v"}"#);
    for (extra, include_root) in [("//apps/x:npm", true), ("//apps/x/libs/v:npm", false)] {
        let output = run(
            root,
            root,
            &[
                "deps",
                "//apps/x/libs/u:npm",
                extra,
                "--frozen",
                "--dry-run",
            ],
        );
        if include_root {
            assert!(!output.status.success(), "{output:?}");
            assert!(
                String::from_utf8_lossy(&output.stderr).contains("nested workspace"),
                "{output:?}"
            );
        } else {
            assert!(output.status.success(), "{output:?}");
            let text = String::from_utf8_lossy(&output.stdout).replace('\\', "/");
            assert!(text.contains("--workspace=../../libs/u"), "{text}");
            assert!(text.contains("--workspace=../../libs/v"), "{text}");
        }
    }
}

#[test]
fn npm_workspace_member_frozen_preview_uses_the_native_root_lock() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    write(
        root,
        "package.json",
        r#"{"name":"root","private":true,"workspaces":["workspaces/*"]}"#,
    );
    write(
        root,
        "package-lock.json",
        r#"{"name":"root","lockfileVersion":3,"packages":{}}"#,
    );
    write(
        root,
        "workspaces/config/package.json",
        r#"{"name":"config"}"#,
    );
    write(
        root,
        "osdk.toml",
        "[deps]\nroots = ['workspaces/config']\n[deps.npm]\n",
    );
    let member = root.join("workspaces/config");
    write(root, ".npmrc", "workspace=another\n");
    let output = run_with_env(
        root,
        &member,
        &[
            "deps",
            "//workspaces/config:npm",
            "--frozen",
            "--no-install-tools",
            "--dry-run",
            "--explain",
        ],
        &[
            ("NPM_CONFIG_WORKSPACE", "another"),
            ("npm_config_workspaces", "false"),
        ],
    );
    assert!(output.status.success(), "{output:?}");
    let text = String::from_utf8_lossy(&output.stdout);
    assert!(
        text.contains("npm ci --ignore-scripts"),
        "the root lock must select a frozen npm ci: {text}"
    );
    let command = text
        .lines()
        .find(|line| line.starts_with("would run in"))
        .unwrap();
    assert!(command.contains("--workspace=."), "{command}");
    assert!(command.contains("--workspaces=true"), "{command}");
    assert!(
        command.contains("--include-workspace-root=false"),
        "{command}"
    );
    assert!(!command.contains("another"), "{command}");
    for filter in [
        "workspace=another",
        "workspace[]=another",
        "workspaces=false",
        "workspaces=true",
    ] {
        write(root, ".npmrc", filter);
        let output = run(
            root,
            root,
            &[
                "deps",
                "//:npm",
                "//workspaces/config:npm",
                "--frozen",
                "--dry-run",
            ],
        );
        assert!(!output.status.success(), "{output:?}");
        assert!(
            String::from_utf8_lossy(&output.stderr).contains("workspace filter"),
            "{output:?}"
        );
    }
    write(root, ".npmrc", "");
    write(root, "global.npmrc", "workspace=another\n");
    let global = run_with_env(
        root,
        root,
        &["deps", "//:npm", "--dry-run"],
        &[("NPM_CONFIG_GLOBALCONFIG", "global.npmrc")],
    );
    assert!(!global.status.success(), "{global:?}");
    assert!(
        String::from_utf8_lossy(&global.stderr).contains("workspace filter"),
        "{global:?}"
    );
    let output = run_with_env(
        root,
        root,
        &["deps", "//:npm", "--dry-run"],
        &[("NPM_CONFIG_WORKSPACE", "another")],
    );
    assert!(!output.status.success(), "{output:?}");
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("workspace filter"),
        "{output:?}"
    );
    for projects in [
        ["//:npm", "//workspaces/config:npm"],
        ["//workspaces/config:npm", "//:npm"],
    ] {
        let output = run(
            root,
            root,
            &["deps", projects[0], projects[1], "--frozen", "--dry-run"],
        );
        assert!(output.status.success(), "{output:?}");
        let text = String::from_utf8_lossy(&output.stdout);
        assert_eq!(text.matches("npm ci").count(), 1, "{text}");
        assert!(!text.contains("--workspace="), "{text}");
    }
    // The member keeps its own cwd and scope even though the root lock governs.
    // Compare separators independent of the host: the plan prints a native path.
    assert!(
        text.lines()
            .find(|line| line.starts_with("would run in"))
            .map(|line| line.replace('\\', "/"))
            .is_some_and(|line| line.contains("workspaces/config")),
        "{text}"
    );
    assert!(
        text.contains("npm workspace root:")
            && text.contains("package-lock.json")
            && text.contains("native lock:"),
        "{text}"
    );
}

#[test]
fn npm_workspace_group_resolves_a_relative_userconfig_from_each_member() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    write(
        root,
        "package.json",
        r#"{"name":"root","private":true,"workspaces":["apps/*","packages/*"]}"#,
    );
    write(
        root,
        "package-lock.json",
        r#"{"name":"root","lockfileVersion":3,"packages":{}}"#,
    );
    write(root, "apps/one/package.json", r#"{"name":"one"}"#);
    write(root, "packages/two/package.json", r#"{"name":"two"}"#);
    write(root, "apps/policy.npmrc", "omit=dev\n");
    write(root, "packages/policy.npmrc", "");
    let selections = [
        ["//apps/one:npm", "//packages/two:npm"],
        ["//packages/two:npm", "//apps/one:npm"],
    ];
    // One relative value, two files: `../policy.npmrc` reaches a different file
    // from each member's directory, and a root command can only read one of
    // them. Either selection order must refuse before anything is installed.
    write(
        root,
        "osdk.toml",
        r#"[deps.projects.'apps/one'.npm]
env = {npm_config_userconfig = "../policy.npmrc"}
[deps.projects.'packages/two'.npm]
env = {npm_config_userconfig = "../policy.npmrc"}
"#,
    );
    for selection in selections {
        let output = run(
            root,
            root,
            &[
                "deps",
                selection[0],
                selection[1],
                "--dry-run",
                "--no-install-tools",
            ],
        );
        assert!(!output.status.success(), "{output:?}");
        let stderr = String::from_utf8_lossy(&output.stderr).replace('\\', "/");
        assert!(stderr.contains("npm config location"), "{stderr}");
        assert!(stderr.contains("apps/policy.npmrc"), "{stderr}");
        assert!(stderr.contains("packages/policy.npmrc"), "{stderr}");
    }
    // Different values that reach the same file describe one configuration.
    // The group then runs it from the ownership root with both workspaces.
    write(
        root,
        "osdk.toml",
        r#"[deps.projects.'apps/one'.npm]
env = {npm_config_userconfig = "../policy.npmrc"}
[deps.projects.'packages/two'.npm]
env = {NPM_CONFIG_USERCONFIG = "../../apps/./policy.npmrc"}
"#,
    );
    for selection in selections {
        let output = run(
            root,
            root,
            &[
                "deps",
                selection[0],
                selection[1],
                "--dry-run",
                "--no-install-tools",
            ],
        );
        assert!(output.status.success(), "{output:?}");
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert_eq!(stdout.matches("would run in").count(), 1, "{stdout}");
        assert!(stdout.contains("--workspace=apps/one"), "{stdout}");
        assert!(stdout.contains("--workspace=packages/two"), "{stdout}");
        assert!(!stdout.contains("--workspace=."), "{stdout}");
    }
    // A mixed-case declaration names the real home variable only on Windows.
    // Resolve it before grouping, even when both members use the same spelling.
    for key in ["UserProfile", "Home"] {
        let mut config = String::new();
        for member in ["apps/one", "packages/two"] {
            config.push_str(&format!(
                "[deps.projects.'{member}'.npm]\nenv = {{ {key} = '../home' }}\n"
            ));
        }
        write(root, "osdk.toml", &config);
        for [one, two] in selections {
            let output = run(
                root,
                root,
                &["deps", one, two, "--dry-run", "--no-install-tools"],
            );
            if cfg!(windows) {
                let stderr = String::from_utf8_lossy(&output.stderr).replace('\\', "/");
                assert!(!output.status.success(), "{output:?}");
                assert!(stderr.contains("npm config location"), "{stderr}");
                assert!(
                    stderr.contains("apps/home") && stderr.contains("packages/home"),
                    "{stderr}"
                );
            } else {
                assert!(output.status.success(), "{output:?}");
                assert_eq!(
                    String::from_utf8_lossy(&output.stdout)
                        .matches("would run in")
                        .count(),
                    1
                );
            }
        }
    }
    // An inherited relative value is as relative for npm as a declared one.
    // With nothing declared, each member still reads the file its own
    // directory reaches, so the group must refuse the same way.
    write(
        root,
        "osdk.toml",
        r#"[deps.projects.'apps/one'.npm]
timeout = "2m"
[deps.projects.'packages/two'.npm]
timeout = "2m"
"#,
    );
    // The home directory also locates the default user config.
    write(root, "apps/home/.npmrc", "");
    write(root, "packages/home/.npmrc", "omit=dev\n");
    for (key, value, target) in [
        ("npm_config_userconfig", "../policy.npmrc", "policy.npmrc"),
        ("NPM_CONFIG_USERCONFIG", "../policy.npmrc", "policy.npmrc"),
        ("HOME", "../home", "home"),
        ("USERPROFILE", "../home", "home"),
    ] {
        for selection in selections {
            let output = run_with_env(
                root,
                root,
                &[
                    "deps",
                    selection[0],
                    selection[1],
                    "--dry-run",
                    "--no-install-tools",
                ],
                &[(key, value)],
            );
            assert!(!output.status.success(), "{output:?}");
            let stderr = String::from_utf8_lossy(&output.stderr).replace('\\', "/");
            assert!(stderr.contains("npm config location"), "{stderr}");
            assert!(stderr.contains(&format!("apps/{target}")), "{stderr}");
            assert!(stderr.contains(&format!("packages/{target}")), "{stderr}");
        }
    }
}

#[test]
fn npm_workspace_member_without_a_root_lock_fails_frozen_and_names_the_root() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    write(
        root,
        "package.json",
        r#"{"name":"root","private":true,"workspaces":["workspaces/*"]}"#,
    );
    write(
        root,
        "workspaces/config/package.json",
        r#"{"name":"config"}"#,
    );
    write(
        root,
        "osdk.toml",
        "[deps]\nroots = ['workspaces/config']\n[deps.npm]\n",
    );
    let member = root.join("workspaces/config");
    let output = run(
        root,
        &member,
        &[
            "deps",
            "//workspaces/config:npm",
            "--frozen",
            "--no-install-tools",
            "--dry-run",
        ],
    );
    assert!(!output.status.success(), "{output:?}");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.replace('\\', "/").contains("workspaces/config"),
        "{stderr}"
    );
    assert!(
        stderr.contains("npm workspace root"),
        "the error must name the searched workspace root: {stderr}"
    );
    assert!(!stderr.contains("would run in"), "{stderr}");
}

#[test]
fn npm_undeclared_child_does_not_borrow_an_ancestor_lock() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    write(
        root,
        "package.json",
        r#"{"name":"root","private":true,"workspaces":["workspaces/*"]}"#,
    );
    write(
        root,
        "package-lock.json",
        r#"{"name":"root","lockfileVersion":3,"packages":{}}"#,
    );
    write(root, "tools/deploy/package.json", r#"{"name":"deploy"}"#);
    write(
        root,
        "osdk.toml",
        "[deps]\nroots = ['tools/deploy']\n[deps.npm]\n",
    );
    let output = run(
        root,
        &root.join("tools/deploy"),
        &[
            "deps",
            "//tools/deploy:npm",
            "--frozen",
            "--no-install-tools",
            "--dry-run",
        ],
    );
    assert!(!output.status.success(), "{output:?}");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        !stderr.contains("npm workspace root"),
        "an undeclared child must not claim the ancestor lock: {stderr}"
    );
}

#[test]
fn npm_workspace_member_verifies_against_the_root_receipt() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    write(
        root,
        "package.json",
        r#"{"name":"root","private":true,"workspaces":["workspaces/*"]}"#,
    );
    write(
        root,
        "package-lock.json",
        r#"{"name":"root","lockfileVersion":3,"packages":{}}"#,
    );
    write(
        root,
        "workspaces/config/package.json",
        r#"{"name":"config"}"#,
    );
    write(
        root,
        "osdk.toml",
        "[deps]\nroots = ['workspaces/config']\n[deps.npm]\n",
    );
    // The member's install is hoisted to the root, so the receipt and the
    // package it records live beside the root lock, not the member manifest.
    write(
        root,
        "node_modules/.package-lock.json",
        r#"{"lockfileVersion":3,"packages":{"":{},"node_modules/foo":{"version":"1.0.0"}}}"#,
    );
    write(
        root,
        "node_modules/foo/package.json",
        r#"{"name":"foo","version":"1.0.0"}"#,
    );
    // A real install records the root lock, which is outside the member's own
    // directory, as an absolute path. `--verify` must resolve it in place rather
    // than joining it onto the member and reporting the present lock as missing.
    let root_lock = root.join("package-lock.json");
    let member_manifest = root.join("workspaces/config/package.json");
    let osdk_lock = format!(
        "schema = 4\n\n[deps.npm]\ninstaller = \"npm\"\nmanifest = \"package.json\"\n\
         manifest_sha256 = \"{}\"\nrun = \"npm ci --ignore-scripts\"\n\n\
         [deps.npm.native_lock]\nkind = \"package-lock\"\npath = \"{}\"\nsha256 = \"{}\"\n",
        sha256_file(&member_manifest),
        root_lock.to_string_lossy().replace('\\', "/"),
        sha256_file(&root_lock),
    );
    write(root, "workspaces/config/osdk.lock", &osdk_lock);
    let output = run(
        root,
        &root.join("workspaces/config"),
        &[
            "deps",
            "//workspaces/config:npm",
            "--verify",
            "--no-install-tools",
        ],
    );
    assert!(output.status.success(), "{output:?}");
    let text = String::from_utf8_lossy(&output.stdout);
    assert!(text.contains("1 entries verified"), "{text}");
    assert!(
        text.contains("L1") && text.contains("matches osdk.lock"),
        "{text}"
    );
    assert!(!text.contains("is missing"), "{text}");
    assert!(!text.contains("ReceiptMissing"), "{text}");
}

/// A member's recorded root lock follows the checkout: a relative record moves
/// with the project, and a legacy absolute record is re-anchored to the current
/// ownership root instead of the checkout it was installed in.
///
/// Both separator spellings are exercised on every platform: a lock written on
/// one side can be read on the other, and a `\` must not be treated as an
/// ordinary character on Unix.
#[test]
fn npm_workspace_member_verify_follows_a_moved_project() {
    let temp = tempfile::tempdir().unwrap();
    let repo = temp.path().join("repo");
    write(
        &repo,
        "package.json",
        r#"{"name":"root","private":true,"workspaces":["workspaces/*"]}"#,
    );
    write(
        &repo,
        "package-lock.json",
        r#"{"name":"root","lockfileVersion":3,"packages":{}}"#,
    );
    write(
        &repo,
        "workspaces/config/package.json",
        r#"{"name":"config"}"#,
    );
    write(
        &repo,
        "osdk.toml",
        "[deps]\nroots = ['workspaces/config']\n[deps.npm]\n",
    );
    write(
        &repo,
        "node_modules/.package-lock.json",
        r#"{"lockfileVersion":3,"packages":{"":{},"node_modules/foo":{"version":"1.0.0"}}}"#,
    );
    write(
        &repo,
        "node_modules/foo/package.json",
        r#"{"name":"foo","version":"1.0.0"}"#,
    );
    let root_lock = repo.join("package-lock.json");
    let member_manifest = repo.join("workspaces/config/package.json");
    let lock_sha = sha256_file(&root_lock);
    let forward_absolute = root_lock.to_string_lossy().replace('\\', "/");
    let back_absolute = forward_absolute.replace('/', "\\");

    let spellings = [
        ("relative-forward", "../../package-lock.json".to_string()),
        ("relative-backslash", r"..\..\package-lock.json".to_string()),
        ("absolute-forward", forward_absolute),
        ("absolute-backslash", back_absolute),
    ];
    for (index, (label, recorded)) in spellings.into_iter().enumerate() {
        // `recorded` is the spelling the lock actually holds; a backslash must
        // be escaped only for the TOML literal that carries it.
        let osdk_lock = format!(
            "schema = 4\n\n[deps.npm]\ninstaller = \"npm\"\nmanifest = \"package.json\"\n\
             manifest_sha256 = \"{}\"\nrun = \"npm ci --ignore-scripts\"\n\n\
             [deps.npm.native_lock]\nkind = \"package-lock\"\npath = \"{}\"\nsha256 = \"{}\"\n",
            sha256_file(&member_manifest),
            recorded.replace('\\', "\\\\"),
            lock_sha,
        );
        write(&repo, "workspaces/config/osdk.lock", &osdk_lock);

        // The old checkout disappears. A relative record still names the root
        // lock in the moved tree; a legacy absolute record names the vanished
        // checkout and must be re-anchored to the one this verify resolves.
        let moved = temp.path().join(format!("moved-{index}"));
        std::fs::rename(&repo, &moved).unwrap();
        assert!(!repo.exists(), "the old checkout must be gone");

        let output = run(
            &moved,
            &moved.join("workspaces/config"),
            &[
                "deps",
                "//workspaces/config:npm",
                "--verify",
                "--no-install-tools",
            ],
        );
        assert!(output.status.success(), "{label}: {output:?}");
        let text = String::from_utf8_lossy(&output.stdout);
        assert!(text.contains("matches osdk.lock"), "{label}: {text}");

        // A changed root lock in the new checkout must fail: the point is to
        // verify the current tree, not to accept anything that exists.
        let moved_lock = moved.join("package-lock.json");
        std::fs::write(&moved_lock, "{\"lockfileVersion\":2,\"packages\":{}}\n").unwrap();
        let output = run(
            &moved,
            &moved.join("workspaces/config"),
            &[
                "deps",
                "//workspaces/config:npm",
                "--verify",
                "--no-install-tools",
            ],
        );
        assert!(!output.status.success(), "{label}: {output:?}");
        let text = String::from_utf8_lossy(&output.stdout);
        assert!(
            text.contains("has changed since it was installed"),
            "{label}: {text}"
        );

        // Restore and move back for the next separator spelling.
        std::fs::write(
            &moved_lock,
            r#"{"name":"root","lockfileVersion":3,"packages":{}}"#,
        )
        .unwrap();
        std::fs::rename(&moved, &repo).unwrap();
    }
}

/// A moved checkout has no scope cache keyed by the new absolute root, so
/// `--verify` must fall back to the member's own declared dependencies. The
/// receipt describes whichever member installed last, not every member.
#[test]
fn npm_workspace_member_verify_after_a_move_checks_the_members_own_dependencies() {
    let temp = tempfile::tempdir().unwrap();
    let repo = temp.path().join("repo");
    write(
        &repo,
        "package.json",
        r#"{"name":"root","private":true,"workspaces":["workspaces/*"]}"#,
    );
    write(
        &repo,
        "package-lock.json",
        r#"{"name":"root","lockfileVersion":3,"packages":{"":{},"node_modules/is-odd":{"version":"3.0.1"},"node_modules/left-pad":{"version":"1.3.0"}}}"#,
    );
    write(
        &repo,
        "workspaces/one/package.json",
        r#"{"name":"one","dependencies":{"is-odd":"3.0.1"}}"#,
    );
    write(
        &repo,
        "workspaces/two/package.json",
        r#"{"name":"two","dependencies":{"left-pad":"1.3.0"}}"#,
    );
    write(
        &repo,
        "osdk.toml",
        "[deps]\nroots = ['workspaces/one', 'workspaces/two']\n[deps.npm]\n",
    );
    // The shared tree was last installed for `two`; `one`'s dependency was
    // replaced by that install and the receipt no longer lists it.
    write(
        &repo,
        "node_modules/.package-lock.json",
        r#"{"lockfileVersion":3,"packages":{"":{},"node_modules/left-pad":{"version":"1.3.0"}}}"#,
    );
    write(
        &repo,
        "node_modules/left-pad/package.json",
        r#"{"name":"left-pad","version":"1.3.0"}"#,
    );

    let moved = temp.path().join("moved");
    std::fs::rename(&repo, &moved).unwrap();
    assert!(!repo.exists(), "the old checkout must be gone");

    let output = run(
        &moved,
        &moved.join("workspaces/one"),
        &[
            "deps",
            "//workspaces/one:npm",
            "--verify",
            "--no-install-tools",
        ],
    );
    assert!(
        !output.status.success(),
        "the removed member must fail verification: {output:?}"
    );
    let text = String::from_utf8_lossy(&output.stdout);
    assert!(
        text.contains("node_modules/is-odd is missing"),
        "verify must name the missing dependency: {text}"
    );

    let output = run(
        &moved,
        &moved.join("workspaces/two"),
        &[
            "deps",
            "//workspaces/two:npm",
            "--verify",
            "--no-install-tools",
        ],
    );
    assert!(
        output.status.success(),
        "the member the receipt describes must pass: {output:?}"
    );
}

/// Two members depending on the same name at different versions are distinct
/// install locations in the workspace lock. After a sibling install replaced the
/// tree and the checkout moved, the nested member must fail on its own missing
/// copy instead of passing because a same-named directory exists at the root.
#[test]
fn npm_workspace_member_verify_distinguishes_same_named_dependencies_after_a_move() {
    let temp = tempfile::tempdir().unwrap();
    let repo = temp.path().join("repo");
    write(
        &repo,
        "package.json",
        r#"{"name":"root","private":true,"workspaces":["packages/*"]}"#,
    );
    write(
        &repo,
        "package-lock.json",
        r#"{"name":"root","lockfileVersion":3,"packages":{"":{},"node_modules/shared":{"version":"1.0.0"},"packages/z-one/node_modules/shared":{"version":"2.0.0"}}}"#,
    );
    write(
        &repo,
        "packages/a-two/package.json",
        r#"{"name":"a-two","dependencies":{"shared":"1.0.0"}}"#,
    );
    write(
        &repo,
        "packages/z-one/package.json",
        r#"{"name":"z-one","dependencies":{"shared":"2.0.0"}}"#,
    );
    write(
        &repo,
        "osdk.toml",
        "[deps]\nroots = ['packages/a-two', 'packages/z-one']\n[deps.npm]\n",
    );
    // `a-two` installed last: the shared tree keeps its hoisted `shared@1.0.0`
    // and no longer holds `z-one`'s nested `shared@2.0.0`.
    write(
        &repo,
        "node_modules/.package-lock.json",
        r#"{"lockfileVersion":3,"packages":{"":{},"node_modules/shared":{"version":"1.0.0"}}}"#,
    );
    write(
        &repo,
        "node_modules/shared/package.json",
        r#"{"name":"shared","version":"1.0.0"}"#,
    );

    let moved = temp.path().join("moved");
    std::fs::rename(&repo, &moved).unwrap();
    assert!(!repo.exists(), "the old checkout must be gone");

    let output = run(
        &moved,
        &moved.join("packages/z-one"),
        &[
            "deps",
            "//packages/z-one:npm",
            "--verify",
            "--no-install-tools",
        ],
    );
    assert!(
        !output.status.success(),
        "z-one's nested copy was replaced by the sibling's version: {output:?}"
    );
    let text = String::from_utf8_lossy(&output.stdout);
    assert!(
        text.contains("packages/z-one/node_modules/shared is missing"),
        "verify must name z-one's own install location: {text}"
    );

    let output = run(
        &moved,
        &moved.join("packages/a-two"),
        &[
            "deps",
            "//packages/a-two:npm",
            "--verify",
            "--no-install-tools",
        ],
    );
    assert!(
        output.status.success(),
        "the member whose version is installed must pass: {output:?}"
    );
}

/// A workspace dependency is a link to a member. Repointed at another member
/// that still exists, the link is a directory and the locked target exists, so
/// `--verify` has to read where the link resolves to tell it apart.
#[test]
fn npm_workspace_member_verify_rejects_a_link_repointed_at_another_member() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    write(
        root,
        "package.json",
        r#"{"name":"root","private":true,"workspaces":["packages/*"]}"#,
    );
    let link_entry = r#"{"resolved":"packages/right","link":true}"#;
    write(
        root,
        "package-lock.json",
        &format!(
            r#"{{"name":"root","lockfileVersion":3,"packages":{{"":{{}},"node_modules/shared":{link_entry},"packages/right":{{"name":"right","version":"1.0.0"}},"packages/wrong":{{"name":"wrong","version":"1.0.0"}}}}}}"#
        ),
    );
    write(
        root,
        "packages/consumer/package.json",
        r#"{"name":"consumer","dependencies":{"shared":"1.0.0"}}"#,
    );
    write(
        root,
        "packages/right/package.json",
        r#"{"name":"right","version":"1.0.0"}"#,
    );
    write(
        root,
        "packages/wrong/package.json",
        r#"{"name":"wrong","version":"1.0.0"}"#,
    );
    write(
        root,
        "osdk.toml",
        "[deps]\nroots = ['packages/consumer']\n[deps.npm]\n",
    );
    // The last install recorded the same target as the lock.
    write(
        root,
        "node_modules/.package-lock.json",
        &format!(
            r#"{{"lockfileVersion":3,"packages":{{"":{{}},"node_modules/shared":{link_entry}}}}}"#
        ),
    );
    let link = root.join("node_modules/shared");
    let right = root.join("packages/right");
    let wrong = root.join("packages/wrong");
    osdk_core::store::dirlink::create(&right, &link).unwrap();
    let verify = || {
        run(
            root,
            &root.join("packages/consumer"),
            &[
                "deps",
                "//packages/consumer:npm",
                "--verify",
                "--no-install-tools",
            ],
        )
    };

    let output = verify();
    assert!(
        output.status.success(),
        "the link the lock describes must pass: {output:?}"
    );

    osdk_core::store::dirlink::retarget(&wrong, &link).unwrap();
    let output = verify();
    assert!(
        !output.status.success(),
        "a link to another member must fail verification: {output:?}"
    );
    let text = String::from_utf8_lossy(&output.stdout);
    assert!(
        text.contains(
            "node_modules/shared resolves to packages/wrong but was locked to packages/right"
        ),
        "verify must name the expected and the actual target: {text}"
    );

    osdk_core::store::dirlink::retarget(&right, &link).unwrap();
    let output = verify();
    assert!(
        output.status.success(),
        "the restored link must pass again: {output:?}"
    );
}

#[test]
fn uv_workspace_plan_uses_all_packages_and_records_member_manifests() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    write(
        root,
        "py/pyproject.toml",
        "[tool.uv.workspace]
members=['packages/*']",
    );
    write(
        root,
        "py/packages/a/pyproject.toml",
        "[project]
name='a'
version='0.1.0'",
    );
    write(
        root,
        "osdk.toml",
        "[deps.projects.'py'.uv]
",
    );
    let output = run(root, root, &["deps", "--list", "--all", "--explain"]);
    assert!(output.status.success(), "{output:?}");
    let text = String::from_utf8_lossy(&output.stdout);
    assert_eq!(text.matches("command:").count(), 1, "{text}");
    assert!(text.contains("--all-packages"), "{text}");
    assert!(text.contains("py/packages/a"), "{text}");
}

#[test]
fn explicit_inheritance_has_same_deps_options_and_commands_from_root_or_child() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    write(
        root,
        "apps/api/package.json",
        r#"{"packageManager":"npm@11.0.0"}"#,
    );
    write(
        root,
        "osdk.toml",
        "[tools]\nnode='24.19.0'\n[deps]\nroots=['apps/*']\n[deps.npm]\noutputs=['node_modules']\nenv={A='1',B='1'}\n",
    );
    write(
        root,
        "apps/api/osdk.toml",
        "extends='../../osdk.toml'\n[deps.npm]\nauto=false\ndir='.'\noutputs=[]\nenv={B='2'}\n",
    );
    let mut results = Vec::new();
    for cwd in [root.to_path_buf(), root.join("apps/api")] {
        let output = run(root, &cwd, &["deps", "--list", "--all", "--explain"]);
        assert!(output.status.success(), "{output:?}");
        let text = String::from_utf8(output.stdout).unwrap();
        assert!(text.contains("auto=false"), "{text}");
        assert!(text.contains("outputs=[]"), "{text}");
        assert!(text.contains("A=[redacted] B=[redacted]"), "{text}");
        results.push(text);
    }
    assert_eq!(results[0], results[1]);
}
#[test]
fn trusting_leaf_does_not_trust_inherited_executable_config() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    write(
        root,
        "osdk.toml",
        "[deps.codegen]\nrun=['a-command-that-must-not-run']",
    );
    write(root, "child/osdk.toml", "extends='../osdk.toml'");
    let output = Command::new(env!("CARGO_BIN_EXE_osdk"))
        .args(["deps", "--dry-run"])
        .current_dir(root.join("child"))
        .env("OSDK_CONFIG_DIR", root.join("state/config"))
        .env("OSDK_DATA_DIR", root.join("state/data"))
        .env("OSDK_CACHE_DIR", root.join("state/cache"))
        .env("OSDK_TRUSTED_CONFIG_PATHS", root.join("child/osdk.toml"))
        .output()
        .unwrap();
    assert!(!output.status.success(), "{output:?}");
    let error = String::from_utf8_lossy(&output.stderr);
    assert!(error.contains("deps.codegen.run"), "{error}");
    assert!(
        error.contains(
            // Printed without the `\?\` prefix `canonicalize` adds on Windows.
            dunce::canonicalize(root.join("osdk.toml"))
                .unwrap()
                .to_str()
                .unwrap()
        ),
        "{error}"
    );
}

#[test]
fn inherited_tasks_keep_declaring_file_paths_in_root_and_child_calls() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    write(
        root,
        "osdk.toml",
        "[task]\nroots=['child']\n[tasks.shared]\nlua='write(\"marker\", \"done\"); return 0'\ndir='scripts'\n",
    );
    write(
        root,
        "child/osdk.toml",
        "extends='../osdk.toml'\n[tasks.local]\nlua='write(\"marker\", \"done\"); return 0'\ndir='scripts'\n",
    );
    for (cwd, name, expected) in [
        (root.to_path_buf(), "//child:shared", root.join("scripts")),
        (root.join("child"), "shared", root.join("scripts")),
        (
            root.to_path_buf(),
            "//child:local",
            root.join("child/scripts"),
        ),
        (root.join("child"), "local", root.join("child/scripts")),
    ] {
        std::fs::create_dir_all(&expected).unwrap();
        let output = Command::new(env!("CARGO_BIN_EXE_osdk"))
            .args(["run", "--no-deps", name])
            .current_dir(&cwd)
            .env("OSDK_CONFIG_DIR", root.join("state/config"))
            .env("OSDK_DATA_DIR", root.join("state/data"))
            .env("OSDK_CACHE_DIR", root.join("state/cache"))
            .env("OSDK_STORE_DIR", root.join("state/store"))
            .env("OSDK_INSTALL_DIR", root.join("state/installs"))
            .env("OSDK_TRUSTED_CONFIG_PATHS", root.join("osdk.toml"))
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        assert_eq!(
            std::fs::read_to_string(expected.join("marker")).unwrap(),
            "done"
        );
    }
}

#[test]
fn inherited_offline_policy_and_workspace_tool_context_are_consistent() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    write(root, "osdk.toml", "[deps.projects.'api'.npm]\n");
    write(
        root,
        "api/package.json",
        r#"{"packageManager":"npm@11.0.0"}"#,
    );
    write(
        root,
        "api/osdk.toml",
        "extends='../osdk.toml'\n[settings]\noffline=true\n",
    );
    for cwd in [root.to_path_buf(), root.join("api")] {
        let output = run(root, &cwd, &["deps", "--list", "--all", "--explain"]);
        assert!(output.status.success(), "{output:?}");
        assert!(
            String::from_utf8_lossy(&output.stdout).contains("--offline"),
            "{output:?}"
        );
    }
    write(
        root,
        "osdk.toml",
        "[settings]\noffline=true\n[deps.projects.'api'.npm]\n",
    );
    write(
        root,
        "api/osdk.toml",
        "extends='../osdk.toml'\n[settings]\noffline=false\n",
    );
    let output = run(
        root,
        root,
        &["--offline", "deps", "--list", "--all", "--explain"],
    );
    assert!(output.status.success(), "{output:?}");
    assert!(
        String::from_utf8_lossy(&output.stdout).contains("--offline"),
        "CLI offline must override even a matching parent flag: {output:?}"
    );
    write(
        root,
        "js/package.json",
        r#"{"packageManager":"pnpm@11.0.0"}"#,
    );
    write(root, "js/pnpm-workspace.yaml", "packages: ['packages/*']");
    write(root, "js/packages/a/package.json", "{}");
    write(
        root,
        "js/packages/a/osdk.toml",
        "extends='../../../osdk.toml'\n[settings]\noffline=true\n",
    );
    write(root, "osdk.toml", "[deps.projects.'js'.pnpm]\n");
    let output = run(root, root, &["deps", "--list", "--all"]);
    assert!(!output.status.success(), "{output:?}");
    assert!(
        String::from_utf8_lossy(&output.stderr)
            .contains("conflicting effective tool settings or sources"),
        "{output:?}"
    );
}

#[cfg(unix)]
#[test]
fn execution_keeps_secrets_but_explain_lock_and_state_do_not_and_failure_is_not_retried() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    write(root, "input", "manifest");
    write(
        root,
        "osdk.toml",
        "[deps.private]\nsources=['input']\noutputs=['received']\nenv={API_TOKEN='credential-sentinel-9382'}\nrun=['sh','-c','printf %s \"$API_TOKEN\" > received; echo call >> calls']\n",
    );
    let invoke = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_osdk"))
            .args(args)
            .current_dir(root)
            .env("OSDK_CONFIG_DIR", root.join("state/config"))
            .env("OSDK_DATA_DIR", root.join("state/data"))
            .env("OSDK_CACHE_DIR", root.join("state/cache"))
            .env("OSDK_TRUSTED_CONFIG_PATHS", root.join("osdk.toml"))
            .output()
            .unwrap()
    };
    for args in [
        vec!["deps", "--dry-run", "--explain"],
        vec!["deps", "--explain"],
    ] {
        let output = invoke(&args);
        assert!(output.status.success(), "{output:?}");
        assert!(!String::from_utf8_lossy(&output.stdout).contains("credential-sentinel"));
        assert!(!String::from_utf8_lossy(&output.stderr).contains("credential-sentinel"));
    }
    assert_eq!(
        std::fs::read_to_string(root.join("received")).unwrap(),
        "credential-sentinel-9382"
    );
    assert!(!std::fs::read_to_string(root.join("osdk.lock"))
        .unwrap()
        .contains("credential-sentinel"));
    let second = invoke(&["deps"]);
    assert!(second.status.success(), "{second:?}");
    assert_eq!(
        std::fs::read_to_string(root.join("calls")).unwrap(),
        "call\n"
    );
    // A native config edit must invalidate even a custom command's opaque snapshot.
    write(root, ".npmrc", "registry=https://new-source.example/\n");
    let changed = invoke(&["deps"]);
    assert!(changed.status.success(), "{changed:?}");
    assert_eq!(
        std::fs::read_to_string(root.join("calls")).unwrap(),
        "call\ncall\n"
    );
    for entry in std::fs::read_dir(root.join("state/cache/deps")).unwrap() {
        let text = std::fs::read_to_string(entry.unwrap().path()).unwrap();
        assert!(!text.contains("credential-sentinel"));
    }
    write(
        root,
        "osdk.toml",
        "[deps.private]\nrun=['sh','-c','echo failure >> attempts; exit 17']\n",
    );
    let failed = invoke(&["deps"]);
    assert!(!failed.status.success());
    assert_eq!(
        std::fs::read_to_string(root.join("attempts")).unwrap(),
        "failure\n"
    );
}

#[test]
fn canonical_sources_inherit_replace_and_clear_and_unknown_fields_fail() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    write(
        root,
        "osdk.toml",
        "[registries.python]\ndefault='https://default.example/simple/'\nindexes=['https://first.example/simple/']\n[settings.precedence]\ntools='native'\npackages='osdk'\n",
    );
    write(
        root,
        "child/osdk.toml",
        "extends='../osdk.toml'\n[registries.python]\ndefault=''\nindexes=[]\n",
    );
    let config =
        osdk_core::config::Config::load(&root.join("absent"), &root.join("child")).unwrap();
    assert_eq!(config.registries().python.default.as_deref(), Some(""));
    assert_eq!(config.registries().python.indexes, Some(vec![]));
    assert_eq!(
        config.settings.precedence.tools,
        osdk_core::config::SourcePrecedence::Native
    );
    write(root, "package.json", "{}");
    for field in ["index", "extra_index", "registry"] {
        write(
            root,
            "osdk.toml",
            &format!("[deps.npm]\n{field}='https://removed.example/'\n"),
        );
        let output = run(root, root, &["deps", "--list"]);
        assert!(!output.status.success());
        assert!(String::from_utf8_lossy(&output.stderr).contains("unknown field"));
    }
}

#[test]
fn workspace_rejects_conflicting_canonical_registries_between_members() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    write(root, "package.json", r#"{"packageManager":"pnpm@11.0.0"}"#);
    write(root, "pnpm-workspace.yaml", "packages: ['packages/*']\n");
    write(root, "packages/a/package.json", "{}");
    write(
        root,
        "osdk.toml",
        "[deps.pnpm]\n[registries.npm]\ndefault='https://one.example/'\n",
    );
    write(
        root,
        "packages/a/osdk.toml",
        "extends='../../osdk.toml'\n[registries.npm]\ndefault='https://two.example/'\n",
    );
    let output = Command::new(env!("CARGO_BIN_EXE_osdk"))
        .args(["deps", "--list"])
        .current_dir(root)
        .env("OSDK_CONFIG_DIR", root.join("state/config"))
        .env("OSDK_DATA_DIR", root.join("state/data"))
        .env("OSDK_CACHE_DIR", root.join("state/cache"))
        .env(
            "OSDK_TRUSTED_CONFIG_PATHS",
            std::env::join_paths([root.join("osdk.toml"), root.join("packages/a/osdk.toml")])
                .unwrap(),
        )
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(
        String::from_utf8_lossy(&output.stderr)
            .contains("conflicting effective tool settings or sources"),
        "{output:?}"
    );
}

#[test]
fn local_child_verification_reads_its_own_lock() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    write(
        root,
        "osdk.toml",
        "[deps.projects.a.npm]\n[deps.projects.b.npm]\n",
    );
    for name in ["a", "b"] {
        write(
            root,
            &format!("{name}/package.json"),
            r#"{"packageManager":"npm@11.0.0"}"#,
        );
        write(
            root,
            &format!("{name}/package-lock.json"),
            r#"{"lockfileVersion":3,"packages":{}}"#,
        );
    }
    write(
        root,
        "a/osdk.lock",
        &format!(
            "schema=4\n[deps.npm]\ninstaller='npm'\nmanifest='package.json'\nmanifest_sha256='{}'\nrun='npm install'\n[deps.npm.native_lock]\nkind='package-lock'\npath='package-lock.json'\nsha256='{}'\n",
            "00".repeat(32),
            "00".repeat(32)
        ),
    );
    let output = run(root, root, &["deps", "--verify", "--filter", "a"]);
    assert!(!output.status.success(), "{output:?}");
    assert!(
        String::from_utf8_lossy(&output.stdout).contains("L1"),
        "{output:?}"
    );
    // An unrelated parent lock must not become the default for another child.
    write(root, "osdk.lock", "not a lockfile");
    let output = run(root, root, &["deps", "--dry-run", "--filter", "b"]);
    assert!(output.status.success(), "{output:?}");
    assert_eq!(
        std::fs::read_to_string(root.join("osdk.lock")).unwrap(),
        "not a lockfile"
    );
}

// A custom `run` names its program bare, the way a user writes it. On Windows
// the program is often only a `.cmd` launcher -- pnpm's managed install ships
// `pnpm.cmd` and nothing else -- and `CreateProcess` searches PATH for `.exe`
// alone, so handing it the bare name failed with "program not found" for a
// launcher sitting on the PATH osdk had just built.
#[test]
fn custom_run_reaches_a_launcher_only_found_through_executable_extensions() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let bin = root.join("launchers");
    std::fs::create_dir_all(&bin).unwrap();
    if cfg!(windows) {
        write(&bin, "fixture-launcher.cmd", "@echo called>called.txt\r\n");
    } else {
        write(
            &bin,
            "fixture-launcher",
            "#!/bin/sh\necho called > called.txt\n",
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let path = bin.join("fixture-launcher");
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
    }
    write(
        root,
        "osdk.toml",
        "[deps.launcher]\nrun = \"fixture-launcher\"\n",
    );
    let mut path = std::ffi::OsString::from(&bin);
    if let Some(inherited) = std::env::var_os("PATH") {
        path.push(if cfg!(windows) { ";" } else { ":" });
        path.push(inherited);
    }

    let output = Command::new(env!("CARGO_BIN_EXE_osdk"))
        .args(["deps"])
        .current_dir(root)
        .env("PATH", path)
        .env("OSDK_CONFIG_DIR", root.join("state/config"))
        .env("OSDK_DATA_DIR", root.join("state/data"))
        .env("OSDK_CACHE_DIR", root.join("state/cache"))
        .env("OSDK_TRUSTED_CONFIG_PATHS", root.join("osdk.toml"))
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    assert_eq!(
        std::fs::read_to_string(root.join("called.txt"))
            .unwrap()
            .trim(),
        "called"
    );
}
